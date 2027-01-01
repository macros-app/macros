//! Pure-Rust RFC 8555 ACME DNS-01 certificate issuance and hot-reloading TLS
//! resolver for `*.ts.net` domains using `ring` (ES256 JWS) + `rcgen` (CSR) +
//! Tailscale `/machine/set-dns`. Zero external ACME crates, zero `aws-lc-rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use rcgen::{CertificateParams, DistinguishedName, KeyPair as RcgenKeyPair};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::fs::{write_bytes_atomic_private, write_json_atomic};
use crate::http::{HttpResp, MAX_HTTP_BODY, http1_request};

/// Production Let's Encrypt ACME v2 directory URL (overridable via `TAILNET_ACME_DIRECTORY` or `MULTIPLEXER_ACME_DIRECTORY`).
pub const LETS_ENCRYPT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";

/// Hot-reloading TLS certificate resolver shared with `rustls::ServerConfig`.
#[derive(Debug, Default)]
pub struct HotCertResolver {
    current: RwLock<Option<Arc<CertifiedKey>>>,
}

impl HotCertResolver {
    pub fn new(initial: Option<Arc<CertifiedKey>>) -> Self {
        Self {
            current: RwLock::new(initial),
        }
    }

    pub fn update_from_pem(&self, cert_pem: &str, key_pem: &str) -> Result<(), String> {
        let ck = certified_key_from_pem(cert_pem, key_pem)?;
        *self.current.write().unwrap() = Some(ck);
        Ok(())
    }

    pub fn has_cert(&self) -> bool {
        self.current.read().unwrap().is_some()
    }
}

impl ResolvesServerCert for HotCertResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.current.read().unwrap().clone()
    }
}

/// Parse PEM certificate chain + PKCS#8 private key into a `ring`-backed `CertifiedKey`.
pub fn certified_key_from_pem(cert_pem: &str, key_pem: &str) -> Result<Arc<CertifiedKey>, String> {
    let certs: Vec<CertificateDer<'static>> = pem_blocks(cert_pem, "CERTIFICATE")
        .into_iter()
        .map(CertificateDer::from)
        .collect();
    if certs.is_empty() {
        return Err("no CERTIFICATE block in PEM".into());
    }
    let key_der = pem_blocks(key_pem, "PRIVATE KEY")
        .into_iter()
        .next()
        .ok_or_else(|| "no PRIVATE KEY block in PEM".to_string())?;
    let pkey = PrivateKeyDer::try_from(key_der)
        .map_err(|e| format!("invalid PKCS#8 private key DER: {e}"))?;
    let provider = crate::tls::crypto_provider();
    let signing_key = provider
        .key_provider
        .load_private_key(pkey)
        .map_err(|e| format!("load signing key: {e}"))?;
    Ok(Arc::new(CertifiedKey::new(certs, signing_key)))
}

/// Extract all DER-decoded blocks matching `-----BEGIN <label>-----` ... `-----END <label>-----`.
pub fn pem_blocks(pem: &str, label: &str) -> Vec<Vec<u8>> {
    use base64::engine::general_purpose::STANDARD as B64;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut in_block = false;
    let mut acc = String::new();
    for line in pem.lines() {
        let t = line.trim();
        if t == begin {
            in_block = true;
            acc.clear();
        } else if t == end && in_block {
            in_block = false;
            if let Ok(der) = B64.decode(&acc) {
                out.push(der);
            }
        } else if in_block {
            acc.push_str(t);
        }
    }
    out
}

/// Cached certificate bundle on disk (`<certs_dir>/<domain>.crt`, `.key`, `.meta.json`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CertMeta {
    domain: String,
    issued_unix: u64,
    /// Conservative renewal timestamp (60 days after issuance for 90-day certs).
    renew_after_unix: u64,
}

/// Load a still-valid cached certificate from `certs_dir` for `domain`, if present.
pub fn load_cached_cert(certs_dir: &Path, domain: &str) -> Option<(String, String)> {
    let (crt_p, key_p, meta_p) = cert_paths(certs_dir, domain);
    let meta: CertMeta = serde_json::from_str(&std::fs::read_to_string(meta_p).ok()?).ok()?;
    let now = now_unix();
    if now >= meta.renew_after_unix {
        return None;
    }
    let crt = std::fs::read_to_string(crt_p).ok()?;
    let key = std::fs::read_to_string(key_p).ok()?;
    // Verify it parses cleanly before accepting.
    certified_key_from_pem(&crt, &key).ok()?;
    Some((crt, key))
}

/// Atomically persist certificate PEM, private key PEM (`0600`), and renewal metadata.
pub fn save_cached_cert(
    certs_dir: &Path,
    domain: &str,
    cert_pem: &str,
    key_pem: &str,
) -> Result<(), String> {
    std::fs::create_dir_all(certs_dir)
        .map_err(|e| format!("create certs dir {}: {e}", certs_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(certs_dir, std::fs::Permissions::from_mode(0o700));
    }
    let (crt_p, key_p, meta_p) = cert_paths(certs_dir, domain);
    write_bytes_atomic_private(&crt_p, cert_pem.as_bytes())?;
    write_bytes_atomic_private(&key_p, key_pem.as_bytes())?;
    let now = now_unix();
    let meta = CertMeta {
        domain: domain.to_string(),
        issued_unix: now,
        renew_after_unix: now + 60 * 24 * 3600,
    };
    write_json_atomic(&meta_p, &meta)?;
    Ok(())
}

fn cert_paths(certs_dir: &Path, domain: &str) -> (PathBuf, PathBuf, PathBuf) {
    let mut safe: String = domain
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while safe.contains("..") {
        safe = safe.replace("..", "_");
    }
    let safe = safe.trim_matches('.');
    let stem = if safe.is_empty() { "cert" } else { safe };
    (
        certs_dir.join(format!("{stem}.crt")),
        certs_dir.join(format!("{stem}.key")),
        certs_dir.join(format!("{stem}.meta.json")),
    )
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ── RFC 8555 ACME DNS-01 Client ─────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcmeDirectory {
    new_nonce: String,
    new_account: String,
    new_order: String,
}

#[derive(Debug, Deserialize)]
struct AcmeOrder {
    status: String,
    #[serde(default)]
    authorizations: Vec<String>,
    finalize: String,
    #[serde(default)]
    certificate: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AcmeAuthz {
    #[serde(default)]
    status: String,
    #[serde(default)]
    challenges: Vec<AcmeChallenge>,
}

#[derive(Debug, Deserialize)]
struct AcmeChallenge {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    token: String,
}

/// Issue a TLS certificate for `domain` via RFC 8555 ACME DNS-01, invoking
/// `publish_txt(domain, txt_value)` (which calls Tailscale `/machine/set-dns`).
///
/// Honors `TAILNET_ACME_DIRECTORY` / `MULTIPLEXER_ACME_DIRECTORY` (falls back to Let's Encrypt production).
/// Returns `(cert_chain_pem, private_key_pem)`.
pub fn issue_cert_dns01<F>(
    directory_url: Option<&str>,
    domain: &str,
    publish_txt: F,
) -> Result<(String, String), String>
where
    F: FnMut(&str, &str) -> Result<(), String>,
{
    let never_stop = std::sync::atomic::AtomicBool::new(false);
    issue_cert_dns01_with_account_dir(directory_url, None, domain, &never_stop, publish_txt)
}

/// Same as [`issue_cert_dns01`], persisting/reusing the ACME ES256 account key
/// under `account_dir` (`mode 0600`) to avoid Let's Encrypt account rate limits.
pub fn issue_cert_dns01_with_account_dir<F>(
    directory_url: Option<&str>,
    account_dir: Option<&Path>,
    domain: &str,
    stop: &std::sync::atomic::AtomicBool,
    mut publish_txt: F,
) -> Result<(String, String), String>
where
    F: FnMut(&str, &str) -> Result<(), String>,
{
    let env_dir = std::env::var("TAILNET_ACME_DIRECTORY")
        .ok()
        .or_else(|| std::env::var("MULTIPLEXER_ACME_DIRECTORY").ok());
    let dir_url = directory_url
        .or(env_dir.as_deref())
        .unwrap_or(LETS_ENCRYPT_DIRECTORY);
    let is_local_mock =
        dir_url.starts_with("http://127.0.0.1") || dir_url.starts_with("http://localhost");

    // 1. Fetch ACME directory.
    let dir_resp = acme_http("GET", dir_url, None, &[])?;
    if dir_resp.status != 200 {
        return Err(format!(
            "ACME GET directory failed: HTTP {}",
            dir_resp.status
        ));
    }
    let dir: AcmeDirectory =
        serde_json::from_slice(&dir_resp.body).map_err(|e| format!("parse ACME directory: {e}"))?;

    // 2. Load or generate P-256 account keypair + JWK thumbprint.
    let rng = SystemRandom::new();
    let acct_key_path = account_dir.map(|d| d.join("acme-account.pkcs8"));
    let pkcs8_bytes: Vec<u8> = if let Some(ref p) = acct_key_path
        && let Ok(existing) = std::fs::read(p)
        && EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &existing, &rng).is_ok()
    {
        existing
    } else {
        let generated = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "generate ACME account key failed".to_string())?;
        let bytes = generated.as_ref().to_vec();
        if let Some(ref p) = acct_key_path {
            let _ = write_bytes_atomic_private(p, &bytes);
        }
        bytes
    };
    let acct_key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes, &rng)
        .map_err(|_| "load ACME account key failed".to_string())?;
    let (jwk, thumbprint) = es256_jwk_and_thumbprint(&acct_key)?;

    // 3. Fetch initial Replay-Nonce.
    let nonce_resp = acme_http("HEAD", &dir.new_nonce, None, &[])?;
    let mut nonce = nonce_resp
        .header("replay-nonce")
        .ok_or("ACME newNonce missing Replay-Nonce header")?
        .to_string();

    // 4. Register (or fetch existing) account (`termsOfServiceAgreed: true`).
    let acct_payload = serde_json::json!({ "termsOfServiceAgreed": true });
    let acct_resp = jws_post(
        &dir.new_account,
        &acct_key,
        Some(&jwk),
        None,
        &mut nonce,
        &acct_payload,
    )?;
    let kid = acct_resp
        .header("location")
        .ok_or("ACME newAccount missing Location header")?
        .to_string();

    // 5. Create order for `domain`.
    let order_payload = serde_json::json!({
        "identifiers": [{ "type": "dns", "value": domain }]
    });
    let order_resp = jws_post(
        &dir.new_order,
        &acct_key,
        None,
        Some(&kid),
        &mut nonce,
        &order_payload,
    )?;
    let order_url = order_resp
        .header("location")
        .unwrap_or(&dir.new_order)
        .to_string();
    let mut order: AcmeOrder =
        serde_json::from_slice(&order_resp.body).map_err(|e| format!("parse ACME order: {e}"))?;

    // 6. Satisfy each pending DNS-01 authorization via Tailscale `/machine/set-dns`.
    for authz_url in &order.authorizations {
        let authz_resp = jws_post_as_get(authz_url, &acct_key, &kid, &mut nonce)?;
        let authz: AcmeAuthz = serde_json::from_slice(&authz_resp.body)
            .map_err(|e| format!("parse ACME authz: {e}"))?;
        if authz.status == "valid" {
            continue;
        }
        let chal = authz
            .challenges
            .into_iter()
            .find(|c| c.kind == "dns-01")
            .ok_or("ACME authorization missing dns-01 challenge")?;

        let key_auth = format!("{}.{}", chal.token, thumbprint);
        let txt_val = B64URL.encode(Sha256::digest(key_auth.as_bytes()));
        publish_txt(domain, &txt_val)?;

        if !is_local_mock {
            std::thread::sleep(Duration::from_secs(3));
        }

        let _ = jws_post(
            &chal.url,
            &acct_key,
            None,
            Some(&kid),
            &mut nonce,
            &serde_json::json!({}),
        )?;
    }

    // 7. Generate leaf certificate keypair + CSR using `rcgen` (explicit P-256).
    let leaf_kp = RcgenKeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("generate leaf keypair: {e}"))?;
    let mut params =
        CertificateParams::new(vec![domain.to_string()]).map_err(|e| format!("CSR params: {e}"))?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params
        .serialize_request(&leaf_kp)
        .map_err(|e| format!("serialize CSR: {e}"))?;
    let csr_b64 = B64URL.encode(csr.der());

    // 8. Poll order until `ready`, aborting early if `invalid` or cancelled.
    let poll_step = if is_local_mock {
        Duration::from_millis(100)
    } else {
        Duration::from_secs(2)
    };
    let poll_max = if is_local_mock { 30 } else { 45 };
    for _ in 0..poll_max {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("ACME certificate provisioning cancelled".into());
        }
        if order.status == "ready" || order.status == "valid" {
            break;
        }
        if order.status == "invalid" {
            return Err(format!("ACME DNS-01 order became invalid for {domain}"));
        }
        std::thread::sleep(poll_step);
        let poll = jws_post_as_get(&order_url, &acct_key, &kid, &mut nonce)?;
        order =
            serde_json::from_slice(&poll.body).map_err(|e| format!("parse polled order: {e}"))?;
    }
    if order.status != "ready" && order.status != "valid" {
        return Err(format!(
            "ACME DNS-01 order timed out in state '{}' for {domain}",
            order.status
        ));
    }

    if order.status != "valid" {
        let fin_resp = jws_post(
            &order.finalize,
            &acct_key,
            None,
            Some(&kid),
            &mut nonce,
            &serde_json::json!({ "csr": csr_b64 }),
        )?;
        order = serde_json::from_slice(&fin_resp.body)
            .map_err(|e| format!("parse finalize order: {e}"))?;
    }

    for _ in 0..poll_max {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("ACME certificate provisioning cancelled".into());
        }
        if order.certificate.is_some() && order.status == "valid" {
            break;
        }
        if order.status == "invalid" {
            return Err(format!("ACME finalize became invalid for {domain}"));
        }
        std::thread::sleep(poll_step);
        let poll = jws_post_as_get(&order_url, &acct_key, &kid, &mut nonce)?;
        order =
            serde_json::from_slice(&poll.body).map_err(|e| format!("parse final order: {e}"))?;
    }
    if order.status != "valid" {
        return Err(format!(
            "ACME certificate finalization timed out in state '{}' for {domain}",
            order.status
        ));
    }

    let cert_url = order
        .certificate
        .ok_or("ACME order valid but missing certificate download URL")?;
    let cert_resp = jws_post_as_get(&cert_url, &acct_key, &kid, &mut nonce)?;
    let cert_pem = String::from_utf8(cert_resp.body)
        .map_err(|e| format!("ACME certificate chain not UTF-8 PEM: {e}"))?;
    let key_pem = leaf_kp.serialize_pem();
    Ok((cert_pem, key_pem))
}

fn es256_jwk_and_thumbprint(kp: &EcdsaKeyPair) -> Result<(serde_json::Value, String), String> {
    let pub_bytes = kp.public_key().as_ref();
    // Uncompressed P-256 point: 0x04 || x (32 B) || y (32 B).
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return Err("unexpected P-256 public key encoding".into());
    }
    let x = B64URL.encode(&pub_bytes[1..33]);
    let y = B64URL.encode(&pub_bytes[33..65]);
    // RFC 7638 canonical lexicographic key order for thumbprint: crv, kty, x, y.
    let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    let thumb = B64URL.encode(Sha256::digest(canonical.as_bytes()));
    let jwk = serde_json::json!({
        "kty": "EC",
        "crv": "P-256",
        "x": x,
        "y": y,
    });
    Ok((jwk, thumb))
}

fn jws_post(
    url: &str,
    kp: &EcdsaKeyPair,
    jwk: Option<&serde_json::Value>,
    kid: Option<&str>,
    nonce: &mut String,
    payload: &serde_json::Value,
) -> Result<HttpResp, String> {
    let payload_b64 = B64URL.encode(serde_json::to_vec(payload).map_err(|e| e.to_string())?);
    jws_send_raw(url, kp, jwk, kid, nonce, &payload_b64)
}

fn jws_post_as_get(
    url: &str,
    kp: &EcdsaKeyPair,
    kid: &str,
    nonce: &mut String,
) -> Result<HttpResp, String> {
    jws_send_raw(url, kp, None, Some(kid), nonce, "")
}

fn jws_send_raw(
    url: &str,
    kp: &EcdsaKeyPair,
    jwk: Option<&serde_json::Value>,
    kid: Option<&str>,
    nonce: &mut String,
    payload_b64: &str,
) -> Result<HttpResp, String> {
    for attempt in 0..2 {
        let mut protected = serde_json::Map::new();
        protected.insert("alg".into(), serde_json::json!("ES256"));
        protected.insert("nonce".into(), serde_json::json!(nonce.as_str()));
        protected.insert("url".into(), serde_json::json!(url));
        if let Some(j) = jwk {
            protected.insert("jwk".into(), j.clone());
        }
        if let Some(k) = kid {
            protected.insert("kid".into(), serde_json::json!(k));
        }
        let protected_b64 = B64URL.encode(
            serde_json::to_vec(&serde_json::Value::Object(protected)).map_err(|e| e.to_string())?,
        );
        let signing_input = format!("{protected_b64}.{payload_b64}");
        let sig = kp
            .sign(&SystemRandom::new(), signing_input.as_bytes())
            .map_err(|_| "ES256 JWS sign failed".to_string())?;
        let sig_b64 = B64URL.encode(sig.as_ref());

        let body = serde_json::to_vec(&serde_json::json!({
            "protected": protected_b64,
            "payload": payload_b64,
            "signature": sig_b64,
        }))
        .map_err(|e| e.to_string())?;

        let resp = acme_http("POST", url, Some("application/jose+json"), &body)?;
        if let Some(next_nonce) = resp.header("replay-nonce") {
            *nonce = next_nonce.to_string();
        }
        if resp.status == 400
            && attempt == 0
            && String::from_utf8_lossy(&resp.body).contains("badNonce")
        {
            continue;
        }
        if resp.status == 429 {
            let retry = resp.header("retry-after").unwrap_or("3600");
            return Err(format!(
                "ACME rate limited (429 Too Many Requests; Retry-After: {retry}s)"
            ));
        }
        if !(200..300).contains(&resp.status) {
            return Err(format!(
                "ACME POST {url} failed (HTTP {}): {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ));
        }
        return Ok(resp);
    }
    Err(format!("ACME POST {url} failed after badNonce retry"))
}

fn acme_http(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<HttpResp, String> {
    let headers: Vec<(&str, &str)> = content_type
        .map(|ct| vec![("Content-Type", ct)])
        .unwrap_or_default();
    http1_request(
        url,
        method,
        None,
        &headers,
        body,
        None,
        Duration::from_secs(20),
        MAX_HTTP_BODY,
    )
}
