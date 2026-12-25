//! Persistent per-device paired bearer tokens (`<state_dir>/multiplexer/tokens.json`).
//!
//! When a remote device (iOS app, laptop, etc.) redeems a single-use pairing
//! code at `POST /v1/pair/exchange`, the host mints a unique per-device bearer
//! token, stores only its SHA-256 digest + metadata (`device_name`, `level`,
//! `created_at`, `last_seen`), and persists the list atomically (`0600`).
//! Paired devices survive host restarts and can be revoked individually without
//! disrupting other devices.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{AccessLevel, PeerPermissions, constant_time_eq, random_hex, write_json_atomic};

/// Minimum interval (seconds) between disk flushes of `last_seen` updates.
const LAST_SEEN_FLUSH_INTERVAL_SECS: u64 = 60;

/// Metadata for one paired device token stored in `tokens.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedTokenRecord {
    pub id: String,
    pub device_name: String,
    /// Lowercase hex SHA-256 digest of the raw bearer token (never persist plaintext).
    pub token_hash: String,
    pub level: AccessLevel,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PairedTokensFile {
    #[serde(default)]
    pub tokens: Vec<PairedTokenRecord>,
}

pub fn tokens_path(base_dir: &Path) -> PathBuf {
    base_dir.join("tokens.json")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hash_token(raw: &str) -> String {
    crate::util::hex_encode(Sha256::digest(raw.as_bytes()))
}

/// Read persisted paired device records from `<base_dir>/tokens.json`.
pub fn load_paired_tokens(base_dir: &Path) -> Vec<PairedTokenRecord> {
    let path = tokens_path(base_dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    serde_json::from_slice::<PairedTokensFile>(&bytes)
        .map(|f| f.tokens)
        .unwrap_or_default()
}

/// Persist paired device records atomically (`0600`) to `<base_dir>/tokens.json`.
pub fn save_paired_tokens(base_dir: &Path, tokens: &[PairedTokenRecord]) -> Result<(), String> {
    write_json_atomic(
        &tokens_path(base_dir),
        &PairedTokensFile {
            tokens: tokens.to_vec(),
        },
    )
}

/// Revoke a paired device token by `id` directly on disk (used when host is stopped).
pub fn revoke_paired_token(base_dir: &Path, id: &str) -> Result<bool, String> {
    let mut tokens = load_paired_tokens(base_dir);
    let before = tokens.len();
    tokens.retain(|t| t.id != id);
    if tokens.len() == before {
        return Ok(false);
    }
    save_paired_tokens(base_dir, &tokens)?;
    Ok(true)
}

/// Thread-safe runtime store for per-device paired bearer tokens.
pub struct PairedTokenStore {
    state_dir: Option<PathBuf>,
    records: Mutex<Vec<PairedTokenRecord>>,
}

impl PairedTokenStore {
    /// Load persisted tokens from `state_dir` (or start empty in-memory when `None`).
    pub fn load(state_dir: Option<PathBuf>) -> Self {
        let records = state_dir
            .as_deref()
            .map(load_paired_tokens)
            .unwrap_or_default();
        Self {
            state_dir,
            records: Mutex::new(records),
        }
    }

    /// Issue a fresh per-device bearer token, persist its hash + metadata, and
    /// return `(record, raw_bearer_token)`.
    pub fn issue(
        &self,
        device_name: &str,
        level: AccessLevel,
    ) -> Result<(PairedTokenRecord, String), String> {
        let id = random_hex(8)?;
        let raw_token = random_hex(24)?;
        let clean_name = device_name.trim();
        let device_name = if clean_name.is_empty() {
            "unknown".to_string()
        } else {
            clean_name.chars().take(64).collect()
        };
        let now = unix_now();
        let record = PairedTokenRecord {
            id,
            device_name,
            token_hash: hash_token(&raw_token),
            level,
            created_at: now,
            last_seen: Some(now),
        };
        let mut guard = self.records.lock().unwrap();
        guard.push(record.clone());
        if let Some(dir) = &self.state_dir {
            let _ = save_paired_tokens(dir, &guard);
        }
        Ok((record, raw_token))
    }

    /// Verify a bearer token against all issued device tokens using constant-time
    /// hash comparison. Updates `last_seen` (throttled on disk) on match.
    pub fn verify_and_touch(&self, bearer: &str) -> Option<(String, PeerPermissions)> {
        if bearer.is_empty() {
            return None;
        }
        let candidate_hash = hash_token(bearer);
        let candidate_bytes = candidate_hash.as_bytes();
        let mut guard = self.records.lock().unwrap();
        let mut matched_idx = None;
        // Scan all entries without early exit to avoid leaking index timing.
        for (idx, rec) in guard.iter().enumerate() {
            if constant_time_eq(rec.token_hash.as_bytes(), candidate_bytes) {
                matched_idx = Some(idx);
            }
        }
        let idx = matched_idx?;
        let now = unix_now();
        let should_flush = guard[idx]
            .last_seen
            .is_none_or(|prev| now.saturating_sub(prev) >= LAST_SEEN_FLUSH_INTERVAL_SECS);
        guard[idx].last_seen = Some(now);
        let id = guard[idx].id.clone();
        let perms = PeerPermissions::for_level(guard[idx].level);
        if should_flush && let Some(dir) = &self.state_dir {
            let _ = save_paired_tokens(dir, &guard);
        }
        Some((id, perms))
    }

    pub fn list(&self) -> Vec<PairedTokenRecord> {
        self.records.lock().unwrap().clone()
    }

    pub fn revoke(&self, id: &str) -> bool {
        let mut guard = self.records.lock().unwrap();
        let before = guard.len();
        guard.retain(|r| r.id != id);
        let removed = guard.len() != before;
        if removed && let Some(dir) = &self.state_dir {
            let _ = save_paired_tokens(dir, &guard);
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_verify_persist_and_revoke_tokens() {
        let dir = std::env::temp_dir().join(format!("macros-tokens-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let store = PairedTokenStore::load(Some(dir.clone()));
        let (rec1, tok1) = store.issue("iPhone 16", AccessLevel::Owner).unwrap();
        let (rec2, tok2) = store.issue("iPad", AccessLevel::ReadOnly).unwrap();
        assert_ne!(tok1, tok2);
        assert_ne!(rec1.token_hash, tok1);

        // Persisted file does not store plaintext tokens.
        let disk_raw = std::fs::read_to_string(tokens_path(&dir)).unwrap();
        assert!(!disk_raw.contains(&tok1));
        assert!(!disk_raw.contains(&tok2));

        // Reload in a fresh store (simulating server restart).
        let reloaded = PairedTokenStore::load(Some(dir.clone()));
        let (id1, perms1) = reloaded.verify_and_touch(&tok1).expect("tok1 valid");
        assert_eq!(id1, rec1.id);
        assert!(perms1.can_edit && perms1.can_eval_commands);

        let (id2, perms2) = reloaded.verify_and_touch(&tok2).expect("tok2 valid");
        assert_eq!(id2, rec2.id);
        assert!(!perms2.can_edit);

        assert!(reloaded.verify_and_touch("wrong-token").is_none());

        // Revoke device 1; device 2 still works.
        assert!(reloaded.revoke(&rec1.id));
        assert!(reloaded.verify_and_touch(&tok1).is_none());
        assert!(reloaded.verify_and_touch(&tok2).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
