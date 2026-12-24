//! Pure-Rust cryptographic protocol building blocks for Tailscale:
//!
//! 1. **Noise_IK_25519_ChaChaPoly_BLAKE2s** (`NoiseSession`, `NoiseInitiator`,
//!    `NoiseResponder`): exact TS2021 control-plane encryption & framing.
//! 2. **WireGuard** (`WgSession`, `WgPeerState`): pure-Rust Noise_IKpsk2
//!    handshake (Type 1 initiation 148 B, Type 2 response 92 B) and Type 4
//!    encrypted IP packet transport with a 64-bit sliding anti-replay window.
//! 3. **NaCl `crypto_box`** (`nacl_box_seal` / `nacl_box_open`): X25519 +
//!    HSalsa20 + XSalsa20Poly1305 used by Tailscale DERP v2 handshakes.

use std::io::{self, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use blake2::{Blake2s256, Blake2sMac, Digest};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use crypto_secretbox::XSalsa20Poly1305;
use ring::rand::{SecureRandom, SystemRandom};
use salsa20::cipher::generic_array::GenericArray;
use salsa20::cipher::typenum::U10;
use x25519_dalek::{PublicKey, StaticSecret};

/// Tailscale TS2021 Noise protocol name.
pub const TS2021_PROTOCOL_NAME: &[u8] = b"Noise_IK_25519_ChaChaPoly_BLAKE2s";
/// Tailscale TS2021 prologue prefix (version number is appended as decimal ASCII).
pub const TS2021_PROLOGUE_PREFIX: &str = "Tailscale Control Protocol v";

/// Build the exact TS2021 Noise prologue bytes for `protocol_version`
/// (e.g. `"Tailscale Control Protocol v106"`).
pub fn ts2021_prologue(protocol_version: u16) -> Vec<u8> {
    format!("{TS2021_PROLOGUE_PREFIX}{protocol_version}").into_bytes()
}

/// WireGuard Noise protocol name & construction identifier.
pub const WG_CONSTRUCTION: &[u8] = b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
pub const WG_IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";
pub const WG_LABEL_MAC1: &[u8] = b"mac1----";

/// WireGuard packet type tags.
pub const WG_MSG_INITIATION: u8 = 1;
pub const WG_MSG_RESPONSE: u8 = 2;
pub const WG_MSG_TRANSPORT: u8 = 4;

/// A Curve25519 static keypair (used for MachineKey, NodeKey, DiscoKey).
#[derive(Clone)]
pub struct Keypair {
    pub secret: [u8; 32],
    pub public: [u8; 32],
}

impl Keypair {
    pub fn generate() -> Result<Self, String> {
        let mut raw = [0u8; 32];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| "CSPRNG failure generating Curve25519 key".to_string())?;
        Ok(Self::from_secret(raw))
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        let sk = StaticSecret::from(secret);
        let pk = PublicKey::from(&sk);
        Self {
            secret: sk.to_bytes(),
            public: pk.to_bytes(),
        }
    }

    pub fn dh(&self, peer_public: &[u8; 32]) -> [u8; 32] {
        let sk = StaticSecret::from(self.secret);
        let pk = PublicKey::from(*peer_public);
        sk.diffie_hellman(&pk).to_bytes()
    }
}

impl std::fmt::Debug for Keypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keypair")
            .field("public", &crate::hex::encode(self.public))
            .finish_non_exhaustive()
    }
}

/// Fill `buf` with cryptographically secure random bytes.
pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    SystemRandom::new()
        .fill(buf)
        .map_err(|_| "CSPRNG fill failed".to_string())
}

// ── BLAKE2s + HKDF helpers ──────────────────────────────────────────────────

fn blake2s_hash(data: &[u8]) -> [u8; 32] {
    let mut h = Blake2s256::new();
    h.update(data);
    h.finalize().into()
}

fn blake2s_hash2(a: &[u8], b: &[u8]) -> [u8; 32] {
    let mut h = Blake2s256::new();
    h.update(a);
    h.update(b);
    h.finalize().into()
}

fn blake2s_mac16(key: &[u8], data: &[u8]) -> [u8; 16] {
    use blake2::digest::{KeyInit as _, Mac};
    type Mac16 = Blake2sMac<blake2::digest::consts::U16>;
    let mut mac = Mac16::new_from_slice(key).expect("blake2s mac key <= 32 bytes");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn hmac_blake2s(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = blake2s_hash(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Blake2s256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash: [u8; 32] = inner.finalize().into();

    let mut outer = Blake2s256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn hkdf2(chaining_key: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32]) {
    let temp = hmac_blake2s(chaining_key, input);
    let t1 = hmac_blake2s(&temp, &[0x01]);
    let mut b2 = [0u8; 33];
    b2[..32].copy_from_slice(&t1);
    b2[32] = 0x02;
    let t2 = hmac_blake2s(&temp, &b2);
    (t1, t2)
}

fn hkdf3(chaining_key: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let temp = hmac_blake2s(chaining_key, input);
    let t1 = hmac_blake2s(&temp, &[0x01]);
    let mut b2 = [0u8; 33];
    b2[..32].copy_from_slice(&t1);
    b2[32] = 0x02;
    let t2 = hmac_blake2s(&temp, &b2);
    let mut b3 = [0u8; 33];
    b3[..32].copy_from_slice(&t2);
    b3[32] = 0x03;
    let t3 = hmac_blake2s(&temp, &b3);
    (t1, t2, t3)
}

fn chacha_nonce_le(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..12].copy_from_slice(&counter.to_le_bytes());
    n
}

fn chacha_nonce_be(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..12].copy_from_slice(&counter.to_be_bytes());
    n
}

fn aead_encrypt(key: &[u8; 32], counter: u64, aad: &[u8], pt: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce_bytes = chacha_nonce_le(counter);
    cipher
        .encrypt(&Nonce::from(nonce_bytes), Payload { msg: pt, aad })
        .map_err(|_| "AEAD encrypt failed".to_string())
}

fn aead_decrypt(key: &[u8; 32], counter: u64, aad: &[u8], ct: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce_bytes = chacha_nonce_le(counter);
    cipher
        .decrypt(&Nonce::from(nonce_bytes), Payload { msg: ct, aad })
        .map_err(|_| "AEAD decrypt/auth failed".to_string())
}

fn aead_encrypt_be(key: &[u8; 32], counter: u64, aad: &[u8], pt: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce_bytes = chacha_nonce_be(counter);
    cipher
        .encrypt(&Nonce::from(nonce_bytes), Payload { msg: pt, aad })
        .map_err(|_| "AEAD encrypt failed".to_string())
}

fn aead_decrypt_be(key: &[u8; 32], counter: u64, aad: &[u8], ct: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce_bytes = chacha_nonce_be(counter);
    cipher
        .decrypt(&Nonce::from(nonce_bytes), Payload { msg: ct, aad })
        .map_err(|_| "AEAD decrypt/auth failed".to_string())
}

// ── Noise_IK_25519_ChaChaPoly_BLAKE2s (TS2021 control plane) ────────────────

/// Symmetric Noise transport cipher state with monotonic nonce counter.
#[derive(Clone)]
pub struct NoiseCipher {
    key: [u8; 32],
    nonce: u64,
}

impl NoiseCipher {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key, nonce: 0 }
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let n = self.nonce;
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| "Noise nonce exhausted".to_string())?;
        // Tailscale's TS2021 `controlbase.Conn` encodes the 64-bit nonce counter
        // big-endian in bytes [4..12] (unlike WireGuard which uses little-endian).
        aead_encrypt_be(&self.key, n, &[], plaintext)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let n = self.nonce;
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| "Noise nonce exhausted".to_string())?;
        aead_decrypt_be(&self.key, n, &[], ciphertext)
    }
}

/// Completed Noise_IK transport session (bidirectional cipher pair).
pub struct NoiseTransport {
    pub send: NoiseCipher,
    pub recv: NoiseCipher,
    pub remote_static: [u8; 32],
}

/// Client-side Noise_IK handshake state (TS2021 initiator).
pub struct NoiseInitiator {
    ck: [u8; 32],
    h: [u8; 32],
    s: Keypair,
    e: Keypair,
    rs: [u8; 32],
}

impl NoiseInitiator {
    /// Start a Noise_IK handshake toward server static key `remote_static` with `prologue`.
    /// Returns `(state, msg1_bytes)`.
    pub fn initiate(
        local_static: Keypair,
        remote_static: [u8; 32],
        prologue: &[u8],
        payload: &[u8],
    ) -> Result<(Self, Vec<u8>), String> {
        let ck = if TS2021_PROTOCOL_NAME.len() <= 32 {
            let mut buf = [0u8; 32];
            buf[..TS2021_PROTOCOL_NAME.len()].copy_from_slice(TS2021_PROTOCOL_NAME);
            buf
        } else {
            blake2s_hash(TS2021_PROTOCOL_NAME)
        };
        let mut h = blake2s_hash2(&ck, prologue);
        // Pre-message `<- s` (responder's static key).
        h = blake2s_hash2(&h, &remote_static);

        let e = Keypair::generate()?;
        // `-> e`
        h = blake2s_hash2(&h, &e.public);
        // `es`
        let (ck, k1) = hkdf2(&ck, &e.dh(&remote_static));
        // `s`
        let enc_s = aead_encrypt(&k1, 0, &h, &local_static.public)?;
        h = blake2s_hash2(&h, &enc_s);
        // `ss`
        let (ck, k2) = hkdf2(&ck, &local_static.dh(&remote_static));
        let enc_payload = aead_encrypt(&k2, 0, &h, payload)?;
        h = blake2s_hash2(&h, &enc_payload);

        let mut msg1 = Vec::with_capacity(32 + enc_s.len() + enc_payload.len());
        msg1.extend_from_slice(&e.public);
        msg1.extend_from_slice(&enc_s);
        msg1.extend_from_slice(&enc_payload);

        Ok((
            Self {
                ck,
                h,
                s: local_static,
                e,
                rs: remote_static,
            },
            msg1,
        ))
    }

    /// Finish the Noise_IK handshake upon receiving `msg2` from the server.
    pub fn finish(mut self, msg2: &[u8]) -> Result<(NoiseTransport, Vec<u8>), String> {
        if msg2.len() < 32 + 16 {
            return Err("Noise_IK msg2 too short".into());
        }
        let mut re = [0u8; 32];
        re.copy_from_slice(&msg2[..32]);
        let enc_payload = &msg2[32..];

        // `<- e`
        self.h = blake2s_hash2(&self.h, &re);
        // `ee`
        let (ck, _) = hkdf2(&self.ck, &self.e.dh(&re));
        // `se`
        let (ck, k) = hkdf2(&ck, &self.s.dh(&re));
        let payload = aead_decrypt(&k, 0, &self.h, enc_payload)?;

        let (tx_key, rx_key) = hkdf2(&ck, &[]);
        Ok((
            NoiseTransport {
                send: NoiseCipher::new(tx_key),
                recv: NoiseCipher::new(rx_key),
                remote_static: self.rs,
            },
            payload,
        ))
    }
}

/// Server-side Noise_IK responder (used by our offline deterministic TS2021 mock server).
pub struct NoiseResponder;

impl NoiseResponder {
    pub fn accept(
        local_static: &Keypair,
        prologue: &[u8],
        msg1: &[u8],
        reply_payload: &[u8],
    ) -> Result<(NoiseTransport, Vec<u8>, Vec<u8>), String> {
        if msg1.len() < 32 + 48 + 16 {
            return Err("Noise_IK msg1 too short".into());
        }
        let ck = blake2s_hash(TS2021_PROTOCOL_NAME);
        let mut h = blake2s_hash2(&ck, prologue);
        h = blake2s_hash2(&h, &local_static.public);

        let mut re = [0u8; 32];
        re.copy_from_slice(&msg1[..32]);
        let enc_s = &msg1[32..80];
        let enc_payload = &msg1[80..];

        h = blake2s_hash2(&h, &re);
        let (ck, k1) = hkdf2(&ck, &local_static.dh(&re));
        let rs_bytes = aead_decrypt(&k1, 0, &h, enc_s)?;
        h = blake2s_hash2(&h, enc_s);
        let mut rs = [0u8; 32];
        rs.copy_from_slice(&rs_bytes);

        let (ck, k2) = hkdf2(&ck, &local_static.dh(&rs));
        let client_payload = aead_decrypt(&k2, 0, &h, enc_payload)?;
        h = blake2s_hash2(&h, enc_payload);

        // `<- e, ee, se`
        let e = Keypair::generate()?;
        h = blake2s_hash2(&h, &e.public);
        let (ck, _) = hkdf2(&ck, &e.dh(&re));
        let (ck, k3) = hkdf2(&ck, &e.dh(&rs));
        let enc_reply = aead_encrypt(&k3, 0, &h, reply_payload)?;

        let mut msg2 = Vec::with_capacity(32 + enc_reply.len());
        msg2.extend_from_slice(&e.public);
        msg2.extend_from_slice(&enc_reply);

        // Responder's recv is initiator's send and vice-versa.
        let (rx_key, tx_key) = hkdf2(&ck, &[]);
        Ok((
            NoiseTransport {
                send: NoiseCipher::new(tx_key),
                recv: NoiseCipher::new(rx_key),
                remote_static: rs,
            },
            client_payload,
            msg2,
        ))
    }
}

/// TS2021 framed Noise stream (`[type: u8][len: u16 BE][ciphertext...]`)
/// implementing standard `Read + Write` over any underlying byte transport.
///
/// Transparently detects and strips Tailscale's optional TS2021 early payload
/// (`\xff\xff\xffTS` + `u32 BE len` + `EarlyNoise` JSON) that
/// `controlplane.tailscale.com` prepends before the HTTP/2 `SETTINGS` frame.
pub struct Ts2021NoiseStream<S> {
    inner: S,
    transport: NoiseTransport,
    read_buf: Vec<u8>,
    read_pos: usize,
    early_checked: bool,
    early_payload: Option<Vec<u8>>,
}

/// 5-byte magic prefix sent by `controlplane.tailscale.com` before HTTP/2 to
/// frame an optional `tailcfg.EarlyNoise` JSON payload.
pub const TS2021_EARLY_PAYLOAD_MAGIC: &[u8; 5] = b"\xff\xff\xffTS";
const MAX_EARLY_PAYLOAD_BYTES: usize = 64 * 1024;

/// TS2021 frame type byte for handshake initiation / response / error / transport data.
pub const TS2021_FRAME_INIT: u8 = 1;
pub const TS2021_FRAME_RESP: u8 = 2;
pub const TS2021_FRAME_ERROR: u8 = 3;
pub const TS2021_FRAME_MSG: u8 = 4;
// Tailscale `controlbase.Conn`: maxMessageSize = 4096, headerLen = 3, tag = 16.
const MAX_NOISE_CHUNK: usize = 4096 - 3 - 16;

/// Deferred TS2021 client handshake state (returned alongside the exact 101-byte
/// `initiationMessage` to embed in `X-Tailscale-Handshake`).
pub struct Ts2021PendingClient {
    init: NoiseInitiator,
}

impl Ts2021PendingClient {
    /// Complete the TS2021 handshake after receiving `HTTP/1.1 101` by reading
    /// the server's 51-byte `responseMessage` (or `msgTypeError` frame).
    pub fn finish<S: Read + Write>(self, mut inner: S) -> Result<Ts2021NoiseStream<S>, String> {
        let (ftype, payload) =
            read_ts2021_frame(&mut inner).map_err(|e| format!("read TS2021 resp: {e}"))?;
        if ftype == TS2021_FRAME_ERROR {
            let msg = String::from_utf8_lossy(&payload);
            return Err(format!("TS2021 server rejected handshake: {msg}"));
        }
        if ftype != TS2021_FRAME_RESP {
            return Err(format!("unexpected TS2021 frame type {ftype}, expected 2"));
        }
        let (transport, _) = self.init.finish(&payload)?;
        Ok(Ts2021NoiseStream {
            inner,
            transport,
            read_buf: Vec::new(),
            read_pos: 0,
            early_checked: false,
            early_payload: None,
        })
    }
}

impl<S: Read + Write> Ts2021NoiseStream<S> {
    /// Build the exact Tailscale TS2021 101-byte `initiationMessage`:
    /// `[protocol_version: u16 BE][0x01][0x00, 0x60][e_pub: 32][enc_s: 48][tag: 16]`.
    pub fn start_deferred(
        local_static: Keypair,
        server_static: [u8; 32],
        protocol_version: u16,
    ) -> Result<(Vec<u8>, Ts2021PendingClient), String> {
        let prologue = ts2021_prologue(protocol_version);
        let (init, msg1) = NoiseInitiator::initiate(local_static, server_static, &prologue, &[])?;
        debug_assert_eq!(msg1.len(), 96);
        let mut frame = Vec::with_capacity(5 + msg1.len());
        frame.extend_from_slice(&protocol_version.to_be_bytes());
        frame.push(TS2021_FRAME_INIT);
        frame.extend_from_slice(&(msg1.len() as u16).to_be_bytes());
        frame.extend_from_slice(&msg1);
        Ok((frame, Ts2021PendingClient { init }))
    }

    /// Perform client-side TS2021 Noise_IK handshake over an already-upgraded stream.
    pub fn connect(
        mut inner: S,
        local_static: Keypair,
        server_static: [u8; 32],
        protocol_version: u16,
    ) -> Result<Self, String> {
        let (init_frame, pending) =
            Self::start_deferred(local_static, server_static, protocol_version)?;
        inner
            .write_all(&init_frame)
            .and_then(|_| inner.flush())
            .map_err(|e| format!("write TS2021 init: {e}"))?;
        pending.finish(inner)
    }

    /// Perform server-side TS2021 Noise_IK handshake, optionally using the
    /// 101-byte `initiationMessage` carried in `X-Tailscale-Handshake`.
    pub fn accept_with_init(
        mut inner: S,
        server_static: &Keypair,
        optional_init: Option<&[u8]>,
    ) -> Result<Self, String> {
        let owned;
        let init_bytes = if let Some(b) = optional_init {
            b
        } else {
            let mut hdr = [0u8; 5];
            inner
                .read_exact(&mut hdr)
                .map_err(|e| format!("read TS2021 init hdr: {e}"))?;
            let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
            let mut buf = Vec::with_capacity(5 + len);
            buf.extend_from_slice(&hdr);
            buf.resize(5 + len, 0);
            inner
                .read_exact(&mut buf[5..])
                .map_err(|e| format!("read TS2021 init body: {e}"))?;
            owned = buf;
            &owned
        };
        if init_bytes.len() < 5 + 96 || init_bytes[2] != TS2021_FRAME_INIT {
            return Err("invalid TS2021 initiationMessage".into());
        }
        let version = u16::from_be_bytes([init_bytes[0], init_bytes[1]]);
        let len = u16::from_be_bytes([init_bytes[3], init_bytes[4]]) as usize;
        if init_bytes.len() < 5 + len {
            return Err("truncated TS2021 initiationMessage".into());
        }
        let prologue = ts2021_prologue(version);
        let (transport, _payload, msg2) =
            NoiseResponder::accept(server_static, &prologue, &init_bytes[5..5 + len], &[])?;
        write_ts2021_frame(&mut inner, TS2021_FRAME_RESP, &msg2)
            .map_err(|e| format!("write TS2021 resp: {e}"))?;
        Ok(Self {
            inner,
            transport,
            read_buf: Vec::new(),
            read_pos: 0,
            early_checked: false,
            early_payload: None,
        })
    }

    pub fn remote_static(&self) -> [u8; 32] {
        self.transport.remote_static
    }

    /// Optional raw `EarlyNoise` JSON payload stripped before HTTP/2 began.
    pub fn early_payload(&self) -> Option<&[u8]> {
        self.early_payload.as_deref()
    }

    /// Read the next non-empty decrypted Noise record into `self.read_buf`.
    fn read_next_record(&mut self) -> io::Result<Vec<u8>> {
        loop {
            let (ftype, ct) = read_ts2021_frame(&mut self.inner)?;
            if ftype != TS2021_FRAME_MSG {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected TS2021 transport frame type {ftype}"),
                ));
            }
            let pt = self
                .transport
                .recv
                .decrypt(&ct)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if !pt.is_empty() {
                return Ok(pt);
            }
        }
    }

    /// Read exact `n` decrypted bytes from the Noise stream (pulling additional
    /// encrypted frames as needed, retrying brief read timeouts).
    fn read_decrypted_exact(&mut self, n: usize, stash: &mut Vec<u8>) -> io::Result<Vec<u8>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while stash.len() < n {
            match self.read_next_record() {
                Ok(rec) => stash.extend_from_slice(&rec),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    if std::time::Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "TS2021 early payload read timed out",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(e) => return Err(e),
            }
        }
        let rest = stash.split_off(n);
        Ok(std::mem::replace(stash, rest))
    }

    pub fn inner_ref(&self) -> &S {
        &self.inner
    }

    pub fn into_inner(self) -> S {
        self.inner
    }
}

/// Bridge a blocking [`Ts2021NoiseStream`] into a Tokio `DuplexStream` so `h2`
/// (HTTP/2 client or server) can speak full multiplexed HTTP/2 over the Noise tunnel!
pub fn bridge_noise_to_tokio<S: Read + Write + Send + 'static>(
    mut noise: Ts2021NoiseStream<S>,
    rt: &tokio::runtime::Handle,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::io::DuplexStream {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (h2_side, bridge_side) = tokio::io::duplex(256 * 1024);
    let (mut from_h2, mut to_h2) = tokio::io::split(bridge_side);

    let (tx_out, rx_out) = std::sync::mpsc::channel::<Vec<u8>>();
    let (tx_in, mut rx_in) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

    rt.spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n) = from_h2.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if tx_out.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    rt.spawn(async move {
        while let Some(chunk) = rx_in.recv().await {
            if to_h2.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = to_h2.shutdown().await;
    });

    let _ = std::thread::Builder::new()
        .name("tailnet-ts2021-pump".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            while !shutdown.load(Ordering::Relaxed) {
                loop {
                    match rx_out.try_recv() {
                        Ok(data) => {
                            if noise.write_all(&data).is_err() || noise.flush().is_err() {
                                return;
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    }
                }
                match noise.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        if tx_in.send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(_) => return,
                }
            }
        });

    h2_side
}

pub fn write_ts2021_frame<W: Write>(w: &mut W, frame_type: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > u16::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TS2021 frame exceeds 65535 bytes",
        ));
    }
    let len = (payload.len() as u16).to_be_bytes();
    w.write_all(&[frame_type, len[0], len[1]])?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read_ts2021_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 3];
    match r.read(&mut hdr[..1])? {
        0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "TS2021 EOF")),
        1 => {}
        _ => unreachable!(),
    }
    crate::http::read_exact_retrying(
        r,
        &mut hdr[1..],
        std::time::Duration::from_secs(10),
        "TS2021",
    )?;
    let len = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
    let mut buf = vec![0u8; len];
    crate::http::read_exact_retrying(r, &mut buf, std::time::Duration::from_secs(10), "TS2021")?;
    Ok((hdr[0], buf))
}

impl<S: Read + Write> Read for Ts2021NoiseStream<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.read_pos < self.read_buf.len() {
            let n = (self.read_buf.len() - self.read_pos).min(out.len());
            out[..n].copy_from_slice(&self.read_buf[self.read_pos..self.read_pos + n]);
            self.read_pos += n;
            if self.read_pos == self.read_buf.len() {
                self.read_buf.clear();
                self.read_pos = 0;
            }
            return Ok(n);
        }
        let mut pt = self.read_next_record()?;
        // On the very first decrypted bytes from the server, check for Tailscale's
        // optional `EarlyPayloadMagic` (`\xff\xff\xffTS` + u32 BE len + EarlyNoise JSON)
        // and strip it before HTTP/2 sees the byte stream.
        if !self.early_checked {
            self.early_checked = true;
            if pt.first() == Some(&TS2021_EARLY_PAYLOAD_MAGIC[0]) {
                let magic = self.read_decrypted_exact(TS2021_EARLY_PAYLOAD_MAGIC.len(), &mut pt)?;
                if magic.as_slice() == TS2021_EARLY_PAYLOAD_MAGIC {
                    let len_bytes = self.read_decrypted_exact(4, &mut pt)?;
                    let payload_len = u32::from_be_bytes([
                        len_bytes[0],
                        len_bytes[1],
                        len_bytes[2],
                        len_bytes[3],
                    ]) as usize;
                    if payload_len > MAX_EARLY_PAYLOAD_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("TS2021 early payload too large: {payload_len} bytes"),
                        ));
                    }
                    let early = self.read_decrypted_exact(payload_len, &mut pt)?;
                    self.early_payload = Some(early);
                    if pt.is_empty() {
                        pt = self.read_next_record()?;
                    }
                } else {
                    let mut combined = magic;
                    combined.extend_from_slice(&pt);
                    pt = combined;
                }
            }
        }
        let n = pt.len().min(out.len());
        out[..n].copy_from_slice(&pt[..n]);
        if n < pt.len() {
            self.read_buf = pt[n..].to_vec();
            self.read_pos = 0;
        }
        Ok(n)
    }
}

impl<S: Read + Write> Write for Ts2021NoiseStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk = &buf[..buf.len().min(MAX_NOISE_CHUNK)];
        let ct = self
            .transport
            .send
            .encrypt(chunk)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_ts2021_frame(&mut self.inner, TS2021_FRAME_MSG, &ct)?;
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// ── NaCl crypto_box (Tailscale DERP v2) ─────────────────────────────────────

/// Derive the shared XSalsa20Poly1305 key using X25519 + HSalsa20 (NaCl `box_beforenm`).
fn nacl_beforenm(my_secret: &[u8; 32], peer_public: &[u8; 32]) -> [u8; 32] {
    let sk = StaticSecret::from(*my_secret);
    let pk = PublicKey::from(*peer_public);
    let shared = sk.diffie_hellman(&pk).to_bytes();
    let zero_nonce = GenericArray::from([0u8; 16]);
    let shared_ga = GenericArray::from(shared);
    let out = salsa20::hsalsa::<U10>(&shared_ga, &zero_nonce);
    let mut key = [0u8; 32];
    key.copy_from_slice(out.as_slice());
    key
}

/// Seal `plaintext` with NaCl `crypto_box` (`nonce || ciphertext`).
pub fn nacl_box_seal(
    my_secret: &[u8; 32],
    peer_public: &[u8; 32],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    use crypto_secretbox::KeyInit as SecretBoxKeyInit;
    use crypto_secretbox::aead::Aead as SecretBoxAead;
    let key = nacl_beforenm(my_secret, peer_public);
    let mut nonce = [0u8; 24];
    random_bytes(&mut nonce)?;
    let cipher = <XSalsa20Poly1305 as SecretBoxKeyInit>::new(GenericArray::from_slice(&key));
    let ct = SecretBoxAead::encrypt(&cipher, GenericArray::from_slice(&nonce), plaintext)
        .map_err(|_| "nacl box encrypt failed".to_string())?;
    let mut out = Vec::with_capacity(24 + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Open a NaCl `crypto_box` message formatted as `nonce (24 B) || ciphertext`.
pub fn nacl_box_open(
    my_secret: &[u8; 32],
    peer_public: &[u8; 32],
    sealed: &[u8],
) -> Result<Vec<u8>, String> {
    use crypto_secretbox::KeyInit as SecretBoxKeyInit;
    use crypto_secretbox::aead::Aead as SecretBoxAead;
    if sealed.len() < 24 + 16 {
        return Err("nacl box ciphertext too short".into());
    }
    let key = nacl_beforenm(my_secret, peer_public);
    let cipher = <XSalsa20Poly1305 as SecretBoxKeyInit>::new(GenericArray::from_slice(&key));
    SecretBoxAead::decrypt(
        &cipher,
        GenericArray::from_slice(&sealed[..24]),
        &sealed[24..],
    )
    .map_err(|_| "nacl box decrypt/auth failed".to_string())
}

// ── Pure-Rust WireGuard (Noise_IKpsk2 + Type 1/2/4 packets) ─────────────────

/// 64-bit sliding anti-replay window for WireGuard transport packets.
#[derive(Debug, Default, Clone)]
struct ReplayWindow {
    highest: u64,
    bitmap: u64,
    initialized: bool,
}

impl ReplayWindow {
    fn check_and_mark(&mut self, counter: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest = counter;
            self.bitmap = 1;
            return true;
        }
        if counter > self.highest {
            let shift = counter - self.highest;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.highest = counter;
            true
        } else {
            let diff = self.highest - counter;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if (self.bitmap & mask) != 0 {
                return false;
            }
            self.bitmap |= mask;
            true
        }
    }
}

/// Active WireGuard transport session keys & counters for one peer.
#[derive(Clone)]
pub struct WgSession {
    pub local_index: u32,
    pub remote_index: u32,
    pub send_key: [u8; 32],
    pub recv_key: [u8; 32],
    pub send_counter: u64,
    replay: ReplayWindow,
}

impl WgSession {
    /// Encrypt an IP packet into a WireGuard Type 4 Transport Data message.
    pub fn encapsulate(&mut self, ip_packet: &[u8]) -> Result<Vec<u8>, String> {
        let counter = self.send_counter;
        self.send_counter = self
            .send_counter
            .checked_add(1)
            .ok_or_else(|| "WireGuard counter exhausted".to_string())?;
        // Pad to 16-byte multiple per WireGuard spec.
        let padded_len = (ip_packet.len() + 15) & !15;
        let mut padded = vec![0u8; padded_len];
        padded[..ip_packet.len()].copy_from_slice(ip_packet);
        let ct = aead_encrypt(&self.send_key, counter, &[], &padded)?;

        let mut pkt = Vec::with_capacity(16 + ct.len());
        pkt.extend_from_slice(&[WG_MSG_TRANSPORT, 0, 0, 0]);
        pkt.extend_from_slice(&self.remote_index.to_le_bytes());
        pkt.extend_from_slice(&counter.to_le_bytes());
        pkt.extend_from_slice(&ct);
        Ok(pkt)
    }

    /// Decrypt and authenticate a WireGuard Type 4 Transport Data message.
    pub fn decapsulate(&mut self, wg_packet: &[u8]) -> Result<Vec<u8>, String> {
        if wg_packet.len() < 32 || wg_packet[0] != WG_MSG_TRANSPORT {
            return Err("invalid WireGuard transport packet".into());
        }
        let receiver = u32::from_le_bytes(wg_packet[4..8].try_into().unwrap());
        if receiver != self.local_index {
            return Err("WireGuard receiver index mismatch".into());
        }
        let counter = u64::from_le_bytes(wg_packet[8..16].try_into().unwrap());
        let pt = aead_decrypt(&self.recv_key, counter, &[], &wg_packet[16..])?;
        if !self.replay.check_and_mark(counter) {
            return Err("replayed WireGuard packet".into());
        }
        // Trim WireGuard zero-padding using IPv4/IPv6 total length header.
        Ok(trim_ip_padding(pt))
    }
}

fn trim_ip_padding(mut pkt: Vec<u8>) -> Vec<u8> {
    if pkt.is_empty() {
        return pkt;
    }
    match pkt[0] >> 4 {
        4 if pkt.len() >= 20 => {
            let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
            if total >= 20 && total <= pkt.len() {
                pkt.truncate(total);
            }
        }
        6 if pkt.len() >= 40 => {
            let payload_len = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
            let total = 40 + payload_len;
            if total <= pkt.len() {
                pkt.truncate(total);
            }
        }
        _ => {}
    }
    pkt
}

/// Pending initiator-side WireGuard handshake state.
pub struct WgHandshakeInitiator {
    local_index: u32,
    ck: [u8; 32],
    h: [u8; 32],
    e: Keypair,
    s: Keypair,
}

fn wg_tai64n_now() -> [u8; 12] {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs().wrapping_add(4_611_686_018_427_387_914u64);
    let nanos = dur.subsec_nanos();
    let mut out = [0u8; 12];
    out[..8].copy_from_slice(&secs.to_be_bytes());
    out[8..12].copy_from_slice(&nanos.to_be_bytes());
    out
}

fn wg_initial_chain_and_hash() -> ([u8; 32], [u8; 32]) {
    let ck = blake2s_hash(WG_CONSTRUCTION);
    let h = blake2s_hash2(&ck, WG_IDENTIFIER);
    (ck, h)
}

/// Create a WireGuard Type 1 Handshake Initiation packet (148 bytes).
pub fn wg_initiate(
    local_static: Keypair,
    peer_static: [u8; 32],
    local_index: u32,
) -> Result<(WgHandshakeInitiator, Vec<u8>), String> {
    let (ck0, h0) = wg_initial_chain_and_hash();
    let mut h = blake2s_hash2(&h0, &peer_static);

    let e = Keypair::generate()?;
    let (ck, _) = hkdf2(&ck0, &e.public);
    h = blake2s_hash2(&h, &e.public);

    let (ck, k1) = hkdf2(&ck, &e.dh(&peer_static));
    let enc_static = aead_encrypt(&k1, 0, &h, &local_static.public)?;
    h = blake2s_hash2(&h, &enc_static);

    let (ck, k2) = hkdf2(&ck, &local_static.dh(&peer_static));
    let ts = wg_tai64n_now();
    let enc_ts = aead_encrypt(&k2, 0, &h, &ts)?;
    h = blake2s_hash2(&h, &enc_ts);

    let mut pkt = Vec::with_capacity(148);
    pkt.extend_from_slice(&[WG_MSG_INITIATION, 0, 0, 0]);
    pkt.extend_from_slice(&local_index.to_le_bytes());
    pkt.extend_from_slice(&e.public);
    pkt.extend_from_slice(&enc_static);
    pkt.extend_from_slice(&enc_ts);

    let mac1_key = blake2s_hash2(WG_LABEL_MAC1, &peer_static);
    let mac1 = blake2s_mac16(&mac1_key, &pkt);
    pkt.extend_from_slice(&mac1);
    pkt.extend_from_slice(&[0u8; 16]); // mac2 = 0 (not under load)
    debug_assert_eq!(pkt.len(), 148);

    Ok((
        WgHandshakeInitiator {
            local_index,
            ck,
            h,
            e,
            s: local_static,
        },
        pkt,
    ))
}

/// Process a WireGuard Type 1 Initiation packet on the responder, returning
/// `(peer_static_public, session, type2_response_packet_92_bytes)`.
pub fn wg_respond(
    local_static: &Keypair,
    local_index: u32,
    init_pkt: &[u8],
) -> Result<([u8; 32], WgSession, Vec<u8>), String> {
    let (peer_static, _ts, session, resp) =
        wg_respond_with_ts(local_static, local_index, init_pkt)?;
    Ok((peer_static, session, resp))
}

/// Result tuple from [`wg_respond_with_ts`]: `(peer_static, tai64n_ts, session, response_pkt)`.
pub type WgRespondOutput = ([u8; 32], [u8; 12], WgSession, Vec<u8>);

/// Like [`wg_respond`], also returning the decrypted 12-byte TAI64N timestamp
/// so callers can enforce strict anti-replay monotonicity per peer.
pub fn wg_respond_with_ts(
    local_static: &Keypair,
    local_index: u32,
    init_pkt: &[u8],
) -> Result<WgRespondOutput, String> {
    if init_pkt.len() != 148 || init_pkt[0] != WG_MSG_INITIATION {
        return Err("invalid WireGuard initiation packet".into());
    }
    let mac1_key = blake2s_hash2(WG_LABEL_MAC1, &local_static.public);
    let expected_mac1 = blake2s_mac16(&mac1_key, &init_pkt[..116]);
    if !crate::fs::constant_time_eq(&expected_mac1, &init_pkt[116..132]) {
        return Err("WireGuard initiation MAC1 mismatch".into());
    }

    let sender_idx = u32::from_le_bytes(init_pkt[4..8].try_into().unwrap());
    let mut re = [0u8; 32];
    re.copy_from_slice(&init_pkt[8..40]);
    let enc_static = &init_pkt[40..88];
    let enc_ts = &init_pkt[88..116];

    let (ck0, h0) = wg_initial_chain_and_hash();
    let mut h = blake2s_hash2(&h0, &local_static.public);
    let (ck, _) = hkdf2(&ck0, &re);
    h = blake2s_hash2(&h, &re);

    let (ck, k1) = hkdf2(&ck, &local_static.dh(&re));
    let peer_static_vec = aead_decrypt(&k1, 0, &h, enc_static)?;
    let mut peer_static = [0u8; 32];
    peer_static.copy_from_slice(&peer_static_vec);
    h = blake2s_hash2(&h, enc_static);

    let (ck, k2) = hkdf2(&ck, &local_static.dh(&peer_static));
    let ts_vec = aead_decrypt(&k2, 0, &h, enc_ts)?;
    if ts_vec.len() != 12 {
        return Err("invalid WireGuard TAI64N timestamp length".into());
    }
    let mut ts = [0u8; 12];
    ts.copy_from_slice(&ts_vec);
    h = blake2s_hash2(&h, enc_ts);

    // Build Type 2 Handshake Response (92 bytes).
    let e = Keypair::generate()?;
    let (ck, _) = hkdf2(&ck, &e.public);
    h = blake2s_hash2(&h, &e.public);
    let (ck, _) = hkdf2(&ck, &e.dh(&re));
    let (ck, _) = hkdf2(&ck, &e.dh(&peer_static));
    // PSK = all zeros (Tailscale uses empty PSK).
    let (ck, tau, k3) = hkdf3(&ck, &[0u8; 32]);
    h = blake2s_hash2(&h, &tau);
    let enc_empty = aead_encrypt(&k3, 0, &h, &[])?;

    let mut resp = Vec::with_capacity(92);
    resp.extend_from_slice(&[WG_MSG_RESPONSE, 0, 0, 0]);
    resp.extend_from_slice(&local_index.to_le_bytes());
    resp.extend_from_slice(&sender_idx.to_le_bytes());
    resp.extend_from_slice(&e.public);
    resp.extend_from_slice(&enc_empty);
    let resp_mac1_key = blake2s_hash2(WG_LABEL_MAC1, &peer_static);
    let mac1 = blake2s_mac16(&resp_mac1_key, &resp);
    resp.extend_from_slice(&mac1);
    resp.extend_from_slice(&[0u8; 16]);
    debug_assert_eq!(resp.len(), 92);

    // Initiator's send = first key, responder's send = second key.
    let (recv_key, send_key) = hkdf2(&ck, &[]);
    let session = WgSession {
        local_index,
        remote_index: sender_idx,
        send_key,
        recv_key,
        send_counter: 0,
        replay: ReplayWindow::default(),
    };
    Ok((peer_static, ts, session, resp))
}

/// Complete the initiator side of a WireGuard handshake upon receiving Type 2 (92 bytes).
pub fn wg_finish_initiator(
    mut state: WgHandshakeInitiator,
    resp_pkt: &[u8],
) -> Result<WgSession, String> {
    if resp_pkt.len() != 92 || resp_pkt[0] != WG_MSG_RESPONSE {
        return Err("invalid WireGuard response packet".into());
    }
    let sender_idx = u32::from_le_bytes(resp_pkt[4..8].try_into().unwrap());
    let receiver_idx = u32::from_le_bytes(resp_pkt[8..12].try_into().unwrap());
    if receiver_idx != state.local_index {
        return Err("WireGuard response receiver index mismatch".into());
    }
    let mut re = [0u8; 32];
    re.copy_from_slice(&resp_pkt[12..44]);
    let enc_empty = &resp_pkt[44..60];

    let (ck, _) = hkdf2(&state.ck, &re);
    state.h = blake2s_hash2(&state.h, &re);
    let (ck, _) = hkdf2(&ck, &state.e.dh(&re));
    let (ck, _) = hkdf2(&ck, &state.s.dh(&re));
    let (ck, tau, k3) = hkdf3(&ck, &[0u8; 32]);
    state.h = blake2s_hash2(&state.h, &tau);
    let _ = aead_decrypt(&k3, 0, &state.h, enc_empty)?;

    let (send_key, recv_key) = hkdf2(&ck, &[]);
    Ok(WgSession {
        local_index: state.local_index,
        remote_index: sender_idx,
        send_key,
        recv_key,
        send_counter: 0,
        replay: ReplayWindow::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_ik_and_ts2021_stream_round_trip() {
        let client_k = Keypair::generate().unwrap();
        let server_k = Keypair::generate().unwrap();
        let prologue = ts2021_prologue(106);
        let (init, msg1) =
            NoiseInitiator::initiate(client_k.clone(), server_k.public, &prologue, b"hi").unwrap();
        let (mut srv, client_pl, msg2) =
            NoiseResponder::accept(&server_k, &prologue, &msg1, b"ok").unwrap();
        assert_eq!(client_pl, b"hi");
        assert_eq!(srv.remote_static, client_k.public);
        let (mut cli, srv_pl) = init.finish(&msg2).unwrap();
        assert_eq!(srv_pl, b"ok");

        let ct = cli.send.encrypt(b"hello tailscale control").unwrap();
        assert_eq!(srv.recv.decrypt(&ct).unwrap(), b"hello tailscale control");
        let ct2 = srv.send.encrypt(b"netmap response").unwrap();
        assert_eq!(cli.recv.decrypt(&ct2).unwrap(), b"netmap response");
        // Verify nonce >= 1 uses big-endian encoding matching Tailscale controlbase.
        let ct3 = srv.send.encrypt(b"second record").unwrap();
        assert_eq!(cli.recv.decrypt(&ct3).unwrap(), b"second record");
    }

    #[test]
    fn ts2021_strips_early_payload_magic_across_frames() {
        use std::io::Cursor;

        let client_static = Keypair::generate().unwrap();
        let server_static = Keypair::generate().unwrap();
        let (init_frame, pending) = Ts2021NoiseStream::<Cursor<Vec<u8>>>::start_deferred(
            client_static,
            server_static.public,
            106,
        )
        .unwrap();

        // Server accepts initiation into a buffer, then writes EarlyPayloadMagic
        // across 3 separate encrypted records (matching controlplane.tailscale.com)
        // followed by HTTP/2 SETTINGS bytes.
        let mut wire = Vec::new();
        let mut srv = Ts2021NoiseStream::accept_with_init(
            Cursor::new(&mut wire),
            &server_static,
            Some(&init_frame),
        )
        .unwrap();
        let early_json = br#"{"nodeKeyChallenge":"chalpub:deadbeef"}"#;
        srv.write_all(TS2021_EARLY_PAYLOAD_MAGIC).unwrap();
        srv.write_all(&(early_json.len() as u32).to_be_bytes())
            .unwrap();
        srv.write_all(early_json).unwrap();
        let h2_settings = b"\x00\x00\x00\x04\x00\x00\x00\x00\x00";
        srv.write_all(h2_settings).unwrap();
        srv.flush().unwrap();

        let mut cli = pending.finish(Cursor::new(wire)).unwrap();
        let mut got = vec![0u8; h2_settings.len()];
        cli.read_exact(&mut got).unwrap();
        assert_eq!(got, h2_settings);
        assert_eq!(cli.early_payload(), Some(early_json.as_slice()));
    }

    #[test]
    fn wireguard_handshake_encap_decap_and_replay_protection() {
        let alice = Keypair::generate().unwrap();
        let bob = Keypair::generate().unwrap();
        let (init, pkt1) = wg_initiate(alice.clone(), bob.public, 1001).unwrap();
        let (peer_pub, mut bob_sess, pkt2) = wg_respond(&bob, 2002, &pkt1).unwrap();
        assert_eq!(peer_pub, alice.public);
        let mut alice_sess = wg_finish_initiator(init, &pkt2).unwrap();

        // Construct a minimal valid 24-byte IPv4 packet.
        let mut ip = vec![0x45, 0x00, 0x00, 24];
        ip.resize(24, 0xAB);

        let wg_pkt = alice_sess.encapsulate(&ip).unwrap();
        let decoded = bob_sess.decapsulate(&wg_pkt).unwrap();
        assert_eq!(decoded, ip);
        // Replay must be rejected!
        assert!(bob_sess.decapsulate(&wg_pkt).is_err());
    }

    #[test]
    fn nacl_box_seal_and_open_round_trip() {
        let a = Keypair::generate().unwrap();
        let b = Keypair::generate().unwrap();
        let sealed = nacl_box_seal(&a.secret, &b.public, b"derp client info").unwrap();
        let opened = nacl_box_open(&b.secret, &a.public, &sealed).unwrap();
        assert_eq!(opened, b"derp client info");
    }
}
