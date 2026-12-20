//! Pluggable HTTPS transport abstraction for the Macros Buffer Multiplexer.
//!
//! Both [`local_https::LocalHttpsTransport`] (Phase 1 — dev, LAN, CI) and the
//! pure-Rust Tailscale userspace node (Phase 4) implement [`MuxTransport`] so
//! `MuxServer` never cares whether a TLS connection arrived over local TCP or
//! over a WireGuard/DERP/smoltcp tailnet socket.

use std::io::{self, Read, Write};
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use super::{AccessLevel, PeerPermissions, constant_time_eq};

pub mod local_https;
pub mod tailnet;

/// Combined `Read + Write + Send` stream yielded by [`MuxTransport::accept`],
/// already TLS-terminated.
pub trait MuxStream: Read + Write + Send + 'static {
    fn set_read_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()>;
    /// Enable or disable non-blocking I/O on the underlying socket (used when
    /// multiplexing read/write polling on a WebSocket connection).
    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()>;
}

/// How a connecting peer was authenticated at the transport/HTTP layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    TailnetWhoIs,
    BearerToken,
    Unauthenticated,
}

/// Identity resolved for an accepted connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub remote_addr: SocketAddr,
    /// Tailscale login email (e.g. `kyle@example.com`), when resolved via `WhoIs`.
    pub tailnet_user: Option<String>,
    /// Numeric Tailscale UserID from `MapResponse` (`Node.User`), when available.
    pub tailnet_user_id: Option<u64>,
    /// True if Tailscale assigned the shared `tagged-devices` pseudo-user.
    pub is_tagged_device: bool,
    /// Tailscale MagicDNS node name (e.g. `macbook-air.tailnet.ts.net`).
    pub tailnet_node: Option<String>,
    pub tailnet_tags: Vec<String>,
    pub auth_method: AuthMethod,
}

impl PeerIdentity {
    pub fn local(remote_addr: SocketAddr) -> Self {
        Self {
            remote_addr,
            tailnet_user: None,
            tailnet_user_id: None,
            is_tagged_device: false,
            tailnet_node: None,
            tailnet_tags: Vec::new(),
            auth_method: AuthMethod::Unauthenticated,
        }
    }

    pub fn display_label(&self) -> String {
        if let Some(node) = &self.tailnet_node {
            let short = node.split('.').next().unwrap_or(node);
            if let Some(user) = &self.tailnet_user {
                let u = user.split('@').next().unwrap_or(user);
                return format!("{u}@{short}");
            }
            return short.to_string();
        }
        self.remote_addr.ip().to_string()
    }
}

/// One TLS-terminated connection accepted by a [`MuxTransport`].
pub struct MuxConn {
    pub stream: Box<dyn MuxStream>,
    pub peer: PeerIdentity,
}

/// Live lifecycle status of a [`MuxTransport`], rendered in `*mux*` and modeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TransportStatus {
    Disconnected,
    NeedsAuth {
        auth_url: String,
    },
    NeedsHttpsEnabled {
        admin_dns_url: String,
        message: String,
    },
    ProvisioningCert {
        fqdn: String,
    },
    Online {
        fqdn: String,
        base_url: String,
        bind_addr: String,
        cert_fingerprint: Option<String>,
        cert_valid_days: Option<u32>,
        derp_region: Option<String>,
    },
    Error {
        message: String,
    },
}

/// Authorization policy evaluated on every incoming HTTP/WebSocket request.
#[derive(Debug, Clone)]
pub enum AuthPolicy {
    /// Tailnet default: only devices belonging to the exact same human
    /// Tailscale user (`owner_user_id`) who registered this device may connect.
    ///
    /// **Fail-closed for tagged devices:** if `host_is_tagged` is `true`
    /// (registered with a `tag:...` auth key where Tailscale assigns the
    /// shared `tagged-devices` pseudo-user), every Tailnet connection is
    /// refused until an explicit allowlist or token policy is configured.
    OwnerOnly {
        owner_user_id: Option<u64>,
        owner_login: Option<String>,
        host_is_tagged: bool,
        /// Optional fallback bearer token (e.g. granted via pairing exchange).
        bearer_token: Option<String>,
    },
    /// Explicit Tailnet allowlist mapping email or `tag:...` -> access level.
    TailnetAllowlist {
        owner_user_id: Option<u64>,
        host_is_tagged: bool,
        entries: Vec<(String, AccessLevel)>,
        bearer_token: Option<String>,
    },
    /// Bearer token auth (mandatory on `LocalHttpsTransport`).
    Token { token: String, level: AccessLevel },
}

impl AuthPolicy {
    /// Authorize a request given the transport's [`PeerIdentity`] and optional
    /// HTTP `Authorization: Bearer <token>` header value.
    pub fn authorize(
        &self,
        peer: &PeerIdentity,
        bearer: Option<&str>,
    ) -> Result<PeerPermissions, &'static str> {
        let token_matches = |expected: &Option<String>| -> bool {
            match (expected.as_deref(), bearer) {
                (Some(exp), Some(got)) if !exp.is_empty() => {
                    constant_time_eq(exp.as_bytes(), got.as_bytes())
                }
                _ => false,
            }
        };

        match self {
            AuthPolicy::OwnerOnly {
                owner_user_id,
                owner_login,
                host_is_tagged,
                bearer_token,
            } => {
                if token_matches(bearer_token) {
                    return Ok(PeerPermissions::for_level(AccessLevel::Owner));
                }
                // Fail-closed: tagged devices share Tailscale's `tagged-devices`
                // pseudo-user, which is NOT a single human owner.
                if *host_is_tagged || peer.is_tagged_device {
                    return Err(
                        "owner-only policy refuses tagged devices; configure an allowlist or token",
                    );
                }
                if peer.auth_method != AuthMethod::TailnetWhoIs {
                    return Err("tailnet identity or bearer token required");
                }
                let id_match = owner_user_id.is_some() && peer.tailnet_user_id == *owner_user_id;
                let login_match = owner_login.is_some()
                    && peer
                        .tailnet_user
                        .as_deref()
                        .zip(owner_login.as_deref())
                        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
                if id_match || login_match {
                    Ok(PeerPermissions::for_level(AccessLevel::Owner))
                } else {
                    Err("forbidden: peer does not belong to the device owner")
                }
            }
            AuthPolicy::TailnetAllowlist {
                owner_user_id,
                host_is_tagged,
                entries,
                bearer_token,
            } => {
                if token_matches(bearer_token) {
                    return Ok(PeerPermissions::for_level(AccessLevel::Owner));
                }
                if peer.auth_method != AuthMethod::TailnetWhoIs {
                    return Err("tailnet identity or bearer token required");
                }
                if !*host_is_tagged
                    && !peer.is_tagged_device
                    && owner_user_id.is_some()
                    && peer.tailnet_user_id == *owner_user_id
                {
                    return Ok(PeerPermissions::for_level(AccessLevel::Owner));
                }
                let mut best: Option<AccessLevel> = None;
                for (pat, lvl) in entries {
                    let matched = if pat.starts_with("tag:") {
                        peer.tailnet_tags.iter().any(|t| t == pat)
                    } else {
                        peer.tailnet_user
                            .as_deref()
                            .is_some_and(|u| u.eq_ignore_ascii_case(pat))
                    };
                    if matched {
                        best = Some(best.map_or(*lvl, |b| b.max(*lvl)));
                    }
                }
                best.map(PeerPermissions::for_level)
                    .ok_or("forbidden: peer is not in tailnet allowlist")
            }
            AuthPolicy::Token { token, level } => match bearer {
                Some(got)
                    if !token.is_empty() && constant_time_eq(token.as_bytes(), got.as_bytes()) =>
                {
                    Ok(PeerPermissions::for_level(*level))
                }
                _ => Err("unauthorized: missing or invalid bearer token"),
            },
        }
    }
}

/// Abstract TLS-terminated listener backing [`crate::mux::server::MuxServer`].
pub trait MuxTransport: Send + Sync + 'static {
    fn status(&self) -> TransportStatus;
    /// Block waiting for the next TLS-terminated client connection (or return
    /// `WouldBlock` periodically so the accept loop can notice shutdown).
    fn accept(&self) -> io::Result<MuxConn>;
    /// Public host authority (`host` or `host:port`) used in `macros+pair://` URIs.
    fn authority(&self) -> String;
    /// Optional SHA-256 cert fingerprint (set for self-signed `LocalHttps`, `None` for Let's Encrypt).
    fn cert_fingerprint(&self) -> Option<String>;
    fn shutdown(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tailnet_peer(user_id: u64, email: &str, tagged: bool) -> PeerIdentity {
        PeerIdentity {
            remote_addr: "100.64.0.2:54321".parse().unwrap(),
            tailnet_user: Some(email.to_string()),
            tailnet_user_id: Some(user_id),
            is_tagged_device: tagged,
            tailnet_node: Some("laptop.tailnet.ts.net".to_string()),
            tailnet_tags: if tagged {
                vec!["tag:dev".to_string()]
            } else {
                Vec::new()
            },
            auth_method: AuthMethod::TailnetWhoIs,
        }
    }

    #[test]
    fn owner_only_allows_owner_and_rejects_other_users_and_tagged_devices() {
        let policy = AuthPolicy::OwnerOnly {
            owner_user_id: Some(42),
            owner_login: Some("kyle@example.com".into()),
            host_is_tagged: false,
            bearer_token: None,
        };
        let owner = tailnet_peer(42, "kyle@example.com", false);
        assert_eq!(
            policy.authorize(&owner, None).unwrap().level,
            AccessLevel::Owner
        );

        let coworker = tailnet_peer(99, "alex@example.com", false);
        assert!(policy.authorize(&coworker, None).is_err());

        // Tagged peer fails closed even if numeric ID somehow matched.
        let tagged_peer = tailnet_peer(42, "tagged-devices", true);
        assert!(policy.authorize(&tagged_peer, None).is_err());

        // Tagged host fails closed under OwnerOnly!
        let tagged_host = AuthPolicy::OwnerOnly {
            owner_user_id: Some(42),
            owner_login: Some("tagged-devices".into()),
            host_is_tagged: true,
            bearer_token: None,
        };
        assert!(tagged_host.authorize(&owner, None).is_err());
    }

    #[test]
    fn allowlist_and_token_policies_enforce_levels() {
        let allow = AuthPolicy::TailnetAllowlist {
            owner_user_id: Some(1),
            host_is_tagged: false,
            entries: vec![
                ("guest@example.com".into(), AccessLevel::ReadOnly),
                ("tag:dev".into(), AccessLevel::ReadWrite),
            ],
            bearer_token: None,
        };
        let guest = tailnet_peer(2, "guest@example.com", false);
        let perms = allow.authorize(&guest, None).unwrap();
        assert_eq!(perms.level, AccessLevel::ReadOnly);
        assert!(!perms.can_edit);

        let dev_box = tailnet_peer(3, "tagged-devices", true);
        let perms2 = allow.authorize(&dev_box, None).unwrap();
        assert_eq!(perms2.level, AccessLevel::ReadWrite);
        assert!(perms2.can_edit);
        assert!(!perms2.can_eval_commands);

        let tok = AuthPolicy::Token {
            token: "abc123".into(),
            level: AccessLevel::Owner,
        };
        let local = PeerIdentity::local("127.0.0.1:9999".parse().unwrap());
        assert!(tok.authorize(&local, None).is_err());
        assert!(tok.authorize(&local, Some("wrong")).is_err());
        assert_eq!(
            tok.authorize(&local, Some("abc123")).unwrap().level,
            AccessLevel::Owner
        );
    }
}
