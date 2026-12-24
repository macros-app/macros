//! Macros adapter over the standalone [`::tailnet`] pure-Rust Tailscale device
//! transport crate.
//!
//! Wires Macros' persistence directory (`crate::multiplexer::multiplexer_state_dir`),
//! browser-login launcher (`crate::update::open_url`), and [`MultiplexerTransport`]
//! trait onto [`::tailnet::TailnetTransport`].

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use super::{MultiplexerConn, MultiplexerTransport, TransportStatus};

pub use ::tailnet::{OwnerCallback, StatusCallback, acme, control};

#[cfg(test)]
mod tests;

/// Macros-flavored configuration for launching a [`TailnetTransport`].
#[derive(Clone)]
pub struct TailnetConfig {
    pub hostname: String,
    pub control_url: String,
    pub auth_key: Option<String>,
    pub ephemeral: bool,
    pub state_dir: PathBuf,
    pub acme_directory: Option<String>,
    pub derp_url_override: Option<String>,
    pub pinned_control_fingerprint: Option<String>,
    pub open_browser_on_auth: bool,
    pub on_status: Option<StatusCallback>,
    pub on_owner: Option<OwnerCallback>,
}

impl Default for TailnetConfig {
    fn default() -> Self {
        Self {
            hostname: "macros".into(),
            control_url: "https://controlplane.tailscale.com".into(),
            auth_key: None,
            ephemeral: false,
            state_dir: crate::multiplexer::multiplexer_state_dir(),
            acme_directory: None,
            derp_url_override: None,
            pinned_control_fingerprint: None,
            open_browser_on_auth: true,
            on_status: None,
            on_owner: None,
        }
    }
}

/// Pure-Rust Tailscale device transport implementing [`MultiplexerTransport`].
pub struct TailnetTransport(::tailnet::TailnetTransport);

impl TailnetTransport {
    /// Start the pure-Rust Tailscale device lifecycle in a background thread.
    pub fn start(cfg: TailnetConfig) -> Self {
        let on_auth_url: Option<::tailnet::AuthUrlCallback> = cfg.open_browser_on_auth.then(|| {
            Arc::new(|url: &str| {
                let _ = crate::update::open_url(url);
            }) as ::tailnet::AuthUrlCallback
        });

        let inner_cfg = ::tailnet::TailnetConfig {
            hostname: cfg.hostname,
            control_url: cfg.control_url,
            auth_key: cfg.auth_key,
            ephemeral: cfg.ephemeral,
            state_dir: cfg.state_dir,
            acme_directory: cfg.acme_directory,
            derp_url_override: cfg.derp_url_override,
            pinned_control_fingerprint: cfg.pinned_control_fingerprint,
            on_auth_url,
            on_status: cfg.on_status,
            on_owner: cfg.on_owner,
        };
        Self(::tailnet::TailnetTransport::start(inner_cfg))
    }

    pub fn netmap(&self) -> Arc<RwLock<control::NetmapState>> {
        self.0.netmap()
    }

    pub fn cert_resolver(&self) -> Arc<acme::HotCertResolver> {
        self.0.cert_resolver()
    }
}

impl MultiplexerTransport for TailnetTransport {
    fn status(&self) -> TransportStatus {
        self.0.status()
    }

    fn accept(&self) -> io::Result<MultiplexerConn> {
        let conn = self.0.accept()?;
        Ok(MultiplexerConn {
            stream: conn.stream,
            peer: conn.peer,
        })
    }

    fn authority(&self) -> String {
        self.0.authority()
    }

    fn cert_fingerprint(&self) -> Option<String> {
        None
    }

    fn shutdown(&self) {
        self.0.shutdown();
    }
}
