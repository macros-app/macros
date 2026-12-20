//! Local / LAN HTTPS transport (`LocalHttpsTransport`): standard TCP + `rustls`
//! (`ring` provider) with a self-signed `rcgen` certificate and SHA-256 DER
//! fingerprint pinning.
//!
//! Used for local development, LAN sharing without Tailscale, and fast
//! deterministic loopback TLS+WebSocket integration tests in CI.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};

use super::{MuxConn, MuxStream, MuxTransport, PeerIdentity, TransportStatus};
use crate::mux::constant_time_eq;

/// TLS-wrapped blocking TCP stream implementing [`MuxStream`].
pub struct LocalTlsStream {
    inner: StreamOwned<rustls::ServerConnection, TcpStream>,
}

impl Read for LocalTlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for LocalTlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl MuxStream for LocalTlsStream {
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
        rcgen::DnValue::Utf8String("Macros Mux".to_string()),
    );
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign TLS cert: {e}"))?;
    let cert_der = cert.der().clone();
    let fingerprint_sha256 = hex::encode(Sha256::digest(cert_der.as_ref()));
    let key_der = PrivateKeyDer::Pkcs8(key_pair.serialize_der().into());
    Ok(SelfSignedIdentity {
        cert_der,
        key_der,
        fingerprint_sha256,
    })
}

/// A local TCP + `rustls` HTTPS listener implementing [`MuxTransport`].
pub struct LocalHttpsTransport {
    listener: TcpListener,
    local_addr: SocketAddr,
    tls_config: Arc<ServerConfig>,
    fingerprint: String,
    advertised_host: String,
    stop: Arc<AtomicBool>,
}

impl LocalHttpsTransport {
    /// Bind `bind_ip:port` (pass `port = 0` for an ephemeral port in tests).
    pub fn bind(bind_ip: IpAddr, port: u16, advertised_host: Option<String>) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(bind_ip, port))?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let host_label = advertised_host.unwrap_or_else(|| match bind_ip {
            IpAddr::V4(v4) if v4.is_unspecified() => Ipv4Addr::LOCALHOST.to_string(),
            other => other.to_string(),
        });
        let extra = vec![host_label.clone(), local_addr.ip().to_string()];
        let id = generate_self_signed(&extra).map_err(io::Error::other)?;
        let tls_config = ServerConfig::builder_with_provider(crate::net::crypto_provider())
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

impl MuxTransport for LocalHttpsTransport {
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

    fn accept(&self) -> io::Result<MuxConn> {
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

        let mut conn = rustls::ServerConnection::new(self.tls_config.clone())
            .map_err(|e| io::Error::other(format!("rustls ServerConnection: {e}")))?;
        let mut tls_stream = StreamOwned::new(conn, tcp);
        // Complete TLS handshake eagerly so bad handshakes never stall HTTP parsing.
        tls_stream
            .conn
            .complete_io(&mut tls_stream.sock)
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    format!("TLS handshake: {e}"),
                )
            })?;
        conn = tls_stream.conn;
        let tcp = tls_stream.sock;

        Ok(MuxConn {
            stream: Box::new(LocalTlsStream {
                inner: StreamOwned::new(conn, tcp),
            }),
            peer: PeerIdentity::local(remote_addr),
        })
    }

    fn authority(&self) -> String {
        format!("{}:{}", self.advertised_host, self.local_addr.port())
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

/// A `rustls` client certificate verifier that pins a specific SHA-256 DER
/// certificate fingerprint (used when attaching to a self-signed
/// [`LocalHttpsTransport`] host).
#[derive(Debug)]
struct PinnedFingerprintVerifier {
    expected_sha256_hex: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedFingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = hex::encode(Sha256::digest(end_entity.as_ref()));
        if constant_time_eq(got.as_bytes(), self.expected_sha256_hex.as_bytes()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(format!(
                "TLS certificate fingerprint mismatch: expected {}, got {got}",
                self.expected_sha256_hex
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Build a `rustls::ClientConfig` using Macros' `ring` provider:
/// - When `pinned_fingerprint` is `Some(hex_sha256)`, verifies the server's
///   exact certificate fingerprint (for `LocalHttpsTransport`).
/// - When `None`, verifies against standard WebPKI + OS native roots (for real
///   Let's Encrypt `*.ts.net` Tailscale certificates).
pub fn client_tls_config(pinned_fingerprint: Option<&str>) -> Result<Arc<ClientConfig>, String> {
    let provider = crate::net::crypto_provider();
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls client versions: {e}"))?;

    let cfg = if let Some(fp) = pinned_fingerprint {
        let expected = fp.trim().to_ascii_lowercase();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid SHA-256 certificate fingerprint (expected 64 hex chars)".into());
        }
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedFingerprintVerifier {
                expected_sha256_hex: expected,
                provider,
            }))
            .with_no_client_auth()
    } else {
        let mut roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };

    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
