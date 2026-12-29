//! Session-persistence primitives for scheme/session.scm (savehist + desktop):
//! read the history rings / file buffers / window layout the editor publishes
//! on demand ([`SessionState`]), and queue the commands that restore them.

use std::sync::atomic::{AtomicBool, Ordering};

use macros_scheme::SchemeValue;

use super::*;

/// Set once some window in this process has claimed the desktop (see
/// `session-claim-primary!`): only the first window restores and autosaves the
/// desktop, so `cmd-n` doesn't reopen every file in the new window.
static PRIMARY_CLAIMED: AtomicBool = AtomicBool::new(false);

fn sym(s: &str) -> SchemeValue {
    SchemeValue::Symbol(s.to_string())
}

fn string(s: &str) -> SchemeValue {
    SchemeValue::String(s.to_string())
}

/// Render a [`LayoutSpec`] as the nested-list form Scheme sees:
/// `(leaf name path point selected?)` / `(split vertical? ratio a b)`.
fn layout_to_steel(spec: &LayoutSpec) -> SchemeValue {
    match spec {
        LayoutSpec::Leaf {
            buffer,
            path,
            point,
            selected,
        } => SchemeValue::List(vec![
            sym("leaf"),
            string(buffer),
            string(path),
            SchemeValue::Int(*point as i64),
            SchemeValue::Bool(*selected),
        ]),
        LayoutSpec::Split {
            vertical,
            ratio,
            a,
            b,
        } => SchemeValue::List(vec![
            sym("split"),
            SchemeValue::Bool(*vertical),
            // Round through the f32's shortest decimal so 0.3 reads back as
            // 0.3, not 0.30000001192092896.
            SchemeValue::Float(ratio.to_string().parse::<f64>().unwrap_or(0.5)),
            layout_to_steel(a),
            layout_to_steel(b),
        ]),
    }
}

/// A non-negative integer from a Scheme number (ints, or finite floats truncated).
fn steel_usize(v: &SchemeValue) -> Option<usize> {
    steel_index(v).or(match v {
        SchemeValue::Float(f) if f.is_finite() && *f >= 0.0 => Some(*f as usize),
        SchemeValue::Rational(r) => {
            let f = r.to_f64();
            (f.is_finite() && f >= 0.0).then_some(f as usize)
        }
        _ => None,
    })
}

/// Truthiness the Scheme way: only `#f` is false.
fn truthy(v: &SchemeValue) -> bool {
    !matches!(v, SchemeValue::Bool(false))
}

/// Parse the nested-list layout form back into a [`LayoutSpec`] (the inverse of
/// [`layout_to_steel`]). The head may be a symbol or a string. `None` on any
/// malformed node, so a corrupt desktop file restores nothing rather than half
/// a tree.
fn steel_to_layout(value: &SchemeValue) -> Option<LayoutSpec> {
    let items = steel_list(value)?;
    match steel_string(items.first()?)?.as_str() {
        "leaf" => Some(LayoutSpec::Leaf {
            buffer: steel_string(items.get(1)?)?,
            path: items.get(2).and_then(steel_string).unwrap_or_default(),
            point: items.get(3).and_then(steel_usize).unwrap_or(0),
            selected: items.get(4).is_some_and(truthy),
        }),
        "split" => {
            let raw_ratio = steel_f64(items.get(2)?)? as f32;
            if !raw_ratio.is_finite() {
                return None;
            }
            Some(LayoutSpec::Split {
                vertical: truthy(items.get(1)?),
                ratio: raw_ratio.clamp(0.1, 0.9),
                a: Box::new(steel_to_layout(items.get(3)?)?),
                b: Box::new(steel_to_layout(items.get(4)?)?),
            })
        }
        _ => None,
    }
}

/// `((path point) …)` (or dotted `(path . point)` pairs) → `(path, point)`s.
fn steel_path_points(value: &SchemeValue) -> Vec<(String, usize)> {
    steel_list(value)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| match entry {
            SchemeValue::DottedList(head, tail) if head.len() == 1 => Some((
                steel_string(&head[0])?,
                steel_usize(tail).unwrap_or(0),
            )),
            other => {
                let parts = steel_list(other)?;
                Some((
                    steel_string(parts.first()?)?,
                    parts.get(1).and_then(steel_usize).unwrap_or(0),
                ))
            }
        })
        .collect()
}

/// `((name cwd [auto-rename?]) …)` → [`SessionTerminal`]s.
fn steel_session_terminals(value: &SchemeValue) -> Vec<SessionTerminal> {
    steel_list(value)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            let parts = steel_list(entry)?;
            let name = steel_string(parts.first()?)?;
            if name.is_empty() {
                return None;
            }
            let cwd = parts.get(1).and_then(steel_string).unwrap_or_default();
            let auto_rename = parts.get(2).is_none_or(truthy);
            Some(SessionTerminal {
                name,
                cwd,
                auto_rename,
            })
        })
        .collect()
}

/// The files the editor was launched to open — command-line paths plus, on
/// macOS, Finder opens (see src/launch.rs). Empty once startup is done.
fn command_line_files() -> Vec<String> {
    crate::launch::startup_files()
}

/// Register the session primitives. Reads go through `session` (published by
/// the editor on `session-refresh` / before `kill-emacs-hook`); writes queue
/// [`EditorCommand`]s.
pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, session, .. } = ctx;
    reg.section(Section::Session);
    // (session-refresh 'callback): publish the rings/buffers/layout, then call
    // `callback` (no args) — the only way to read them fresh from a timer.
    register_unary(reg, queue, "session-refresh", |cb: Callback| {
        EditorCommand::SessionRefresh(cb.0)
    });
    {
        // (session-ring "kill") → the ring's entries, oldest first. Rings:
        // "minibuffer", "kill", "search", "command"; anything else is '().
        let shared = session.clone();
        reg.register_fn("session-ring", move |ring: SchemeValue| -> Vec<String> {
            let state = shared.lock().unwrap();
            match steel_string(&ring).unwrap_or_default().as_str() {
                "minibuffer" => state.minibuffer_history.clone(),
                "kill" => state.kill_ring.clone(),
                "search" => state.search_ring.clone(),
                "command" => state.command_history.clone(),
                _ => Vec::new(),
            }
        });
    }
    {
        // (set-session-ring! "kill" items): replace a ring wholesale.
        register_cmd!(
            reg,
            queue,
            "set-session-ring!",
            (ring: SchemeValue, StringList(items): StringList) => EditorCommand::SetSessionRing {
                ring: steel_string(&ring).unwrap_or_default(),
                items,
            }
        );
    }
    {
        // (session-file-buffers) → ((path point) …), buffer-ring order with the
        // active buffer last.
        let shared = session.clone();
        reg.register_fn("session-file-buffers", move || -> SchemeValue {
            let state = shared.lock().unwrap();
            SchemeValue::List(
                state
                    .file_buffers
                    .iter()
                    .map(|(path, point)| {
                        SchemeValue::List(vec![string(path), SchemeValue::Int(*point as i64)])
                    })
                    .collect(),
            )
        });
    }
    {
        // (session-terminal-buffers) → ((name cwd auto-rename?) …), buffer-ring
        // order with the active terminal last.
        let shared = session.clone();
        reg.register_fn("session-terminal-buffers", move || -> SchemeValue {
            let state = shared.lock().unwrap();
            SchemeValue::List(
                state
                    .terminal_buffers
                    .iter()
                    .map(|term| {
                        SchemeValue::List(vec![
                            string(&term.name),
                            string(&term.cwd),
                            SchemeValue::Bool(term.auto_rename),
                        ])
                    })
                    .collect(),
            )
        });
    }
    {
        // (window-layout) → the split tree, or #f if never published.
        let shared = session.clone();
        reg.register_fn("window-layout", move || -> SchemeValue {
            match &shared.lock().unwrap().layout {
                Some(spec) => layout_to_steel(spec),
                None => SchemeValue::Bool(false),
            }
        });
    }
    {
        // (set-window-layout tree) → #t if the tree parsed (and was queued).
        let q = queue.clone();
        reg.register_fn("set-window-layout", move |tree: SchemeValue| -> bool {
            match steel_to_layout(&tree) {
                Some(spec) => {
                    q.push(EditorCommand::SetWindowLayout(spec));
                    true
                }
                None => false,
            }
        });
    }
    {
        // (tab-group-layouts) → ((active? layout) …) for all workspace tab groups.
        let shared = session.clone();
        reg.register_fn("tab-group-layouts", move || -> SchemeValue {
            let state = shared.lock().unwrap();
            SchemeValue::List(
                state
                    .tab_group_layouts
                    .iter()
                    .map(|(active, spec)| {
                        SchemeValue::List(vec![SchemeValue::Bool(*active), layout_to_steel(spec)])
                    })
                    .collect(),
            )
        });
    }
    {
        // (set-tab-group-layouts '((active? layout) …)) → #t if parsed and queued.
        let q = queue.clone();
        reg.register_fn("set-tab-group-layouts", move |groups: SchemeValue| -> bool {
            let Some(items) = steel_list(&groups) else {
                return false;
            };
            let mut parsed = Vec::with_capacity(items.len());
            for item in &items {
                let Some(parts) = steel_list(item) else {
                    return false;
                };
                if parts.len() < 2 {
                    return false;
                }
                let active = truthy(&parts[0]);
                let Some(spec) = steel_to_layout(&parts[1]) else {
                    return false;
                };
                parsed.push((active, spec));
            }
            if parsed.is_empty() {
                return false;
            }
            q.push(EditorCommand::SetTabGroupLayouts(parsed));
            true
        });
    }
    {
        // (restore-file-buffers '((path point) …)): visit files in the
        // background without switching; missing files are skipped.
        register_cmd!(reg, queue, "restore-file-buffers", (entries: SchemeValue) => {
            EditorCommand::RestoreFileBuffers(steel_path_points(&entries))
        });
    }
    {
        // (restore-terminal-buffers '((name cwd auto-rename?) …)): reopen local
        // terminals in their saved working directories without switching.
        register_cmd!(reg, queue, "restore-terminal-buffers", (entries: SchemeValue) => {
            EditorCommand::RestoreTerminalBuffers(steel_session_terminals(&entries))
        });
    }
    // (command-line-files) → files passed on the command line (desktop restore
    // is skipped when the editor was launched on explicit files).
    reg.register_fn("command-line-files", command_line_files);
    // (session-claim-primary!) → #t for the first caller in this process only.
    reg.register_fn("session-claim-primary!", || -> bool {
        !PRIMARY_CLAIMED.swap(true, Ordering::SeqCst)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_round_trips_through_steel_values() {
        let spec = LayoutSpec::Split {
            vertical: false,
            ratio: 0.3,
            a: Box::new(LayoutSpec::Leaf {
                buffer: "main.rs".into(),
                path: "/p/src/main.rs".into(),
                point: 42,
                selected: true,
            }),
            b: Box::new(LayoutSpec::Split {
                vertical: true,
                ratio: 0.5,
                a: Box::new(LayoutSpec::Leaf {
                    buffer: "*scratch*".into(),
                    path: String::new(),
                    point: 0,
                    selected: false,
                }),
                b: Box::new(LayoutSpec::Leaf {
                    buffer: "lib.rs".into(),
                    path: "/p/src/lib.rs".into(),
                    point: 7,
                    selected: false,
                }),
            }),
        };
        let back = steel_to_layout(&layout_to_steel(&spec)).expect("parses");
        assert_eq!(back, spec);
    }

    #[test]
    fn malformed_layout_is_rejected_and_ratio_clamped() {
        // Unknown head.
        assert!(steel_to_layout(&SchemeValue::List(vec![sym("tree")])).is_none());
        // Split missing a child.
        let half = SchemeValue::List(vec![
            sym("split"),
            SchemeValue::Bool(true),
            SchemeValue::Float(0.5),
        ]);
        assert!(steel_to_layout(&half).is_none());
        // Out-of-range ratio clamps; a string head works too.
        let leaf = SchemeValue::List(vec![string("leaf"), string("a")]);
        let wide = SchemeValue::List(vec![
            sym("split"),
            SchemeValue::Bool(false),
            SchemeValue::Float(5.0),
            leaf.clone(),
            leaf,
        ]);
        match steel_to_layout(&wide) {
            Some(LayoutSpec::Split { ratio, .. }) => assert!((ratio - 0.9).abs() < 1e-6),
            other => panic!("expected split, got {other:?}"),
        }
    }

    #[test]
    fn session_terminals_parse_explicit_and_default_auto_rename() {
        let val = SchemeValue::List(vec![
            SchemeValue::List(vec![
                string("zsh"),
                string("/tmp/work"),
                SchemeValue::Bool(true),
            ]),
            SchemeValue::List(vec![
                string("api"),
                string("/tmp/api"),
                SchemeValue::Bool(false),
            ]),
            SchemeValue::List(vec![string("legacy"), string("/tmp/legacy")]),
            SchemeValue::List(vec![string(""), string("/tmp/ignored")]),
        ]);
        let parsed = steel_session_terminals(&val);
        assert_eq!(
            parsed,
            vec![
                SessionTerminal {
                    name: "zsh".into(),
                    cwd: "/tmp/work".into(),
                    auto_rename: true,
                },
                SessionTerminal {
                    name: "api".into(),
                    cwd: "/tmp/api".into(),
                    auto_rename: false,
                },
                SessionTerminal {
                    name: "legacy".into(),
                    cwd: "/tmp/legacy".into(),
                    auto_rename: true,
                },
            ]
        );
    }
}
