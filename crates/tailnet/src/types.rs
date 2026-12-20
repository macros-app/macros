//! Core transport types: [`PeerIdentity`], [`AuthMethod`], [`TransportStatus`],
//! [`TailnetStream`], and [`TailnetConn`].

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Combined `Read + Write + Send` TLS-terminated stream yielded by
/// [`crate::TailnetTransport::accept`].
pub trait TailnetStream: Read + Write + Send + 'static {
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()>;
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

/// Identity resolved for an accepted connection (e.g. via Tailscale `WhoIs`).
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

/// One TLS-terminated connection accepted by [`crate::TailnetTransport`].
pub struct TailnetConn {
    pub stream: Box<dyn TailnetStream>,
    pub peer: PeerIdentity,
}

/// Live lifecycle status of a Tailscale / HTTPS transport.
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
