//! Shared `ring`-based `rustls` TLS provider and WebPKI / SHA-256 fingerprint-pinned
//! client configuration (strictly zero `aws-lc-rs`).

use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ResolvesServerCert;
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::fs::constant_time_eq;

/// Shared `ring` [`rustls::crypto::CryptoProvider`] instance.
///
/// `rustls` deprecates `ring::default_provider` because *ring* lacks
/// post-quantum key exchange, while our workspace intentionally standardizes
/// on pure-Rust *ring* with zero `aws-lc-rs`.
#[allow(deprecated)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: OnceLock<Arc<rustls::crypto::CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

/// A `rustls` client certificate verifier that pins a specific SHA-256 DER
/// certificate fingerprint.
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
        let got = crate::hex::encode(Sha256::digest(end_entity.as_ref()));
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

/// Build a `rustls::ClientConfig` using the `ring` provider:
/// - When `pinned_fingerprint` is `Some(hex_sha256)`, verifies the server's
///   exact certificate DER SHA-256 fingerprint.
/// - When `None`, verifies against WebPKI + OS native trust roots.
pub fn client_tls_config(pinned_fingerprint: Option<&str>) -> Result<Arc<ClientConfig>, String> {
    if let Some(fp) = pinned_fingerprint {
        let expected = fp.trim().to_ascii_lowercase();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid SHA-256 certificate fingerprint (expected 64 hex chars)".into());
        }
        let provider = crypto_provider();
        let cfg = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("rustls client versions: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedFingerprintVerifier {
                expected_sha256_hex: expected,
                provider,
            }))
            .with_no_client_auth();
        return Ok(Arc::new(cfg));
    }

    // Cache WebPKI + OS native trust roots once per process instead of reloading
    // Keychain / OS certs on every HTTPS request.
    static DEFAULT_CFG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    DEFAULT_CFG
        .get_or_init(|| {
            let provider = crypto_provider();
            let mut roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let native = rustls_native_certs::load_native_certs();
            for cert in native.certs {
                let _ = roots.add(cert);
            }
            let cfg = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("rustls client versions: {e}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Ok(Arc::new(cfg))
        })
        .clone()
}

/// Build a `rustls::ServerConfig` using the `ring` provider and `resolver`.
pub fn server_tls_config(
    resolver: Arc<dyn ResolvesServerCert>,
) -> Result<Arc<ServerConfig>, String> {
    ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS versions: {e}"))
        .map(|b| Arc::new(b.with_no_client_auth().with_cert_resolver(resolver)))
}
