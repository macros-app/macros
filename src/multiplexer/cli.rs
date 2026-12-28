//! CLI helpers for the Macros Buffer Multiplexer:
//! - `macros --multiplexer-list <url-or-alias> [--token <tok>] [--fingerprint <sha256>]`
//! - `macros --attach <url-or-pair-uri>` (or `--multiplexer-attach`)
//! - `--multiplexer-name <hostname>` and `--multiplexer-ephemeral` overrides.

use super::client::{default_alias_for_url, fetch_buffer_list, normalize_base_url, pair_exchange};
use super::config::{load_hosts, parse_pair_uri};
use super::multiplexer_state_dir;

/// Parsed multiplexer-related CLI flags extracted from `argv` (excluding program name).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MultiplexerCliFlags {
    pub attach: Option<String>,
    pub multiplexer_name: Option<String>,
    pub ephemeral: bool,
    pub remaining_files: Vec<std::path::PathBuf>,
}

/// Extract multiplexer flags (`--attach`, `--multiplexer-attach`, `--multiplexer-name`, `--multiplexer-ephemeral`)
/// while preserving positional file arguments for normal GUI launch.
pub fn parse_gui_args(args: &[String]) -> MultiplexerCliFlags {
    let mut out = MultiplexerCliFlags::default();
    let mut i = 0;
    let mut after_double_dash = false;
    while i < args.len() {
        if after_double_dash {
            out.remaining_files.push(std::path::PathBuf::from(&args[i]));
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => {
                after_double_dash = true;
                i += 1;
                continue;
            }
            "--attach" | "--multiplexer-attach" => {
                if let Some(val) = args.get(i + 1).filter(|v| !v.starts_with('-')) {
                    out.attach = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--multiplexer-name" => {
                if let Some(val) = args.get(i + 1).filter(|v| !v.starts_with('-')) {
                    out.multiplexer_name = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--multiplexer-ephemeral" => {
                out.ephemeral = true;
                i += 1;
                continue;
            }
            a if a.starts_with('-') => {
                i += 1;
                continue;
            }
            a if a.starts_with('+')
                && a[1..].split_once(':').map_or_else(
                    || a[1..].parse::<usize>().is_ok(),
                    |(l, c)| l.parse::<usize>().is_ok() && c.parse::<usize>().is_ok(),
                ) =>
            {
                i += 1;
                continue;
            }
            path => {
                out.remaining_files.push(std::path::PathBuf::from(path));
            }
        }
        i += 1;
    }
    out
}

/// Execute `macros --multiplexer-list <url-or-alias> [--token <tok>] [--fingerprint <sha256>]`.
/// Prints remote buffers in `host:name` format and returns an OS exit code.
pub fn run_multiplexer_list(args: &[String]) -> i32 {
    let mut target: Option<String> = None;
    let mut token: Option<String> = None;
    let mut fingerprint: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                token = args.get(i + 1).cloned();
                i += 2;
                continue;
            }
            "--fingerprint" | "--fp" => {
                fingerprint = args.get(i + 1).cloned();
                i += 2;
                continue;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: macros --multiplexer-list <url-or-saved-alias> [--token <token>] [--fingerprint <sha256>]"
                );
                return 0;
            }
            a if !a.starts_with('-') && target.is_none() => {
                target = Some(a.to_string());
            }
            _ => {}
        }
        i += 1;
    }

    let Some(target) = target else {
        eprintln!(
            "Usage: macros --multiplexer-list <url-or-saved-alias> [--token <token>] [--fingerprint <sha256>]"
        );
        return 2;
    };

    // Resolve saved host alias if present in `<state_dir>/multiplexer/hosts.json`.
    let hosts = load_hosts(&multiplexer_state_dir());
    let (alias, url, tok, fp) = if let Some(saved) = hosts.into_iter().find(|h| h.alias == target) {
        (
            saved.alias,
            saved.url,
            token.or(saved.token),
            fingerprint.or(saved.cert_fingerprint),
        )
    } else if let Ok(pair) = parse_pair_uri(&target) {
        let client_name = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "macros-cli".into());
        match pair_exchange(&pair, &client_name) {
            Ok(resp) => (
                pair.default_alias(),
                pair.base_url(),
                token.or(resp.token),
                fingerprint.or(pair.fingerprint).or(resp.cert_fingerprint),
            ),
            Err(e) => {
                eprintln!("macros --multiplexer-list: pairing exchange failed: {e}");
                return 1;
            }
        }
    } else {
        let Ok(norm) = normalize_base_url(&target) else {
            eprintln!("macros --multiplexer-list: invalid host or unknown saved alias '{target}'");
            return 1;
        };
        let alias = default_alias_for_url(&norm);
        (alias, norm, token, fingerprint)
    };

    match fetch_buffer_list(&url, tok.as_deref(), fp.as_deref()) {
        Ok(buffers) => {
            for b in buffers {
                let kind = b.kind.as_str();
                let flags = format!(
                    "{}{}",
                    if b.modified { "*" } else { "-" },
                    if b.read_only { "%" } else { "-" }
                );
                println!(
                    "{alias}:{:<32}  {:<7}  {}  {:<18}  {} B",
                    b.name, kind, flags, b.major_mode, b.size_hint
                );
            }
            0
        }
        Err(e) => {
            eprintln!("macros --multiplexer-list: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_attach_name_ephemeral_and_positional_files() {
        let argv: Vec<String> = vec![
            "--multiplexer-name",
            "devbox",
            "--multiplexer-ephemeral",
            "--attach",
            "macros+pair://host.ts.net?code=ABCD-1234",
            "src/main.rs",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_gui_args(&argv);
        assert_eq!(parsed.multiplexer_name.as_deref(), Some("devbox"));
        assert!(parsed.ephemeral);
        assert_eq!(
            parsed.attach.as_deref(),
            Some("macros+pair://host.ts.net?code=ABCD-1234")
        );
        assert_eq!(
            parsed.remaining_files,
            vec![std::path::PathBuf::from("src/main.rs")]
        );
    }

    #[test]
    fn stress_large_text_deflate_ranged_hex_and_slow_consumer_backpressure() {
        use crate::multiplexer::ot::RevisionLog;
        use crate::multiplexer::protocol::{
            BIN_TAG_DEFLATE_JSON, ByteEdit, ClientMsg, CursorState, DecorationState,
            RemotePeerCursor, ServerMsg, TextMeta, decode_binary_frame, encode_server_ws_message,
            inflate_json_payload,
        };
        use crate::multiplexer::server::MultiplexerHub;
        use crate::multiplexer::{AccessLevel, PeerPermissions};

        // 1. 100k-line TextSnapshot (~2.5 MB) compresses dramatically with deflate and round-trips!
        let big_text: String = (0..100_000)
            .map(|i| format!("line {i:06}: fn sample_symbol_{i}() {{}}\n"))
            .collect();
        let snap = ServerMsg::TextSnapshot {
            buf_id: 1,
            rev: 1,
            text: big_text.clone(),
            meta: Box::new(TextMeta {
                name: "big.rs".into(),
                major_mode: "rust-mode".into(),
                ..Default::default()
            }),
            decorations: Box::new(DecorationState::default()),
        };
        let ws_msg = encode_server_ws_message(&snap, true).unwrap();
        let net::ws::Message::Binary(bin) = ws_msg else {
            panic!("100k-line snapshot should use deflate binary framing");
        };
        assert!(
            bin.len() < big_text.len() / 3,
            "expected >3x deflate compression ratio (raw={}, compressed={})",
            big_text.len(),
            bin.len()
        );
        let (tag, _, payload) = decode_binary_frame(&bin).unwrap();
        assert_eq!(tag, BIN_TAG_DEFLATE_JSON);
        let inflated = inflate_json_payload(payload, 16 * 1024 * 1024).unwrap();
        let decoded: ServerMsg = serde_json::from_str(&inflated).unwrap();
        assert!(matches!(decoded, ServerMsg::TextSnapshot { text, .. } if text == big_text));

        // 2. Concurrent OT convergence + revision ring overflow triggers ResyncRequired.
        let mut log = RevisionLog::new(0);
        for i in 0..300u64 {
            log.push(
                1 + (i % 2),
                vec![ByteEdit::new(0, 0, "x")],
                vec![ByteEdit::new(0, 1, "")],
            );
        }
        // Rev 0 was evicted from the 256-entry ring -> must signal ResyncRequired!
        assert!(
            log.rebase_edits(0, &[ByteEdit::new(0, 0, "y")], 1)
                .is_none()
        );
        // Recent rev 298 is still in ring -> rebases cleanly!
        let rebased = log
            .rebase_edits(298, &[ByteEdit::new(0, 0, "y")], 3)
            .unwrap();
        assert_eq!(rebased.len(), 1);

        // 3. Slow-consumer backpressure: coalesces PresenceUpdate bursts, then cleanly
        //    disconnects on persistent TextDelta queue overflow without blocking host!
        let hub = MultiplexerHub::new();
        let (cid, outbox) = hub
            .register_client(
                "slow".into(),
                "slow@peer".into(),
                PeerPermissions::for_level(AccessLevel::Owner),
                true,
            )
            .unwrap();
        hub.set_subscribed(cid, 1, true);
        // Flood 500 transient PresenceUpdates: must coalesce, NOT disconnect!
        for i in 0..500usize {
            hub.broadcast_to_subscribers(
                1,
                ServerMsg::PresenceUpdate {
                    buf_id: 1,
                    peers: vec![RemotePeerCursor {
                        client_id: 99,
                        label: "peer".into(),
                        color_slot: 0,
                        cursor: CursorState {
                            point: i,
                            mark: None,
                        },
                    }],
                },
            );
        }
        assert!(
            !outbox.is_closed(),
            "transient presence updates should coalesce without disconnecting"
        );
        // Flood 500 persistent TextDeltas without draining: must trip SlowConsumer!
        for rev in 1..=500u64 {
            hub.broadcast_to_subscribers(
                1,
                ServerMsg::TextDelta {
                    buf_id: 1,
                    rev,
                    origin_client: 99,
                    ack_client_op: None,
                    edits: vec![ByteEdit::new(0, 0, "a")],
                },
            );
        }
        assert!(
            outbox.is_closed(),
            "unbounded persistent deltas to slow consumer must close outbox cleanly"
        );
        let _ = ClientMsg::ListBuffers;
    }
}
