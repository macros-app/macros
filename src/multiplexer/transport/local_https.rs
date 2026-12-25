//! Local / LAN HTTPS transport (`LocalHttpsTransport`): standard TCP + `rustls`
//! (`ring` provider) with a self-signed `rcgen` certificate and SHA-256 DER
//! fingerprint pinning.
//!
//! Used for local development, LAN sharing without Tailscale, and fast
//! deterministic loopback TLS+WebSocket integration tests in CI.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, StreamOwned};
use sha2::{Digest, Sha256};

use super::{
    MultiplexerConn, MultiplexerStream, MultiplexerTransport, PeerIdentity, TransportStatus,
};

#[cfg(test)]
pub use ::tailnet::tls::client_tls_config;

/// TLS-wrapped blocking TCP stream implementing [`MultiplexerStream`].
/// Completes the TLS handshake lazily on the per-connection thread so slow
/// clients never stall the transport accept loop.
pub struct LocalTlsStream {
    inner: StreamOwned<rustls::ServerConnection, TcpStream>,
}

impl LocalTlsStream {
    fn ensure_handshaken(&mut self) -> io::Result<()> {
        while self.inner.conn.is_handshaking() {
            self.inner.conn.complete_io(&mut self.inner.sock)?;
        }
        Ok(())
    }
}

impl Read for LocalTlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ensure_handshaken()?;
        self.inner.read(buf)
    }
}

impl Write for LocalTlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ensure_handshaken()?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.ensure_handshaken()?;
        self.inner.flush()
    }
}

impl MultiplexerStream for LocalTlsStream {
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.get_ref().set_read_timeout(dur)
    }

    fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.get_ref().set_write_timeout(dur)
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.get_ref().set_nonblocking(nonblocking)
    }
}

/// Generated self-signed certificate + key + SHA-256 fingerprint.
pub struct SelfSignedIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivateKeyDer<'static>,
    /// Lowercase hex SHA-256 digest of `cert_der`.
    pub fingerprint_sha256: String,
}

/// Generate a fresh ECDSA P-256 self-signed certificate using `ring` (never
/// `aws-lc-rs`) valid for `localhost`, `127.0.0.1`, `::1`, and any extra SANs.
pub fn generate_self_signed(extra_sans: &[String]) -> Result<SelfSignedIdentity, String> {
    let mut sans = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    for s in extra_sans {
        if !s.is_empty() && !sans.contains(s) {
            sans.push(s.clone());
        }
    }
    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("generate TLS keypair: {e}"))?;
    let mut params =
        rcgen::CertificateParams::new(sans).map_err(|e| format!("TLS cert params: {e}"))?;
    params.distinguished_name.push(
        rcgen::DnType::CommonName,
        rcgen::DnValue::Utf8String("Macros Multiplexer".to_string()),
    );
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign TLS cert: {e}"))?;
    let cert_der = cert.der().clone();
    let fingerprint_sha256 = crate::util::hex_encode(Sha256::digest(cert_der.as_ref()));
    let key_der = PrivateKeyDer::Pkcs8(key_pair.serialize_der().into());
    Ok(SelfSignedIdentity {
        cert_der,
        key_der,
        fingerprint_sha256,
    })
}

/// Load a persisted self-signed Local HTTPS identity from `state_dir`
/// (`local-https.crt` + `local-https.key`), or generate and atomically persist
/// a fresh ECDSA P-256 identity if absent or corrupt. When `state_dir` is `None`
/// (tests, `--ephemeral`), generates an ephemeral in-memory identity.
pub fn load_or_generate_self_signed(
    state_dir: Option<&Path>,
    extra_sans: &[String],
) -> Result<SelfSignedIdentity, String> {
    let Some(dir) = state_dir else {
        return generate_self_signed(extra_sans);
    };
    let cert_path = dir.join("local-https.crt");
    let key_path = dir.join("local-https.key");
    if let (Ok(cert_pem), Ok(key_pem)) = (
        std::fs::read_to_string(&cert_path),
        std::fs::read_to_string(&key_path),
    ) && let Ok(id) = parse_persisted_identity(&cert_pem, &key_pem)
    {
        return Ok(id);
    }

    let mut sans = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    for s in extra_sans {
        if !s.is_empty() && !sans.contains(s) {
            sans.push(s.clone());
        }
    }
    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("generate TLS keypair: {e}"))?;
    let mut params =
        rcgen::CertificateParams::new(sans).map_err(|e| format!("TLS cert params: {e}"))?;
    params.distinguished_name.push(
        rcgen::DnType::CommonName,
        rcgen::DnValue::Utf8String("Macros Multiplexer".to_string()),
    );
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign TLS cert: {e}"))?;
    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();
    let _ = crate::multiplexer::write_bytes_atomic_private(&key_path, key_pem.as_bytes());
    let _ = crate::multiplexer::write_bytes_atomic_private(&cert_path, cert_pem.as_bytes());
    let cert_der = cert.der().clone();
    let fingerprint_sha256 = crate::util::hex_encode(Sha256::digest(cert_der.as_ref()));
    let key_der = PrivateKeyDer::Pkcs8(key_pair.serialize_der().into());
    Ok(SelfSignedIdentity {
        cert_der,
        key_der,
        fingerprint_sha256,
    })
}

fn parse_persisted_identity(cert_pem: &str, key_pem: &str) -> Result<SelfSignedIdentity, String> {
    // Validate key matches cert via `tailnet::acme::certified_key_from_pem`.
    let ck = ::tailnet::acme::certified_key_from_pem(cert_pem, key_pem)?;
    let cert_der = ck
        .cert
        .first()
        .cloned()
        .ok_or_else(|| "empty certificate chain".to_string())?;
    let key_bytes = decode_pem_block(key_pem, "PRIVATE KEY")?;
    let key_der =
        PrivateKeyDer::try_from(key_bytes).map_err(|e| format!("parse private key DER: {e}"))?;
    let fingerprint_sha256 = crate::util::hex_encode(Sha256::digest(cert_der.as_ref()));
    Ok(SelfSignedIdentity {
        cert_der,
        key_der,
        fingerprint_sha256,
    })
}

fn decode_pem_block(pem: &str, label: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).ok_or_else(|| format!("missing {begin}"))? + begin.len();
    let rest = &pem[start..];
    let stop = rest.find(&end).ok_or_else(|| format!("missing {end}"))?;
    let body: String = rest[..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|e| format!("base64 decode PEM {label}: {e}"))
}

/// A local TCP + `rustls` HTTPS listener implementing [`MultiplexerTransport`].
pub struct LocalHttpsTransport {
    listener: TcpListener,
    local_addr: SocketAddr,
    tls_config: Arc<ServerConfig>,
    fingerprint: String,
    advertised_host: String,
    stop: Arc<AtomicBool>,
}

impl LocalHttpsTransport {
    /// Bind `bind_ip:port` with an ephemeral in-memory self-signed certificate
    /// (pass `port = 0` for an ephemeral port in tests).
    pub fn bind(bind_ip: IpAddr, port: u16, advertised_host: Option<String>) -> io::Result<Self> {
        Self::bind_with_state_dir(bind_ip, port, advertised_host, None)
    }

    /// Bind `bind_ip:port`, loading or persisting `local-https.{crt,key}` under
    /// `state_dir` when `Some` so the SHA-256 fingerprint stays stable across restarts.
    pub fn bind_with_state_dir(
        bind_ip: IpAddr,
        port: u16,
        advertised_host: Option<String>,
        state_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(bind_ip, port))?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let host_label = advertised_host.unwrap_or_else(|| match bind_ip {
            IpAddr::V4(v4) if v4.is_unspecified() => Ipv4Addr::LOCALHOST.to_string(),
            IpAddr::V6(v6) if v6.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.to_string(),
            other => other.to_string(),
        });
        let extra = vec![host_label.clone(), local_addr.ip().to_string()];
        let id = load_or_generate_self_signed(state_dir, &extra).map_err(io::Error::other)?;
        let tls_config = ServerConfig::builder_with_provider(::tailnet::tls::crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| io::Error::other(format!("rustls versions: {e}")))?
            .with_no_client_auth()
            .with_single_cert(vec![id.cert_der], id.key_der)
            .map_err(|e| io::Error::other(format!("rustls server cert: {e}")))?;

        Ok(Self {
            listener,
            local_addr,
            tls_config: Arc::new(tls_config),
            fingerprint: id.fingerprint_sha256,
            advertised_host: host_label,
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl MultiplexerTransport for LocalHttpsTransport {
    fn status(&self) -> TransportStatus {
        if self.stop.load(Ordering::Relaxed) {
            return TransportStatus::Disconnected;
        }
        let auth = self.authority();
        TransportStatus::Online {
            fqdn: self.advertised_host.clone(),
            base_url: format!("https://{auth}"),
            bind_addr: self.local_addr.to_string(),
            cert_fingerprint: Some(self.fingerprint.clone()),
            cert_valid_days: None,
            derp_region: None,
        }
    }

    fn accept(&self) -> io::Result<MultiplexerConn> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transport stopped",
            ));
        }
        let (tcp, remote_addr) = self.listener.accept()?;
        tcp.set_nonblocking(false)?;
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));

        let conn = rustls::ServerConnection::new(self.tls_config.clone())
            .map_err(|e| io::Error::other(format!("rustls ServerConnection: {e}")))?;

        Ok(MultiplexerConn {
            stream: Box::new(LocalTlsStream {
                inner: StreamOwned::new(conn, tcp),
            }),
            peer: PeerIdentity::local(remote_addr),
        })
    }

    fn authority(&self) -> String {
        if self.advertised_host.contains(':') && !self.advertised_host.starts_with('[') {
            format!("[{}]:{}", self.advertised_host, self.local_addr.port())
        } else {
            format!("{}:{}", self.advertised_host, self.local_addr.port())
        }
    }

    fn cert_fingerprint(&self) -> Option<String> {
        Some(self.fingerprint.clone())
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake any listener wait cleanly if needed.
        let _ = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::ServerName;

    #[test]
    fn local_https_accepts_pinned_client_and_rejects_wrong_fingerprint() {
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        let t2 = transport.clone();
        let server_thread = std::thread::spawn(move || {
            for _ in 0..2 {
                loop {
                    match t2.accept() {
                        Ok(mut conn) => {
                            let mut buf = [0u8; 4];
                            let _ = conn.stream.read_exact(&mut buf);
                            let _ = conn.stream.write_all(b"pong");
                            let _ = conn.stream.flush();
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            }
        });

        // Valid pinned fingerprint succeeds.
        let cfg_ok = client_tls_config(Some(&fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg_ok, ServerName::try_from("localhost").unwrap())
                .unwrap();
        let mut stream = StreamOwned::new(conn, sock);
        stream.write_all(b"ping").unwrap();
        stream.flush().unwrap();
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"pong");

        // Wrong fingerprint is rejected during TLS handshake.
        let bad_fp = "0".repeat(64);
        let cfg_bad = client_tls_config(Some(&bad_fp)).unwrap();
        let sock2 = TcpStream::connect(addr).unwrap();
        let conn2 =
            rustls::ClientConnection::new(cfg_bad, ServerName::try_from("localhost").unwrap())
                .unwrap();
        let mut stream2 = StreamOwned::new(conn2, sock2);
        assert!(stream2.write_all(b"ping").is_err());

        transport.shutdown();
        let _ = server_thread.join();
    }

    #[test]
    fn persisted_local_https_identity_keeps_stable_fingerprint_and_recovers_corrupt_key() {
        let dir =
            std::env::temp_dir().join(format!("macros-local-https-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let id1 = load_or_generate_self_signed(Some(&dir), &["127.0.0.1".into()]).unwrap();
        let id2 = load_or_generate_self_signed(Some(&dir), &["127.0.0.1".into()]).unwrap();
        assert_eq!(id1.fingerprint_sha256, id2.fingerprint_sha256);

        // Ephemeral (`None`) always creates a distinct identity.
        let ephem = load_or_generate_self_signed(None, &["127.0.0.1".into()]).unwrap();
        assert_ne!(ephem.fingerprint_sha256, id1.fingerprint_sha256);

        // Corrupting the key file triggers clean regeneration.
        std::fs::write(dir.join("local-https.key"), b"not-a-pem").unwrap();
        let id3 = load_or_generate_self_signed(Some(&dir), &["127.0.0.1".into()]).unwrap();
        assert_ne!(id3.fingerprint_sha256, id1.fingerprint_sha256);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
