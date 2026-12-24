//! `macros+pair://` pairing URI parser and formatter.
//!
//! Format: `macros+pair://<host[:port]>?code=<CODE>[&fp=<SHA256>]`

/// Parsed components of a `macros+pair://` pairing URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairUri {
    /// Target host + optional `:port` (e.g. `macros-mbp.ts.net` or `127.0.0.1:7820`).
    pub authority: String,
    /// Single-use pairing code (e.g. `K7M4-Q9PX`).
    pub code: String,
    /// Optional SHA-256 cert fingerprint for self-signed `LocalHttps`.
    pub fingerprint: Option<String>,
}

impl PairUri {
    /// Corresponding HTTPS base URL (`https://<authority>`).
    pub fn base_url(&self) -> String {
        format!("https://{}", self.authority)
    }

    /// Derive a clean default short alias (e.g. `macros-mbp.tailnet.ts.net` -> `macros-mbp`).
    pub fn default_alias(&self) -> String {
        default_alias_for_authority(&self.authority)
    }
}

/// Derive a short display alias from a host authority (`host`, `host:port`, or `[ipv6]:port`).
fn default_alias_for_authority(authority: &str) -> String {
    let trimmed = authority.trim().trim_end_matches('/');
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    if host.contains(':') || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return host.to_string();
    }
    let first = host.split('.').next().unwrap_or(host);
    if first.is_empty() {
        "remote".to_string()
    } else {
        first.to_string()
    }
}

/// Format a `macros+pair://` URI for copying or encoding into a QR PNG.
pub fn format_pair_uri(authority: &str, code: &str, fingerprint: Option<&str>) -> String {
    match fingerprint {
        Some(fp) if !fp.is_empty() => {
            format!("macros+pair://{authority}?fp={fp}&code={code}")
        }
        _ => format!("macros+pair://{authority}?code={code}"),
    }
}

/// Parse a `macros+pair://<host[:port]>?code=<CODE>[&fp=<SHA256>]` URI.
pub fn parse_pair_uri(input: &str) -> Result<PairUri, String> {
    let trimmed = input.trim();
    let rest = trimmed
        .strip_prefix("macros+pair://")
        .ok_or("pairing URI must start with macros+pair://")?;
    let (authority, query) = rest
        .split_once('?')
        .ok_or("pairing URI is missing query parameters (?code=...)")?;
    let authority = authority.trim_end_matches('/');
    if authority.is_empty() || authority.contains('/') || authority.contains(char::is_whitespace) {
        return Err("invalid host authority in pairing URI".to_string());
    }
    let mut code = None;
    let mut fingerprint = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "code" if !v.is_empty() => code = Some(v.to_string()),
                "fp" if !v.is_empty() => fingerprint = Some(v.to_ascii_lowercase()),
                _ => {}
            }
        }
    }
    let code = code.ok_or("pairing URI is missing `code` parameter")?;
    Ok(PairUri {
        authority: authority.to_string(),
        code,
        fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_uri_round_trips_tailnet_local_https_and_ipv6() {
        let u1 = format_pair_uri("macros-mbp.tailnet.ts.net", "K7M4-Q9PX", None);
        let p1 = parse_pair_uri(&u1).unwrap();
        assert_eq!(p1.authority, "macros-mbp.tailnet.ts.net");
        assert_eq!(p1.code, "K7M4-Q9PX");
        assert_eq!(p1.fingerprint, None);
        assert_eq!(p1.base_url(), "https://macros-mbp.tailnet.ts.net");
        assert_eq!(p1.default_alias(), "macros-mbp");

        let fp = "a".repeat(64);
        let u2 = format_pair_uri("127.0.0.1:7820", "ABCD-2345", Some(&fp));
        let p2 = parse_pair_uri(&u2).unwrap();
        assert_eq!(p2.base_url(), "https://127.0.0.1:7820");
        assert_eq!(p2.fingerprint.as_deref(), Some(fp.as_str()));
        assert_eq!(p2.default_alias(), "127.0.0.1");

        let u3 = format_pair_uri("[::1]:7820", "ABCD-2345", None);
        let p3 = parse_pair_uri(&u3).unwrap();
        assert_eq!(p3.default_alias(), "::1");

        assert!(parse_pair_uri("https://example.com").is_err());
        assert!(parse_pair_uri("macros+pair://host?fp=abc").is_err());
    }
}
