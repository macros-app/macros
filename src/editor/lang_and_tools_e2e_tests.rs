//! End-to-end language indentation, completion, terminal, Anvil REPL,
//! structural editing, process callback, and Helm mark tests.

use gpui::{Entity, TestAppContext};

use super::test_harness::{
    KeyStyle, TempDir, headless_editor, headless_keys as keys, headless_settle,
    headless_text as text, parse_keystroke as keystroke,
};
use super::*;

fn setup(cx: &mut TestAppContext, text: &str) -> Entity<Editor> {
    headless_editor(cx, KeyStyle::Evil, text)
}

fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 12);
}

/// A JSON buffer (Emacs bindings, no evil) with the bundled Scheme loaded, so
/// `tab-width:json` is the shipped 2.
fn setup_json(cx: &mut TestAppContext, name: &str, text: &str) -> Entity<Editor> {
    test_context(cx);
    let editor = cx.new(Editor::new);
    editor.update(cx, |e, cx| {
        for src in crate::runtime::startup_scripts() {
            e.run_script_blocking(src, cx);
        }
        e.mark_config_loaded(cx);
        let current = e.snapshot_active();
        e.inactive.push(current);
        let path = std::path::PathBuf::from(format!("/nonexistent/{name}"));
        e.install_active(make_document(name.into(), Some(path), text));
        // Opening a file parses it up front; install_active alone doesn't.
        e.parse_full();
        let end = e.active.buffer.len();
        e.collapse_to(end);
    });
    settle(&editor, cx);
    editor
}

/// Type `seq` the way a user does: `\n` is RET, every other char self-inserts.
fn type_json(editor: &Entity<Editor>, cx: &mut TestAppContext, seq: &str) {
    for ch in seq.chars() {
        editor.update(cx, |e, cx| {
            if ch == '\n' {
                e.apply_command(EditorCommand::Newline, cx);
            } else {
                e.type_text(None, &ch.to_string(), cx);
            }
        });
    }
    settle(editor, cx);
}

/// Typing a document from scratch (electric-pair off, so every bracket is
/// unclosed while its body is typed) indents each body one step past its
/// opener, and a typed `]` / `}` snaps back to its opener's column.
#[gpui::test]
fn json_typed_from_scratch_indents(cx: &mut TestAppContext) {
    let editor = setup_json(cx, "t.json", "");
    type_json(&editor, cx, "{\n\"a\": [\n1,\n2\n]\n}");
    assert_eq!(text(&editor, cx), "{\n  \"a\": [\n    1,\n    2\n  ]\n}");
    // Nested objects behave the same.
    let editor = setup_json(cx, "u.json", "");
    type_json(&editor, cx, "{\n\"o\": {\n\"k\": true\n}\n}");
    assert_eq!(text(&editor, cx), "{\n  \"o\": {\n    \"k\": true\n  }\n}");
}

/// A closer typed mid-line (after content) is left where it is.
#[gpui::test]
fn json_closer_after_content_is_not_reindented(cx: &mut TestAppContext) {
    let editor = setup_json(cx, "t.json", "{\n  \"a\": [1");
    type_json(&editor, cx, "]");
    assert_eq!(text(&editor, cx), "{\n  \"a\": [1]");
}

/// `json-pretty-print-buffer` (as Scheme / format-on-save calls it) lays out
/// minified JSON, keeping key order and number spelling.
#[gpui::test]
fn json_pretty_print_buffer_formats(cx: &mut TestAppContext) {
    let editor = setup_json(cx, "t.json", r#"{"b":1.0,"a":[1e3,{}],"c":{"d":null}}"#);
    editor.update(cx, |e, cx| {
        e.run_script_blocking("(json-pretty-print-buffer)", cx)
    });
    settle(&editor, cx);
    assert_eq!(
        text(&editor, cx),
        "{\n  \"b\": 1.0,\n  \"a\": [\n    1e3,\n    {}\n  ],\n  \"c\": {\n    \"d\": null\n  }\n}\n"
    );
}

/// A JSON buffer that doesn't parse is never touched.
#[gpui::test]
fn json_pretty_print_refuses_syntax_errors(cx: &mut TestAppContext) {
    let src = r#"{"a": 1 "b": 2}"#;
    let editor = setup_json(cx, "t.json", src);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::JsonPrettyPrintBuffer, cx)
    });
    settle(&editor, cx);
    assert_eq!(text(&editor, cx), src);
    editor.read_with(cx, |e, _| {
        assert!(e.status.contains("syntax errors"), "{}", e.status)
    });
}

/// `json-pretty-print` over a region formats just that value, nested at the
/// region's line indentation.
#[gpui::test]
fn json_pretty_print_region_keeps_base_indent(cx: &mut TestAppContext) {
    let editor = setup_json(cx, "t.json", "{\n  \"x\": {\"y\":[1,2]}\n}\n");
    editor.update(cx, |e, cx| {
        let t = e.active.buffer.full_text();
        let start = t.find("{\"y\"").unwrap();
        let end = t.find("]}").unwrap() + 2;
        e.active.selected_range = start..end;
        e.active.mark_active = true;
        e.apply_command(EditorCommand::JsonPrettyPrintRegion, cx);
    });
    settle(&editor, cx);
    assert_eq!(
        text(&editor, cx),
        "{\n  \"x\": {\n    \"y\": [\n      1,\n      2\n    ]\n  }\n}\n"
    );
}

/// `reindent-region` with no region reindents the whole buffer structurally;
/// in a buffer with no indent rules it refuses rather than flattening.
#[gpui::test]
fn reindent_region_fixes_whole_buffer(cx: &mut TestAppContext) {
    let editor = setup_json(
        cx,
        "t.json",
        "{\n\"a\": [\n        1\n],\n      \"b\": 2\n    }\n",
    );
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::ReindentRegion, cx)
    });
    settle(&editor, cx);
    assert_eq!(
        text(&editor, cx),
        "{\n  \"a\": [\n    1\n  ],\n  \"b\": 2\n}\n"
    );

    let plain = "one\n    two\n";
    let editor = setup_json(cx, "notes.txt", plain);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::ReindentRegion, cx)
    });
    settle(&editor, cx);
    assert_eq!(text(&editor, cx), plain);
}

/// A new object opened after a member's `},` (the parse is an error until it
/// gets a key): RET after `{` indents the body, and the `}` typed on that
/// empty line lines up with the `{`. Same under evil Insert state.
#[gpui::test]
fn json_new_object_after_member_aligns(cx: &mut TestAppContext) {
    let before = "{\n  \"attribution\": {\n    \"commit\": \"\",\n    \"pr\": \"\"\n  },\n}\n";
    let after =
        "{\n  \"attribution\": {\n    \"commit\": \"\",\n    \"pr\": \"\"\n  },\n  {\n  }\n}\n";
    for evil in [false, true] {
        let editor = setup_json(cx, "settings.json", before);
        editor.update(cx, |e, cx| {
            if evil {
                e.run_script_blocking("(evil-mode)", cx);
                e.evil = EvilState::Insert;
            }
            let at = e.active.buffer.full_text().find("},").unwrap() + 2;
            e.collapse_to(at);
        });
        type_json(&editor, cx, "\n{\n");
        let body = editor.read_with(cx, |e, _| e.active.buffer.full_text());
        assert!(
            body.contains("  {\n    \n}"),
            "evil={evil}: body line {body:?}"
        );
        type_json(&editor, cx, "}");
        assert_eq!(text(&editor, cx), after, "evil={evil}");
    }
}

/// The text fallback isn't fooled by brackets in strings, or by a Rust
/// lifetime's lone `'`.
#[gpui::test]
fn electric_closer_text_match_skips_strings_and_lifetimes(cx: &mut TestAppContext) {
    // Unclosed outer object (parse error), with a `{` inside a string.
    let editor = setup_json(cx, "t.json", "{\n  \"a\": {\n    \"s\": \"{\"\n    ");
    type_json(&editor, cx, "}");
    assert_eq!(text(&editor, cx), "{\n  \"a\": {\n    \"s\": \"{\"\n  }");

    let editor = setup_json(
        cx,
        "t.rs",
        "fn f<'a>(x: &'a str) {\n    let y = (\n        ",
    );
    type_json(&editor, cx, ")");
    assert_eq!(
        text(&editor, cx),
        "fn f<'a>(x: &'a str) {\n    let y = (\n    )"
    );
}

/// A completion popup left up after Esc caught the Enter of `:w<RET>` (the
/// popup is checked before the minibuffer), so the first `:w` did nothing.
#[gpui::test]
fn escape_and_ex_prompt_close_completion_popup(cx: &mut TestAppContext) {
    let popup = || {
        let items = crate::lsp::parse_completion(&serde_json::json!([{"label": "foobar"}]));
        Some(CompletionPopup {
            items,
            anchor: 0,
            selected: 0,
        })
    };
    let ed = setup(cx, "\n");
    keys(&ed, cx, "i f o");
    ed.update(cx, |e, _| e.completion_popup = popup());
    keys(&ed, cx, "escape");
    ed.read_with(cx, |e, _| assert!(e.completion_popup.is_none()));
    // However a popup got there, the `:` prompt closes it.
    ed.update(cx, |e, _| e.completion_popup = popup());
    keys(&ed, cx, ": w");
    ed.read_with(cx, |e, _| {
        assert!(e.minibuffer.is_some());
        assert!(e.completion_popup.is_none());
    });
}

/// An async completion reply arriving after Esc (or after `:` opened) must
/// not open the popup: it would catch the prompt's RET.
#[gpui::test]
fn late_completion_reply_is_dropped_outside_insert(cx: &mut TestAppContext) {
    let items = || crate::lsp::parse_completion(&serde_json::json!([{"label": "foobar"}]));
    let ed = setup(cx, "\n");
    keys(&ed, cx, "i f o escape");
    ed.update(cx, |e, cx| e.show_completion(items(), 0..2, cx));
    ed.read_with(cx, |e, _| assert!(e.completion_popup.is_none()));
    keys(&ed, cx, ": w");
    ed.update(cx, |e, cx| e.show_completion(items(), 0..2, cx));
    ed.read_with(cx, |e, _| {
        assert!(e.completion_popup.is_none());
        assert!(e.minibuffer.is_some());
    });
}

/// OS-special keys (gpui actions) share one precedence order: a modal surface
/// swallows every one of them — arrows included, which used to slip past an
/// open transient and move point underneath it.
#[gpui::test]
fn action_keys_share_one_precedence_order(cx: &mut TestAppContext) {
    use super::input::{KEY_BACKSPACE, KEY_LEFT, KEY_UP};
    let ed = setup(cx, "abcdef");
    ed.update(cx, |e, cx| {
        e.move_to(3, cx);
        e.transient = Some(TransientState {
            title: "menu".into(),
            columns: Vec::new(),
            sticky: false,
        });
        for key in [&KEY_LEFT, &KEY_UP, &KEY_BACKSPACE] {
            assert!(
                e.route_action_key(key, cx),
                "{} swallowed by the transient",
                key.name
            );
        }
        assert_eq!(e.point(), 3, "nothing moved under the transient");
        assert_eq!(e.active.buffer.full_text(), "abcdef");

        e.transient = None;
        assert!(
            !e.route_action_key(&KEY_LEFT, cx),
            "plain buffer: fallback runs"
        );

        // A special buffer consumes editing keys, but motion keys still move.
        e.active.special = Some("test-special".into());
        assert!(e.route_action_key(&KEY_BACKSPACE, cx));
        assert!(!e.route_action_key(&KEY_LEFT, cx));
    });
}

/// When a terminal's shell exits, the bundled `terminal-exit-hook` kills its
/// buffer (and the terminal backing it).
#[gpui::test]
fn terminal_exit_kills_its_buffer(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(make-terminal "*terminal*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let id = ed.read_with(cx, |e, _| {
        assert!(e.has_buffer("*terminal*"));
        e.terminals
            .values()
            .find(|t| t.buffer_name == "*terminal*")
            .map(|t| t.id)
            .expect("terminal spawned")
    });

    ed.update(cx, |e, cx| e.on_terminal_event(id, TermEvent::Exit, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            !e.has_buffer("*terminal*"),
            "buffers: {:?}",
            e.buffer_names()
        );
        assert!(e.terminals.is_empty());
        assert_eq!(e.layout.leaves().len(), 1);
        assert_ne!(e.status.as_ref(), "Can't delete the sole window");
    });
}

/// When a terminal exits inside a split panel (even when the panel has other
/// buffers in its history), the default `terminal-exit-hook` kills the buffer
/// and closes that panel rather than leaving the panel open with another buffer.
#[gpui::test]
fn terminal_exit_closes_split_panel_instead_of_replacing_buffer(cx: &mut TestAppContext) {
    let ed = setup(cx, "fn main() {}\n");
    ed.update(cx, |e, cx| {
        e.rename_buffer("main.rs", cx);
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        // Put another buffer in this pane's history so we verify `exit` closes
        // the panel instead of restoring `notes.md` into it.
        e.switch_to_doc(make_document("notes.md".into(), None, "notes\n"));
        e.run_script_blocking(
            r#"(make-terminal "*terminal*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let (left, id) = ed.read_with(cx, |e, _| {
        assert_eq!(e.layout.leaves().len(), 2);
        let left = e.layout.leaves()[0];
        let right = e.layout.leaves()[1];
        assert_eq!(e.selected_pane, right);
        assert_eq!(e.pane(right).unwrap().buffer, "*terminal*");
        let id = e
            .terminals
            .values()
            .find(|t| t.buffer_name == "*terminal*")
            .map(|t| t.id)
            .expect("terminal spawned");
        (left, id)
    });

    ed.update(cx, |e, cx| e.on_terminal_event(id, TermEvent::Exit, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            !e.has_buffer("*terminal*"),
            "terminal buffer must be killed"
        );
        assert!(e.terminals.is_empty());
        assert_eq!(
            e.layout.leaves(),
            vec![left],
            "exiting terminal must close its split panel"
        );
        assert_eq!(e.selected_pane, left);
        assert_eq!(e.active.name, "main.rs");
        assert!(
            e.has_buffer("notes.md"),
            "other buffers must remain open in the background"
        );
    });
}

/// When a terminal exits in an unselected split pane, that pane closes cleanly
/// without stealing focus from the user's selected pane.
#[gpui::test]
fn terminal_exit_in_unselected_split_closes_panel_without_moving_focus(cx: &mut TestAppContext) {
    let ed = setup(cx, "fn main() {}\n");
    ed.update(cx, |e, cx| {
        e.rename_buffer("main.rs", cx);
        e.split_window(SplitAxis::Horizontal, cx);
        let mid = e.layout.leaves()[1];
        e.select_pane(mid, cx);
        e.switch_to_doc(make_document("notes.md".into(), None, "notes\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[2];
        e.select_pane(right, cx);
        e.run_script_blocking(
            r#"(make-terminal "*terminal*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let (left, mid, id) = ed.read_with(cx, |e, _| {
        let leaves = e.layout.leaves();
        assert_eq!(leaves.len(), 3);
        let id = e
            .terminals
            .values()
            .find(|t| t.buffer_name == "*terminal*")
            .map(|t| t.id)
            .expect("terminal spawned");
        (leaves[0], leaves[1], id)
    });

    ed.update(cx, |e, cx| {
        e.select_pane(left, cx);
        e.on_terminal_event(id, TermEvent::Exit, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(!e.has_buffer("*terminal*"));
        assert!(e.terminals.is_empty());
        assert_eq!(e.layout.leaves(), vec![left, mid]);
        assert_eq!(e.selected_pane, left);
        assert_eq!(e.active.name, "main.rs");
        assert_eq!(e.pane(mid).unwrap().buffer, "notes.md");
    });
}

/// When a terminal exits inside a split panel of an inactive workspace tab
/// group, that split panel closes without disturbing the active workspace tab.
#[gpui::test]
fn terminal_exit_in_inactive_tab_group_closes_its_split_panel(cx: &mut TestAppContext) {
    let ed = setup(cx, "fn main() {}\n");
    cx.update(|cx| {
        cx.global_mut::<crate::settings::Settings>().set(
            "startup-buffer".into(),
            crate::settings::OptionValue::Str("scratch".into()),
        );
    });
    ed.update(cx, |e, cx| {
        e.rename_buffer("main.rs", cx);
        e.new_workspace_tab(cx);
        e.switch_to_doc(make_document("README.md".into(), None, "# Readme\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.run_script_blocking(
            r#"(make-terminal "*terminal*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let (tab0_id, tab1_id, id) = ed.read_with(cx, |e, _| {
        assert_eq!(e.workspace_tabs.len(), 2);
        assert_eq!(e.layout.leaves().len(), 2);
        let id = e
            .terminals
            .values()
            .find(|t| t.buffer_name == "*terminal*")
            .map(|t| t.id)
            .expect("terminal spawned");
        (e.workspace_tabs[0].id, e.workspace_tabs[1].id, id)
    });

    ed.update(cx, |e, cx| {
        e.switch_workspace_tab(tab0_id, cx);
        e.on_terminal_event(id, TermEvent::Exit, cx);
    });
    settle(&ed, cx);
    ed.update(cx, |e, cx| {
        assert!(!e.has_buffer("*terminal*"));
        assert!(e.terminals.is_empty());
        assert_eq!(e.active.name, "main.rs");
        assert_eq!(e.layout.leaves().len(), 1);

        e.switch_workspace_tab(tab1_id, cx);
        assert_eq!(
            e.layout.leaves().len(),
            1,
            "inactive tab group's terminal split panel must be closed"
        );
        assert_eq!(e.active.name, "README.md");
    });
}

/// When the same terminal buffer is mirrored across multiple split panes,
/// exiting the shell closes every split displaying it and lands focus on the
/// remaining pane without putting a replacement buffer into the closed splits.
#[gpui::test]
fn terminal_exit_when_mirrored_in_multiple_splits_closes_all_its_panels(cx: &mut TestAppContext) {
    let ed = setup(cx, "fn main() {}\n");
    ed.update(cx, |e, cx| {
        e.rename_buffer("main.rs", cx);
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.run_script_blocking(
            r#"(make-terminal "*terminal*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let (left, id) = ed.update(cx, |e, cx| {
        // Mirror `*terminal*` into a third pane and focus it.
        e.split_window(SplitAxis::Vertical, cx);
        let leaves = e.layout.leaves();
        assert_eq!(leaves.len(), 3);
        e.select_pane(leaves[2], cx);
        let id = e
            .terminals
            .values()
            .find(|t| t.buffer_name == "*terminal*")
            .map(|t| t.id)
            .expect("terminal spawned");
        (leaves[0], id)
    });

    ed.update(cx, |e, cx| e.on_terminal_event(id, TermEvent::Exit, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(!e.has_buffer("*terminal*"));
        assert!(e.terminals.is_empty());
        assert_eq!(e.layout.leaves(), vec![left]);
        assert_eq!(e.selected_pane, left);
        assert_eq!(e.active.name, "main.rs");
    });
}

/// When a remote multiplexed terminal exits (`ServerMsg::TermOutput { exited: true }`),
/// `terminal-exit-hook` fires and closes both the remote terminal buffer and its
/// split panel.
#[gpui::test]
fn remote_terminal_exit_closes_buffer_and_split_panel(cx: &mut TestAppContext) {
    use crate::multiplexer::protocol::{BufferKind, ServerMsg, WireTermDelta, WireTermSnapshot};

    let ed = setup(cx, "fn main() {}\n");
    let left = ed.update(cx, |e, cx| {
        e.rename_buffer("main.rs", cx);
        let left = e.layout.leaves()[0];
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);

        let mut doc = make_document("box:zsh".into(), None, "");
        doc.remote = Some(Box::new(super::multiplexer_client::RemoteDocHandle {
            host_alias: "box".into(),
            remote_buf_id: 42,
            remote_name: "zsh".into(),
            kind: BufferKind::Terminal,
            rev: 1,
            inflight: None,
            pending: vec![],
            remote_peers: vec![],
            disconnected: false,
            suppress_send: false,
            last_sent_scroll: None,
        }));
        let tid = super::multiplexer_client::REMOTE_TERM_ID_BIT | doc.id;
        e.multiplexer_clients.remote_terminals.insert(
            tid,
            super::multiplexer_client::RemoteTerminalState::new(
                tid,
                "box:zsh".into(),
                "box".into(),
                42,
                WireTermSnapshot {
                    cols: 80,
                    rows: 24,
                    cursor_visible: true,
                    ..Default::default()
                },
            ),
        );
        e.switch_to_doc(doc);
        left
    });
    settle(&ed, cx);

    ed.update(cx, |e, cx| {
        assert_eq!(e.layout.leaves().len(), 2);
        e.handle_remote_server_msg(
            "box",
            ServerMsg::TermOutput {
                buf_id: 42,
                rev: 2,
                title: None,
                exited: true,
                delta: WireTermDelta {
                    cols: 80,
                    rows: 24,
                    cursor_col: 0,
                    cursor_row: 0,
                    cursor_visible: true,
                    cursor_shape: 0,
                    dirty_rows: vec![],
                    modes: Default::default(),
                    cwd: None,
                    scrollback_count: 0,
                    prompt_marks: None,
                    images: None,
                },
            },
            cx,
        );
    });
    settle(&ed, cx);

    ed.read_with(cx, |e, _| {
        assert!(!e.has_buffer("box:zsh"));
        assert!(e.multiplexer_clients.remote_terminals.is_empty());
        assert_eq!(e.layout.leaves(), vec![left]);
        assert_eq!(e.selected_pane, left);
        assert_eq!(e.active.name, "main.rs");
    });
}

/// Auto-named terminals get clean shell/agent/command names (`sh`, `sh<2>`,
/// `sh · cargo test`, `Claude · Fix terminal naming`), preserve manual
/// `rename-buffer` overrides, and clean up cleanly on exit.
#[gpui::test]
fn terminal_auto_naming_updates_on_commands_agents_and_respects_manual_rename(
    cx: &mut TestAppContext,
) {
    let ed = setup(cx, "");
    ed.update(cx, |e, cx| {
        // Spawn two auto-named shell terminals via empty buffer name.
        e.run_script_blocking(
            r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
        e.run_script_blocking(
            r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);

    let (id1, id2) = ed.read_with(cx, |e, _| {
        let mut ids: Vec<(u64, String)> = e
            .terminals
            .values()
            .map(|t| (t.id, t.buffer_name.clone()))
            .collect();
        ids.sort_by_key(|(id, _)| *id);
        assert_eq!(ids.len(), 2);
        // Neither terminal should be named `*terminal*`.
        for (_, name) in &ids {
            assert!(!name.contains("*terminal*"), "unexpected name: {name}");
        }
        assert_ne!(ids[0].1, ids[1].1);
        (ids[0].0, ids[1].0)
    });

    // Simulate a shell command starting and finishing on terminal 1 (even while inactive).
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get_mut(&id1) {
            t.foreground_args = vec!["cargo".into(), "test".into()];
        }
        e.on_terminal_event(id1, TermEvent::Command("cargo test".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        let name = &e.terminals.get(&id1).unwrap().buffer_name;
        assert_eq!(name, "sh · cargo test");
        assert!(e.has_buffer("sh · cargo test"));
    });

    // Returning to the shell prompt retains the last ran command.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get_mut(&id1) {
            t.foreground_args = vec!["-sh".into()];
        }
        e.on_terminal_event(
            id1,
            TermEvent::Prompt(rustty::PromptMark::CommandFinished { exit_code: Some(0) }),
            cx,
        );
        // Note: `on_terminal_event` forces a live foreground poll which on `/bin/sh -c sleep 30`
        // may see `sleep 30`; override to simulate back-at-prompt cleanly and recompute.
        if let Some(t) = e.terminals.get_mut(&id1) {
            t.foreground_args = vec!["-sh".into()];
            t.command_running = false;
        }
        e.maybe_auto_rename_terminal(id1);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.terminals.get(&id1).unwrap().buffer_name,
            "sh · cargo test"
        );
    });

    // Running Claude with an OSC task title switches to `Claude · <task>`.
    ed.update(cx, |e, _| {
        if let Some(t) = e.terminals.get_mut(&id1) {
            t.foreground_args = vec!["node".into(), "/opt/homebrew/bin/claude".into()];
            t.title = "✳ Fix terminal naming".into();
            t.record_shell_command("claude".into());
        }
        e.maybe_auto_rename_terminal(id1);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.terminals.get(&id1).unwrap().buffer_name,
            "Claude · Fix terminal naming"
        );
        assert!(e.has_buffer("Claude · Fix terminal naming"));
    });

    // Exiting Claude back to the shell drops the stale Claude title and shows `sh · claude`.
    ed.update(cx, |e, _| {
        if let Some(t) = e.terminals.get_mut(&id1) {
            t.foreground_args = vec!["-sh".into()];
            t.command_running = false;
        }
        e.maybe_auto_rename_terminal(id1);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(e.terminals.get(&id1).unwrap().buffer_name, "sh · claude");
    });

    // Manual `M-x rename-buffer` locks the terminal name so later commands don't overwrite it.
    ed.update(cx, |e, cx| {
        e.switch_to_buffer("sh · claude", cx);
        e.rename_buffer("my-dev-shell", cx);
        e.on_terminal_event(id1, TermEvent::Command("git status".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(e.terminals.get(&id1).unwrap().buffer_name, "my-dev-shell");
        assert!(!e.terminals.get(&id1).unwrap().auto_rename);
        assert!(e.has_buffer("my-dev-shell"));
    });

    // Exiting both terminals removes both buffers via `terminal-exit-hook`.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id1, TermEvent::Exit, cx);
        e.on_terminal_event(id2, TermEvent::Exit, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(!e.has_buffer("my-dev-shell"));
        assert!(e.terminals.is_empty());
    });
}

/// Interactive AI chatbot terminals (such as Antigravity / Claude) stay alive
/// as long-lived OS processes until the user exits, so the titlebar's animated
/// running dots must stay off while idle and animate only while processing a
/// chat request (whereas regular shell commands animate for their lifetime).
#[gpui::test]
fn titlebar_running_dots_reflect_agent_chat_processing_only(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);

    let id = ed.read_with(cx, |e, _| {
        e.terminals
            .values()
            .next()
            .map(|t| t.id)
            .expect("terminal spawned")
    });

    let term_running = |e: &Editor| -> bool {
        let name = e.terminals.get(&id).unwrap().buffer_name.as_str();
        e.titlebar_tabs()
            .into_iter()
            .flat_map(|tab| tab.buffers)
            .find(|item| item.title.as_ref() == name)
            .map(|item| item.running)
            .expect("terminal present in titlebar tabs")
    };

    // 1. Ordinary shell command running -> dots animate; idle shell -> dots off.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get_mut(&id) {
            t.foreground_args = vec!["cargo".into(), "test".into()];
        }
        e.on_terminal_event(id, TermEvent::Command("cargo test".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(term_running(e), "regular shell command should animate dots");
    });

    ed.update(cx, |e, _| {
        if let Some(t) = e.terminals.get_mut(&id) {
            t.foreground_args = vec!["-sh".into()];
            t.command_running = false;
            t.sync_active_agent();
        }
    });
    ed.read_with(cx, |e, _| {
        assert!(!term_running(e), "idle shell prompt must not animate dots");
    });

    // 2. Launch Antigravity: process never exits and `command_running` is true,
    //    yet sitting idle at the composer must NOT animate the running dots.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get_mut(&id) {
            t.foreground_args = vec![
                "node".into(),
                "/Users/dev/.local/antigravity-cli/index.js".into(),
            ];
        }
        e.on_terminal_event(id, TermEvent::Command("agy".into()), cx);
        e.on_terminal_event(id, TermEvent::Title("Antigravity — macros".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.terminals.get(&id).unwrap().active_agent(),
            Some(crate::terminal_name::AiAgent::Antigravity)
        );
        assert!(
            !term_running(e),
            "idle Antigravity chatbot must not animate dots continuously"
        );
    });

    // 3. Typing in the composer without pressing Enter stays idle.
    ed.update(cx, |e, cx| {
        e.terminal_input(id, b"fix the running dots".to_vec(), cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(!term_running(e), "typing a draft must not animate dots");
    });

    // 4. Submitting the chat request activates the running dots immediately.
    ed.update(cx, |e, cx| {
        e.terminal_input(id, b"\r".to_vec(), cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(
            term_running(e),
            "submitting a chat request should animate dots"
        );
    });

    // 5. Explicit completion via BEL stops the dots immediately.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Bell, cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(!term_running(e), "BEL completion should stop dots");
    });

    // 6. OSC 9;4 progress protocol starts and stops the dots accurately.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
    });
    ed.read_with(cx, |e, _| {
        assert!(
            term_running(e),
            "OSC 9;4;3 indeterminate should animate dots"
        );
    });
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Paused(None)),
            cx,
        );
    });
    ed.read_with(cx, |e, _| {
        assert!(!term_running(e), "OSC 9;4;4 paused should stop dots");
    });

    // 7. OSC title spinner starts dots; returning to idle title stops them.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Title("⠋ Antigravity — macros".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(term_running(e), "title spinner should animate dots");
    });
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Title("Antigravity — macros".into()), cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(!term_running(e), "idle title should stop dots");
    });

    // Clean up terminal.
    ed.update(cx, |e, cx| e.on_terminal_event(id, TermEvent::Exit, cx));
    settle(&ed, cx);
}

#[cfg(unix)]
#[gpui::test]
fn unread_completion_dot_and_os_notification_banner(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let (id, term_buf_name) = ed.read_with(cx, |e, _| {
        let (&id, t) = e.terminals.iter().next().expect("a terminal");
        (id, t.buffer_name.clone())
    });

    // Put the terminal into an idle AI-agent state (`Command("agy")` + `Title`
    // identify the agent deterministically across macOS and Linux regardless of
    // `/proc` foreground-arg polling).
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Command("agy".into()), cx);
        e.on_terminal_event(id, TermEvent::Title("Antigravity — macros".into()), cx);
        e.sync_terminal_activity_timer(id, cx);
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.terminals.get(&id).unwrap().active_agent(),
            Some(crate::terminal_name::AiAgent::Antigravity)
        );
    });

    // 1. Focused terminal in a focused window: finishing a request must NOT
    //    set an unread dot or emit an OS notification banner.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
    });
    ed.read_with(cx, |e, _| {
        let tabs = e.titlebar_tabs();
        assert!(
            tabs.iter().all(|t| !t.unread),
            "focused terminal must not show unread dot: {tabs:?}"
        );
        assert!(
            !e.buffer_switcher_view(300.0).trigger_unread,
            "focused completion must not flag switcher trigger"
        );
    });
    assert!(
        cx.shown_system_notifications().is_empty(),
        "focused window must not send OS notification banner"
    );

    // 2. Open a second workspace tab group so the terminal tab group is
    //    unfocused, while the Macros window itself stays active.
    ed.update(cx, |e, cx| {
        e.new_workspace_tab(cx);
        e.switch_to_doc(make_document("notes.rs".into(), None, "fn main() {}\n"));
        e.sync_tab_groups();
    });

    // Finish a request in the background terminal tab group.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
    });
    let current_term_name = ed.read_with(cx, |e, _| {
        e.terminals
            .get(&id)
            .map(|t| t.buffer_name.clone())
            .unwrap_or_else(|| term_buf_name.clone())
    });

    // Unfocused terminal tab group shows the unread dot in:
    //  - the tab group pill (`tab.unread`)
    //  - the tab group hover popover (`item.unread`)
    //  - the buffer switcher dropdown (`trigger_unread`, `group.unread`, `row.unread`)
    // and does NOT send an OS banner while the Macros window is active.
    ed.update(cx, |e, _| {
        let tabs = e.titlebar_tabs();
        let term_tab = tabs
            .iter()
            .find(|t| {
                t.buffers
                    .iter()
                    .any(|b| b.title.as_ref() == current_term_name)
            })
            .expect("terminal tab group present");
        assert!(
            term_tab.unread,
            "unfocused finished tab group must show unread dot: {term_tab:?}"
        );
        assert!(
            term_tab
                .buffers
                .iter()
                .find(|b| b.title.as_ref() == current_term_name)
                .unwrap()
                .unread,
            "tab group popover item must show unread dot"
        );
        let active_tab = tabs.iter().find(|t| t.active).expect("active tab");
        assert!(!active_tab.unread, "focused tab group must not be unread");

        e.buffer_switcher.open = true;
        let view = e.buffer_switcher_view(300.0);
        assert!(view.trigger_unread, "switcher trigger must reflect unread");
        let default_group = view
            .groups
            .iter()
            .find(|g| g.status == BufferSwitcherHostStatus::Local)
            .expect("Default group");
        assert!(default_group.unread, "Default group header must be unread");
        assert!(
            default_group
                .rows
                .iter()
                .find(|r| r.label.as_ref() == current_term_name)
                .expect("terminal row in switcher")
                .unread,
            "terminal row in buffer switcher dropdown must show unread dot"
        );
        e.buffer_switcher.open = false;
    });
    assert!(
        cx.shown_system_notifications().is_empty(),
        "in-app unfocused completion while window is active must not send OS banner"
    );

    // 3. Focusing the terminal clears the unread dot everywhere.
    ed.update(cx, |e, cx| {
        let target = e
            .titlebar_tabs()
            .into_iter()
            .find(|t| {
                t.buffers
                    .iter()
                    .any(|b| b.title.as_ref() == current_term_name)
            })
            .expect("terminal tab")
            .target;
        e.titlebar_tab_activate(&target, cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(
            e.titlebar_tabs().iter().all(|t| !t.unread),
            "focusing the terminal must clear its unread dot"
        );
        assert!(!e.buffer_switcher_view(300.0).trigger_unread);
    });

    // 4. When the Macros window itself is unfocused, completion (e.g. title
    //    spinner ended by BEL) sets the unread dot AND sends a native GPUI OS
    //    notification banner tagged with the buffer name.
    ed.update(cx, |e, cx| {
        e.set_window_active(false, cx);
        e.on_terminal_event(id, TermEvent::Title("⠋ Antigravity — macros".into()), cx);
        e.on_terminal_event(id, TermEvent::Bell, cx);
    });
    let notes = cx.shown_system_notifications();
    assert_eq!(
        notes.len(),
        1,
        "unfocused window completion must send exactly one OS notification banner: {notes:?}"
    );
    assert_eq!(notes[0].title.as_ref(), crate::notify::APP_NAME);
    assert_eq!(
        crate::notify::parse_completion_tag(notes[0].tag.as_ref()),
        Some(current_term_name.as_str())
    );
    assert!(
        notes[0].body.ends_with(" finished"),
        "banner body should describe the finished buffer: {:?}",
        notes[0]
    );
    assert_eq!(cx.delivered_system_notifications().len(), 1);
    ed.read_with(cx, |e, _| {
        assert!(
            e.titlebar_tabs().iter().any(|t| t.unread),
            "completion while window is unfocused must mark buffer unread"
        );
    });

    // Returning focus to the Macros window clears the active buffer's dot and
    // dismisses its delivered OS notification.
    ed.update(cx, |e, cx| e.set_window_active(true, cx));
    ed.read_with(cx, |e, _| {
        assert!(
            e.titlebar_tabs().iter().all(|t| !t.unread),
            "refocusing the window must clear the active buffer's unread dot"
        );
    });
    assert!(
        cx.delivered_system_notifications().is_empty(),
        "refocusing the window should dismiss the active buffer's banner"
    );

    // 4b. Clicking an OS notification for a terminal in another workspace tab
    //     switches back to that tab/buffer and clears its unread state.
    let ed_for_click = ed.clone();
    cx.update(|cx| {
        crate::notify::init(cx, move |response, cx| {
            if let Some(buffer_name) = crate::notify::parse_completion_tag(&response.tag) {
                ed_for_click.update(cx, |e, cx| {
                    e.focus_notification_buffer(buffer_name, cx);
                });
            }
        });
    });
    ed.update(cx, |e, cx| {
        e.switch_to_buffer("notes.rs", cx);
        e.set_window_active(false, cx);
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
    });
    let notes_after_bg = cx.shown_system_notifications();
    assert_eq!(notes_after_bg.len(), 2);
    let bg_tag = notes_after_bg[1].tag.clone();
    cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: bg_tag,
        action_id: None,
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active.name, current_term_name,
            "clicking notification must focus the finished buffer"
        );
        assert!(
            e.titlebar_tabs().iter().all(|t| !t.unread),
            "clicking notification must clear the buffer's unread dot"
        );
    });
    assert!(
        cx.delivered_system_notifications().is_empty(),
        "clicking notification must dismiss the delivered banner"
    );

    // 5. Setting `notify-on-finish` to false suppresses OS banners while
    //    preserving the in-app unread dot.
    let shown_before_disable = cx.shown_system_notifications().len();
    ed.update(cx, |e, cx| {
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.set(
                "notify-on-finish".into(),
                crate::settings::OptionValue::Bool(false),
            );
        });
        e.set_window_active(false, cx);
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        shown_before_disable,
        "notify-on-finish = false must suppress OS notification banners"
    );
    ed.read_with(cx, |e, _| {
        assert!(
            e.titlebar_tabs().iter().any(|t| t.unread),
            "in-app unread dot must still appear when OS banners are disabled"
        );
    });

    // 6. Non-terminal background buffer (e.g. `*compilation*`) also shows an
    //    unread dot in the collapsed/expanded Special section and clears on focus.
    ed.update(cx, |e, cx| {
        e.set_window_active(true, cx);
        e.inactive
            .push(make_document("*compilation*".into(), None, "finished\n"));
        e.on_buffer_processing_finished("*compilation*", cx);
        e.buffer_switcher.open = true;
        let collapsed = e.buffer_switcher_view(300.0);
        assert!(collapsed.trigger_unread);
        let special_collapsed = collapsed
            .groups
            .iter()
            .find(|g| matches!(g.status, BufferSwitcherHostStatus::Special { .. }))
            .expect("Special section");
        assert!(
            special_collapsed.unread,
            "collapsed Special section must show unread dot when *compilation* finishes"
        );
        e.buffer_switcher.special_expanded = true;
        let expanded = e.buffer_switcher_view(300.0);
        let special_expanded = expanded
            .groups
            .iter()
            .find(|g| matches!(g.status, BufferSwitcherHostStatus::Special { .. }))
            .expect("expanded Special section");
        assert!(
            special_expanded
                .rows
                .iter()
                .find(|r| r.label.as_ref() == "*compilation*")
                .expect("*compilation* row")
                .unread,
            "*compilation* row must show unread dot"
        );
        e.buffer_switcher.open = false;
        e.switch_to_buffer("*compilation*", cx);
    });
    ed.read_with(cx, |e, _| {
        assert!(
            !e.buffer_switcher_view(300.0).trigger_unread,
            "focusing *compilation* must clear its unread dot"
        );
    });

    // Clean up terminal.
    ed.update(cx, |e, cx| e.on_terminal_event(id, TermEvent::Exit, cx));
    settle(&ed, cx);
}

#[cfg(unix)]
#[gpui::test]
fn os_notifications_dedupe_osc99_oscillation_and_short_commands(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
            cx,
        );
    });
    settle(&ed, cx);
    let id = ed.read_with(cx, |e, _| *e.terminals.keys().next().expect("a terminal"));

    // Put terminal into an idle AI-agent state.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Command("claude".into()), cx);
        e.on_terminal_event(id, TermEvent::Title("✳ Claude Code".into()), cx);
        e.sync_terminal_activity_timer(id, cx);
    });

    // 1. Oscillating explicit completions while unfocused must fire only ONE OS
    //    banner until the user focuses the buffer again.
    ed.update(cx, |e, cx| {
        e.set_window_active(false, cx);
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
        // Second cycle while still unfocused must NOT fire another OS banner.
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
        // Idle BEL while still unfocused must NOT fire another OS banner either.
        e.on_terminal_event(id, TermEvent::Bell, cx);
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        1,
        "oscillating background agent must only emit one OS banner before refocus"
    );

    // Refocusing clears banner_sent_since_focus and dismisses the banner.
    ed.update(cx, |e, cx| e.set_window_active(true, cx));
    assert!(cx.delivered_system_notifications().is_empty());

    // 2. OSC 99 while Macros is focused must NOT pop an OS banner (even with
    //    default `Always` occasion), and suppresses duplicate generic completion
    //    banners for that agent once unfocused.
    let osc99_always = rustty::DesktopNotification {
        id: "turn-1".into(),
        title: "Claude".into(),
        body: "Needs approval".into(),
        occasion: rustty::NotificationOccasion::Always,
        ..Default::default()
    };
    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Notification(osc99_always.clone()), cx);
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        1,
        "focused OSC 99 must not emit an OS notification banner"
    );

    // Now unfocus Macros: since this agent already emitted OSC 99, a generic
    // OSC 9;4 / BEL completion must NOT fire a duplicate generic banner, while
    // the agent's own OSC 99 banner DOES fire once.
    ed.update(cx, |e, cx| {
        e.set_window_active(false, cx);
        e.on_terminal_event(
            id,
            TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(id, TermEvent::Progress(rustty::ProgressState::Hidden), cx);
        e.on_terminal_event(id, TermEvent::Bell, cx);
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        1,
        "generic completion banner must be suppressed for an OSC 99-capable agent"
    );

    ed.update(cx, |e, cx| {
        e.on_terminal_event(id, TermEvent::Notification(osc99_always.clone()), cx);
    });
    let notes = cx.shown_system_notifications();
    assert_eq!(
        notes.len(),
        2,
        "unfocused OSC 99 must deliver its OS banner"
    );
    assert_eq!(
        crate::notify::parse_osc99_tag(notes[1].tag.as_ref()),
        Some((id, "turn-1"))
    );

    // 3. `notify-on-finish = false` must also suppress OSC 99 OS banners.
    ed.update(cx, |e, cx| {
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.set(
                "notify-on-finish".into(),
                crate::settings::OptionValue::Bool(false),
            );
        });
        e.on_terminal_event(id, TermEvent::Notification(osc99_always), cx);
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        2,
        "notify-on-finish = false must suppress OSC 99 banners too"
    );

    // 4. Short non-agent shell commands (including those without OSC 133;D
    //    duration) must NOT bypass `terminal-notify-min-seconds` (default 10s).
    ed.update(cx, |e, cx| {
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.set(
                "notify-on-finish".into(),
                crate::settings::OptionValue::Bool(true),
            );
        });
        e.set_window_active(true, cx);
        e.on_terminal_event(id, TermEvent::Exit, cx);
    });
    settle(&ed, cx);

    // Spawn a shell-like terminal and run a sub-second OSC 133 command while unfocused.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(r#"(make-terminal "" "/bin/sh" (list) "/tmp")"#, cx);
    });
    settle(&ed, cx);
    let sh_id = ed.read_with(cx, |e, _| {
        *e.terminals
            .keys()
            .find(|&&k| k != id)
            .expect("shell terminal")
    });
    ed.update(cx, |e, cx| {
        e.set_window_active(false, cx);
        e.on_terminal_event(sh_id, TermEvent::Command("ls".into()), cx);
        e.on_terminal_event(
            sh_id,
            TermEvent::Prompt(rustty::PromptMark::CommandExecuted),
            cx,
        );
        e.on_terminal_event(
            sh_id,
            TermEvent::Prompt(rustty::PromptMark::CommandFinished { exit_code: Some(0) }),
            cx,
        );
        // PromptStart without CommandFinished after a quick command must also not fire.
        e.on_terminal_event(
            sh_id,
            TermEvent::Prompt(rustty::PromptMark::CommandExecuted),
            cx,
        );
        e.on_terminal_event(
            sh_id,
            TermEvent::Prompt(rustty::PromptMark::PromptStart),
            cx,
        );
    });
    assert_eq!(
        cx.shown_system_notifications().len(),
        2,
        "sub-second shell commands must not emit OS notification banners"
    );

    // Clean up shell terminal.
    ed.update(cx, |e, cx| e.on_terminal_event(sh_id, TermEvent::Exit, cx));
    settle(&ed, cx);
}

/// Lisp reindent leaves multi-line string content alone — including a docstring
/// line that starts with `(`, which must not be taken for a top-level form.
#[gpui::test]
fn lisp_reindent_skips_string_content(cx: &mut TestAppContext) {
    let editor = setup_json(
        cx,
        "t.scm",
        "(define (f)\n\"doc\n(f) returns 1\n  kept\")\n(g\nx)\n",
    );
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::ReindentRegion, cx)
    });
    settle(&editor, cx);
    assert_eq!(
        text(&editor, cx),
        "(define (f)\n  \"doc\n(f) returns 1\n  kept\")\n(g\n x)\n"
    );
}

/// In a Lisp buffer `'` is a quote prefix, not a paired delimiter.
#[gpui::test]
fn lisp_electric_pair_leaves_quote_unpaired(cx: &mut TestAppContext) {
    let editor = setup_json(cx, "t.scm", "");
    editor.update(cx, |e, cx| {
        e.electric_pair = true;
        assert!(!e.electric_pair_insert(&(0..0), "'", cx));
        assert!(e.electric_pair_insert(&(0..0), "(", cx));
        assert_eq!(e.active.buffer.full_text(), "()");
    });
}

/// Wait (real time) until the ANVIL REPL transcript contains `needle`: results
/// come from the engine's own OS thread, which `run_until_parked` can't see.
fn wait_for_repl(editor: &Entity<Editor>, cx: &mut TestAppContext, needle: &str) -> String {
    for _ in 0..400 {
        settle(editor, cx);
        let t = editor.read_with(cx, |e, _| {
            if e.active.name == super::anvil_repl::ANVIL_REPL_BUFFER {
                e.active.buffer.full_text()
            } else {
                String::new()
            }
        });
        if t.contains(needle) {
            return t;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("REPL never showed {needle:?}");
}

/// The ANVIL REPL takes multi-line input: RET inside an unfinished form opens
/// an indented continuation line, RET on a complete form evaluates it, and the
/// result lands above the input region as a comment. M-p recalls the input.
#[gpui::test]
fn anvil_repl_multiline_input_and_history(cx: &mut TestAppContext) {
    let ed = setup_json(cx, "t.txt", "");
    ed.update(cx, |e, cx| e.anvil_repl_open(cx));
    settle(&ed, cx);
    let type_and_ret = |ed: &Entity<Editor>, cx: &mut TestAppContext, text: &str| {
        ed.update(cx, |e, cx| {
            e.type_text(None, text, cx);
            e.anvil_send_input(cx);
        });
    };
    type_and_ret(&ed, cx, "(define (sq x)");
    let t = ed.read_with(cx, |e, _| e.active.buffer.full_text());
    assert!(
        t.ends_with("(define (sq x)\n  "),
        "continuation line, got {t:?}"
    );
    type_and_ret(&ed, cx, "(* x x))");
    wait_for_repl(&ed, cx, ";; => (no value)");
    // While a slow eval runs, typed input stays below its result.
    type_and_ret(&ed, cx, "(begin (displayln \"hi\") (sq 7))");
    ed.update(cx, |e, cx| e.type_text(None, "next", cx));
    let t = wait_for_repl(&ed, cx, ";; => 49");
    assert!(t.contains(";; hi\n;; => 49\nnext"), "got {t:?}");
    // M-p replaces the input with the last submitted form.
    ed.update(cx, |e, cx| e.anvil_history(true, cx));
    let t = ed.read_with(cx, |e, _| e.active.buffer.full_text());
    assert!(
        t.ends_with("(begin (displayln \"hi\") (sq 7))"),
        "got {t:?}"
    );
}

/// Structural editing in a Steel buffer: C-M-f moves over a sexp (a paren in a
/// string doesn't stop it), and slurp is a single undo step.
#[gpui::test]
fn steel_structural_motion_and_slurp(cx: &mut TestAppContext) {
    let ed = setup_json(cx, "t.scm", "(a \")\" b) c");
    ed.update(cx, |e, cx| e.move_to(0, cx));
    ed.update(cx, |e, cx| {
        e.dispatch_keystroke(&keystroke("ctrl-alt-f"), cx)
    });
    settle(&ed, cx);
    assert_eq!(ed.read_with(cx, |e, _| e.point()), 9);
    ed.update(cx, |e, cx| {
        e.move_to(1, cx);
        e.apply_command(EditorCommand::Structural(StructuralOp::SlurpForward), cx);
    });
    assert_eq!(text(&ed, cx), "(a \")\" b c)");
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::Undo, cx));
    settle(&ed, cx);
    assert_eq!(text(&ed, cx), "(a \")\" b) c");
}

/// `;` after `tx` moves to before the NEXT `x` (it used to re-find the same
/// one and stay put), and `~` toggles a multibyte letter.
#[gpui::test]
fn evil_till_repeat_and_multibyte_toggle_case(cx: &mut TestAppContext) {
    let ed = setup(cx, "a x b x c\n");
    keys(&ed, cx, "t x");
    assert_eq!(ed.read_with(cx, |e, _| e.point()), 1);
    keys(&ed, cx, ";");
    assert_eq!(ed.read_with(cx, |e, _| e.point()), 5);
    let ed = setup(cx, "éa\n");
    keys(&ed, cx, "~");
    assert_eq!(text(&ed, cx), "Éa\n");
}

/// A process's on-exit callback sees the buffer the user is in now, not the
/// one published when it was spawned: a process whose stdout goes to a file
/// fires only the exit callback, so it can't lean on the Line branch's
/// republish.
#[cfg(unix)]
#[gpui::test]
fn process_on_exit_sees_current_buffer(cx: &mut TestAppContext) {
    let ed = setup_json(cx, "before.txt", "");
    ed.update(cx, |e, cx| {
        e.script
            .eval("(define exit-buffer #f) (define (on-done code) (set! exit-buffer (current-buffer)))")
            .unwrap();
        e.publish_point();
        // Switch without republishing, as a render that installs a buffer
        // and spawns a process from the same command does.
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document("after.txt".into(), None, ""));
        e.make_process(
            crate::script::MakeProcessArgs {
                id: 4242,
                program: "true".into(),
                args: vec![],
                env: Default::default(),
                on_output: "ignore".into(),
                on_exit: Some("on-done".into()),
            },
            cx,
        );
    });
    for _ in 0..400 {
        settle(&ed, cx);
        let got = ed.read_with(cx, |e, _| e.script.eval("exit-buffer").unwrap().value);
        if got.as_deref() != Some("#f") {
            assert_eq!(got.as_deref(), Some("\"after.txt\""));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("on-exit never ran");
}

/// LSP completion in a Lisp buffer anchors on a symbol boundary: typing
/// `(plot-b` in a `*.macros.scm` file against the builtin `macros-scheme`
/// server opens a popup with `plot-bars`. A word-boundary anchor (`b`) used to
/// filter every `plot-…` label the server returned, so nothing showed.
#[gpui::test]
fn lisp_completion_keeps_hyphenated_prefix(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("macros-lispcomp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.macros.scm");
    std::fs::write(&path, "\n").unwrap();
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document(
            "test.macros.scm".into(),
            Some(path.clone()),
            "\n",
        ));
        assert_eq!(e.active_language().as_deref(), Some("macros-scheme"));
        e.maybe_start_lsp(cx);
    });
    // The builtin server answers on its own thread: pump until it's ready
    // and has the buffer open.
    let ready = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            let uri = e.active_uri();
            e.servers
                .get("macros-scheme")
                .is_some_and(|s| s.ready && s.open.contains(&uri))
        })
    };
    for _ in 0..200 {
        if ready(&ed, cx) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        settle(&ed, cx);
    }
    assert!(
        ready(&ed, cx),
        "builtin macros-scheme server never became ready"
    );

    keys(&ed, cx, "i ( p l o t - b");
    ed.update(cx, |e, cx| {
        e.completion_popup = None;
        e.completion_auto_pending = false;
        e.completion_at_point(cx);
    });
    let labels = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            e.completion_view()
                .map(|v| v.items.into_iter().map(|r| r.label).collect::<Vec<_>>())
        })
    };
    for _ in 0..200 {
        if labels(&ed, cx).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        settle(&ed, cx);
    }
    let labels = labels(&ed, cx).expect("completion popup is visible");
    assert!(labels.iter().any(|l| l == "plot-bars"), "{labels:?}");
    let anchor = ed.read_with(cx, |e, _| e.completion_popup.as_ref().map(|p| p.anchor));
    assert_eq!(anchor, Some(1), "anchored at the symbol start, after `(`");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Helm multi-select acts on exactly what was marked: marks are per source (a
/// candidate string shared with another source isn't swept in), RET runs each
/// mark's own source action, and the M-a action menu applies the chosen action
/// to every mark in that source — not just the highlighted candidate.
#[gpui::test]
fn helm_marks_drive_accept_and_the_action_menu(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    let open = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.update(cx, |e, cx| {
            e.run_script_blocking(
                r#"(begin
                     (set! *picked* '())
                     (helm (list (list "One" (list "x" "y")
                                       (list (list "A" 'pick-a) (list "B" 'pick-b)))
                                 (list "Two" (list "x" "z") 'pick-c))))"#,
                cx,
            );
        });
        settle(ed, cx);
    };
    let picked = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            e.script.eval("(reverse *picked*)").unwrap().value
        })
    };
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(begin
                 (define *picked* '())
                 (define (pick-a c) (set! *picked* (cons (string-append "a:" c) *picked*)))
                 (define (pick-b c) (set! *picked* (cons (string-append "b:" c) *picked*)))
                 (define (pick-c c) (set! *picked* (cons (string-append "c:" c) *picked*))))"#,
            cx,
        );
    });

    // Mark One/x and One/y (C-SPC advances); RET leaves Two/x alone.
    open(&ed, cx);
    ed.update(cx, |e, cx| {
        e.helm_toggle_mark(cx);
        e.helm_toggle_mark(cx);
        e.helm_accept(cx);
    });
    settle(&ed, cx);
    assert_eq!(picked(&ed, cx).as_deref(), Some(r#"("a:x" "a:y")"#));

    // A mark in each source: each runs its own source's action.
    open(&ed, cx);
    ed.update(cx, |e, cx| {
        e.helm_toggle_mark(cx); // One/x
        e.helm_next(cx); // skip One/y, land on Two/x
        e.helm_toggle_mark(cx);
        e.helm_accept(cx);
    });
    settle(&ed, cx);
    assert_eq!(picked(&ed, cx).as_deref(), Some(r#"("a:x" "c:x")"#));

    // M-a → "B" runs on both marks in the source, not just the selection.
    open(&ed, cx);
    ed.update(cx, |e, cx| {
        e.helm_toggle_mark(cx);
        e.helm_toggle_mark(cx);
        e.helm_previous(cx); // back from Two/x into the marked source
        e.helm_action_menu(cx);
        e.helm_next(cx); // "A" → "B"
        e.helm_accept(cx);
    });
    settle(&ed, cx);
    assert_eq!(picked(&ed, cx).as_deref(), Some(r#"("b:x" "b:y")"#));
}

#[cfg(unix)]
#[gpui::test]
fn terminal_shell_integration_osc51_env_ssh_and_lifecycle_hooks(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    let tmp = std::env::temp_dir().join(format!("macros-shell-int-e2e-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let sample_file = tmp.join("hello.rs");
    std::fs::write(&sample_file, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();

    // Register lifecycle hooks that record into a Scheme global and mirror to a mode-line slot.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"
            (define *hook-log* '())
            (define (record-hook! entry)
              (set! *hook-log* (cons entry *hook-log*))
              (set-mode-line-slot "test-hook-log" (join-lines (reverse *hook-log*))))
            (define (on-cmd-start s) (record-hook! (string-append "start:" s)))
            (define (on-cmd-finish s) (record-hook! (string-append "finish:" s)))
            (define (on-env s) (record-hook! (string-append "env:" s)))
            (add-hook "terminal-command-start-hook" "on-cmd-start")
            (add-hook "terminal-command-finish-hook" "on-cmd-finish")
            (add-hook "terminal-env-hook" "on-env")
            "#,
            cx,
        );
    });
    settle(&ed, cx);

    let tmp_str = tmp
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            &format!(r#"(make-terminal "" "/bin/sh" (list "-c" "sleep 30") "{tmp_str}")"#),
            cx,
        );
    });
    settle(&ed, cx);
    let tid = ed.read_with(cx, |e, _| *e.terminals.keys().next().expect("a terminal"));

    // 1. Shell environment propagation: OSC 633;P;Env updates mode line, Scheme reads, and hook.
    let mut env = rustty::ShellEnv {
        label: Some("venv:.venv".to_string()),
        vars: std::collections::BTreeMap::new(),
    };
    env.vars
        .insert("VIRTUAL_ENV".to_string(), "/proj/.venv".to_string());
    ed.update(cx, |e, cx| {
        e.on_terminal_event(tid, TermEvent::ShellEnv(env.clone()), cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let ml: String = e
            .mode_line_segments()
            .into_iter()
            .map(|(s, _)| s.to_string())
            .collect();
        assert!(
            ml.contains("[venv:.venv]"),
            "mode line should show active shell env, got: {ml:?}"
        );
    });
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(set-mode-line-slot "test-env-read" (string-append (terminal-shell-env) "|" (terminal-env-var "VIRTUAL_ENV")))"#,
            cx,
        );
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.mode_line_slots.get("test-env-read").map(|s| s.as_ref()),
            Some("venv:.venv|/proj/.venv")
        );
    });

    // 2. OSC 133 command start/finish lifecycle hooks + last command output buffer.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get(&tid) {
            t.session()
                .feed_str("\x1b]133;A\x07$ \x1b]133;B\x07cargo check\x1b]133;C\x07\r\nwarning: unused var\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        }
        e.on_terminal_event(tid, TermEvent::Command("cargo check".to_string()), cx);
        e.on_terminal_event(
            tid,
            TermEvent::Prompt(rustty::PromptMark::CommandExecuted),
            cx,
        );
        e.on_terminal_event(
            tid,
            TermEvent::Prompt(rustty::PromptMark::CommandFinished {
                exit_code: Some(0),
            }),
            cx,
        );
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let log = e
            .mode_line_slots
            .get("test-hook-log")
            .map(|s| s.as_ref())
            .unwrap_or("");
        assert!(
            log.contains("env:venv:.venv"),
            "missing env hook in {log:?}"
        );
        assert!(
            log.contains("start:") && log.contains("cargo check"),
            "missing command-start hook in {log:?}"
        );
        assert!(
            log.contains("finish:") && log.contains("cargo check\t0\t"),
            "missing command-finish hook in {log:?}"
        );
    });

    // Open last command output in `*Term Output*` (`compile-mode`).
    ed.update(cx, |e, cx| {
        e.terminal_open_last_output(cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let out_doc = e
            .doc_by_name("*Term Output*")
            .expect("*Term Output* created");
        assert_eq!(out_doc.modes.major(), "compile-mode");
        let content = out_doc.buffer.full_text();
        assert!(
            content.contains("$ cargo check") && content.contains("warning: unused var"),
            "unexpected *Term Output* content: {content:?}"
        );
    });

    // 3. SSH-aware OSC 7 updates remote host, auto-name, and file link resolution.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get(&tid) {
            t.session()
                .feed_str("\x1b]7;file://prod-box.invalid/srv/app\x07\r\nsrc/lib.rs:12\r\n");
        }
        e.on_terminal_event(tid, TermEvent::WorkingDirectory("/srv/app".to_string()), cx);
    });
    ed.read_with(cx, |e, _| {
        let t = e.terminals.get(&tid).expect("terminal alive");
        assert_eq!(t.remote_ssh_host.as_deref(), Some("prod-box.invalid"));
        assert_eq!(t.remote_ssh_cwd.as_deref(), Some("/srv/app"));
        assert_eq!(t.desired_name(), "ssh · prod-box.invalid");
    });

    // 4. Return to local directory and test OSC 51 `find-file` shell helper.
    ed.update(cx, |e, cx| {
        if let Some(t) = e.terminals.get(&tid) {
            t.session()
                .feed_str(&format!("\x1b]7;file://localhost{}\x07", tmp.display()));
        }
        e.on_terminal_event(
            tid,
            TermEvent::WorkingDirectory(tmp.to_string_lossy().into_owned()),
            cx,
        );
        e.on_terminal_event(
            tid,
            TermEvent::ShellAction {
                verb: "find-file".to_string(),
                args: vec!["hello.rs:2".to_string()],
            },
            cx,
        );
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active
                .path
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("hello.rs"),
            "OSC 51 find-file must open hello.rs"
        );
    });

    // Clean up spawned terminal.
    ed.update(cx, |e, cx| e.on_terminal_event(tid, TermEvent::Exit, cx));
    settle(&ed, cx);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Clicking `+` in the top-right title bar (`new_workspace_tab` with
/// `startup-buffer = "terminal"`) always spawns the new terminal in `$HOME`,
/// even when a sticky perspective is active or the previous tab's terminal/file
/// is in another directory.
#[gpui::test]
fn titlebar_plus_terminal_always_starts_in_home_directory(cx: &mut TestAppContext) {
    let expected_home = crate::runtime::home_dir().expect("test environment must define HOME");
    let ed = setup(cx, "fn main() {}\n");
    cx.update(|cx| {
        let s = cx.global_mut::<crate::settings::Settings>();
        s.set(
            "startup-buffer".into(),
            crate::settings::OptionValue::Str("terminal".into()),
        );
        s.set(
            "terminal-shell".into(),
            crate::settings::OptionValue::Str("/bin/sh".into()),
        );
        s.set(
            "terminal-login-shell".into(),
            crate::settings::OptionValue::Bool(false),
        );
        s.set(
            "terminal-shell-integration".into(),
            crate::settings::OptionValue::Bool(false),
        );
    });

    let repo = TempDir::new("plus-home-repo");
    repo.write_file("Cargo.toml", "[package]\nname = \"demo\"\n");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let src_file = repo.join("src/main.rs");
    std::fs::write(&src_file, "fn main() {}\n").unwrap();
    let other_dir = TempDir::new("plus-home-other");

    let repo_str = repo.to_string_lossy().into_owned();
    let src_file_str = src_file.to_string_lossy().into_owned();

    // Activate a file inside a project and pin `*perspective-current*` to it.
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "main.rs".into(),
            Some(src_file.clone()),
            "fn main() {}\n",
        ));
        e.after_activation(true, cx);
        e.run_script_blocking(
            &format!(
                r#"(begin (perspective-update "{repo_str}" "{src_file_str}") (perspective-open "{repo_str}"))"#
            ),
            cx,
        );
    });
    settle(&ed, cx);

    // 1. Click `+` from the project file tab -> terminal must start in `$HOME`.
    ed.update(cx, |e, cx| e.new_workspace_tab(cx));
    settle(&ed, cx);
    let term1_id = ed.read_with(cx, |e, _| {
        let tid = e
            .active_terminal_id()
            .expect("new_workspace_tab should focus newly spawned terminal");
        let term = e.terminals.get(&tid).expect("terminal present");
        assert_eq!(
            term.cwd.as_deref(),
            Some(expected_home.as_path()),
            "title-bar '+' terminal must start in $HOME, not sticky perspective {repo_str}"
        );
        tid
    });

    // 2. Move that terminal to another directory, then click `+` again ->
    //    the next workspace tab terminal must still start in `$HOME`.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            term1_id,
            TermEvent::WorkingDirectory(other_dir.to_string_lossy().into_owned()),
            cx,
        );
        e.new_workspace_tab(cx);
    });
    settle(&ed, cx);
    let term2_id = ed.read_with(cx, |e, _| {
        let tid = e
            .active_terminal_id()
            .expect("second new_workspace_tab should focus newly spawned terminal");
        assert_ne!(tid, term1_id);
        let term = e.terminals.get(&tid).expect("second terminal present");
        assert_eq!(
            term.cwd.as_deref(),
            Some(expected_home.as_path()),
            "second title-bar '+' terminal must also start in $HOME"
        );
        tid
    });

    // Clean up spawned terminals.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(term2_id, TermEvent::Exit, cx);
        e.on_terminal_event(term1_id, TermEvent::Exit, cx);
    });
    settle(&ed, cx);
}

/// Creating terminals from a buffer title bar's Split Right / Split Down
/// buttons (`pane_header_split`) resolves the directory from the active tab
/// group first, then falls back to `(project-directory)`:
/// 1. Active local terminal -> exact live terminal CWD (preserving subdirs).
/// 2. Active local file -> enclosing project root if in a project, else parent dir.
/// 3. Active fileless buffer inside a tab group -> sibling lead pane's resolved dir.
/// 4. Tab group with no local directory (e.g. sole `*scratch*`) -> `*perspective-current*`
///    -> `process_cwd`.
#[gpui::test]
fn pane_header_split_terminal_follows_directory_priority(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    cx.update(|cx| {
        let s = cx.global_mut::<crate::settings::Settings>();
        s.set(
            "terminal-shell".into(),
            crate::settings::OptionValue::Str("/bin/sh".into()),
        );
        s.set(
            "terminal-login-shell".into(),
            crate::settings::OptionValue::Bool(false),
        );
        s.set(
            "terminal-shell-integration".into(),
            crate::settings::OptionValue::Bool(false),
        );
    });

    let plain_dir = TempDir::new("split-plain");
    let plain_file = plain_dir.write_file("note.txt", "hello\n");
    let term_cwd_dir = TempDir::new("split-term-cwd");
    let proj_dir = TempDir::new("split-proj");
    proj_dir.write_file("Cargo.toml", "[package]\nname = \"proj\"\n");
    std::fs::create_dir_all(proj_dir.join("sub")).unwrap();
    let proj_file = proj_dir.join("sub/app.rs");
    std::fs::write(&proj_file, "fn main() {}\n").unwrap();
    let persp_dir = TempDir::new("split-persp");
    persp_dir.write_file("Cargo.toml", "[package]\nname = \"persp\"\n");
    let persp_file = persp_dir.write_file("lib.rs", "");

    // Ensure no active perspective is carried over.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(
            "(let ((cur (perspective-current))) (when cur (perspective-remove cur)))",
            cx,
        );
    });
    settle(&ed, cx);

    // 1. Plain file outside any project -> active file's parent directory.
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "note.txt".into(),
            Some(plain_file.clone()),
            "hello\n",
        ));
        e.after_activation(true, cx);
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Horizontal, cx);
    });
    settle(&ed, cx);
    let tid1 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal 1");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(plain_dir.as_ref()),
            "split right on non-project file should use file's directory"
        );
        tid
    });

    // 2. Active terminal outside any project -> active terminal's live CWD.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            tid1,
            TermEvent::WorkingDirectory(term_cwd_dir.to_string_lossy().into_owned()),
            cx,
        );
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Vertical, cx);
    });
    settle(&ed, cx);
    let tid2 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal 2");
        assert_ne!(tid, tid1);
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(term_cwd_dir.as_ref()),
            "split down on non-project terminal should use active terminal CWD"
        );
        tid
    });

    // 3. File in a project subdirectory (with no perspective) -> project root.
    ed.update(cx, |e, cx| {
        e.delete_other_windows(cx);
        e.switch_to_doc(make_document(
            "app.rs".into(),
            Some(proj_file.clone()),
            "fn main() {}\n",
        ));
        e.after_activation(true, cx);
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Horizontal, cx);
    });
    settle(&ed, cx);
    let tid3 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal 3");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(proj_dir.as_ref()),
            "split right on project file should use project root"
        );
        tid
    });

    // 4. Active tab group's own file directory wins over a sticky global
    //    perspective from another project.
    let persp_str = persp_dir.to_string_lossy().into_owned();
    let persp_file_str = persp_file.to_string_lossy().into_owned();
    ed.update(cx, |e, cx| {
        e.delete_other_windows(cx);
        e.run_script_blocking(
            &format!(
                r#"(begin (perspective-update "{persp_str}" "{persp_file_str}") (perspective-open "{persp_str}"))"#
            ),
            cx,
        );
    });
    // Drain the queued `open-file` command from `perspective-open` before switching to `note.txt`
    // and splitting, so it doesn't land after `pane_header_split` and replace the active terminal.
    settle(&ed, cx);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "note.txt".into(),
            Some(plain_file.clone()),
            "hello\n",
        ));
        e.after_activation(true, cx);
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Vertical, cx);
    });
    settle(&ed, cx);
    let tid4 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal 4");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(plain_dir.as_ref()),
            "split down on plain file should use its tab group's directory over stale perspective"
        );
        tid
    });

    // 5. Fileless tab group (sole `*scratch*` with no file or terminal panes)
    //    falls back to the active perspective root.
    ed.update(cx, |e, cx| {
        e.delete_other_windows(cx);
        e.open_scratch_buffer(cx);
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Vertical, cx);
    });
    settle(&ed, cx);
    let tid5 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal 5");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(persp_dir.as_ref()),
            "split down on fileless tab group should fall back to active perspective root"
        );
        tid
    });

    // Clean up spawned terminals.
    ed.update(cx, |e, cx| {
        for tid in [tid5, tid4, tid3, tid2, tid1] {
            e.on_terminal_event(tid, TermEvent::Exit, cx);
        }
    });
    settle(&ed, cx);
}

/// Regression tests for tab-group-scoped terminal startup directories across
/// multiple workspace tab groups, terminal subdirectories, fileless sibling
/// panes, `split_window_with_terminal`, and `+` hold-click `TermProgram`.
#[gpui::test]
fn new_terminal_cwd_matches_tab_group_across_workspace_tabs_and_splits(cx: &mut TestAppContext) {
    let expected_home = crate::runtime::home_dir().expect("test environment must define HOME");
    let ed = setup(cx, "");
    cx.update(|cx| {
        let s = cx.global_mut::<crate::settings::Settings>();
        s.set(
            "terminal-shell".into(),
            crate::settings::OptionValue::Str("/bin/sh".into()),
        );
        s.set(
            "terminal-login-shell".into(),
            crate::settings::OptionValue::Bool(false),
        );
        s.set(
            "terminal-shell-integration".into(),
            crate::settings::OptionValue::Bool(false),
        );
    });

    let repo_a = TempDir::new("tg-cwd-repo-a");
    repo_a.write_file("Cargo.toml", "[package]\nname = \"a\"\n");
    std::fs::create_dir_all(repo_a.join("crates/sub")).unwrap();
    let file_a = repo_a.join("crates/sub/lib.rs");
    std::fs::write(&file_a, "pub fn a() {}\n").unwrap();

    let repo_b = TempDir::new("tg-cwd-repo-b");
    repo_b.write_file("Cargo.toml", "[package]\nname = \"b\"\n");
    let file_b = repo_b.write_file("main.rs", "fn main() {}\n");

    let repo_b_str = repo_b.to_string_lossy().into_owned();
    let file_b_str = file_b.to_string_lossy().into_owned();

    // Tab group 1: file inside repo_a/crates/sub.
    let ws1_id = ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "lib.rs".into(),
            Some(file_a.clone()),
            "pub fn a() {}\n",
        ));
        e.after_activation(true, cx);
        e.active_tab_group_id().expect("tab group 1 id")
    });
    settle(&ed, cx);

    // Tab group 2: file inside repo_b, pinning `*perspective-current*` to repo_b.
    ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(titlebar_menu::NewBufferMenuAction::NewEmptyBuffer, cx);
        e.switch_to_doc(make_document(
            "main.rs".into(),
            Some(file_b.clone()),
            "fn main() {}\n",
        ));
        e.after_activation(true, cx);
        e.run_script_blocking(
            &format!(
                r#"(begin (perspective-update "{repo_b_str}" "{file_b_str}") (perspective-open "{repo_b_str}"))"#
            ),
            cx,
        );
    });
    settle(&ed, cx);

    // 1. Switch back to Tab Group 1 (repo_a) and split to create a terminal:
    //    must start in repo_a, NOT repo_b.
    ed.update(cx, |e, cx| {
        e.switch_workspace_tab(ws1_id, cx);
        let pane = e.selected_pane;
        e.pane_header_split(pane, SplitAxis::Horizontal, cx);
    });
    settle(&ed, cx);
    let tid1 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("tab group 1 terminal");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(repo_a.as_ref()),
            "splitting in tab group 1 must start in repo_a, not tab group 2's perspective"
        );
        tid
    });

    // 2. cd that terminal into repo_a/crates/sub, then split via
    //    `split_window_with_terminal`: must preserve exact terminal CWD
    //    (`repo_a/crates/sub`), not jump back up to repo_a or repo_b.
    let sub_dir = repo_a.join("crates/sub");
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            tid1,
            TermEvent::WorkingDirectory(sub_dir.to_string_lossy().into_owned()),
            cx,
        );
        e.split_window_with_terminal(SplitAxis::Vertical, cx);
    });
    settle(&ed, cx);
    let tid2 = ed.read_with(cx, |e, _| {
        let tid = e.active_terminal_id().expect("split terminal from subdir");
        assert_ne!(tid, tid1);
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(sub_dir.as_path()),
            "splitting a terminal must preserve its exact live subdirectory CWD"
        );
        tid
    });

    // 3. Split a fileless `[No Name]` pane inside Tab Group 1 (which still has
    //    `lib.rs` in pane 0): must inherit Tab Group 1's directory (`repo_a`)
    //    from its sibling primary pane rather than `process_cwd` or `repo_b`.
    ed.update(cx, |e, cx| {
        let pane = e.selected_pane;
        e.pane_header_split_with_action(
            pane,
            SplitAxis::Horizontal,
            titlebar_menu::NewBufferMenuAction::NewEmptyBuffer,
            cx,
        );
        let empty_pane = e.selected_pane;
        e.pane_header_split(empty_pane, SplitAxis::Vertical, cx);
    });
    settle(&ed, cx);
    let tid3 = ed.read_with(cx, |e, _| {
        let tid = e
            .active_terminal_id()
            .expect("terminal split from sibling [No Name] pane");
        assert_ne!(tid, tid1);
        assert_ne!(tid, tid2);
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(repo_a.as_ref()),
            "splitting a fileless pane inside a tab group should inherit the tab group's lead directory"
        );
        tid
    });

    // 4. Title-bar `+` hold-click `TermProgram` in a new workspace tab starts
    //    in `$HOME` (matching `+` -> Terminal), not Tab Group 1's directory or
    //    sticky perspective.
    ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(
            titlebar_menu::NewBufferMenuAction::TermProgram("/bin/sh".into()),
            cx,
        );
    });
    settle(&ed, cx);
    let tid4 = ed.read_with(cx, |e, _| {
        let tid = e
            .active_terminal_id()
            .expect("new workspace tab TermProgram terminal");
        assert_eq!(
            e.terminals[&tid].cwd.as_deref(),
            Some(expected_home.as_path()),
            "title-bar '+' TermProgram must start in $HOME, not previous tab group or perspective"
        );
        tid
    });

    // Clean up spawned terminals.
    ed.update(cx, |e, cx| {
        for tid in [tid4, tid3, tid2, tid1] {
            e.on_terminal_event(tid, TermEvent::Exit, cx);
        }
    });
    settle(&ed, cx);
}

#[gpui::test]
fn magit_status_opens_in_split_panel_and_restores_layout_on_quit(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    let repo = TempDir::new("magit-panel-e2e");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.as_ref())
            .args(args)
            .output()
            .expect("git invocation");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    let file = repo.write_file("hello.rs", "fn main() {}\n");
    git(&["add", "hello.rs"]);
    git(&["commit", "-qm", "init"]);

    // Open the repo file in a single-pane tab group.
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "hello.rs".into(),
            Some(file.clone()),
            "fn main() {}\n",
        ));
        e.after_activation(true, cx);
    });
    settle(&ed, cx);
    let orig_pane = ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 1);
        assert_eq!(e.active.name, "hello.rs");
        e.selected_pane
    });

    // Default `magit-display-mode` ("split-right") opens `*magit*` in a new
    // panel beside `hello.rs` within the same tab group.
    ed.update(cx, |e, cx| e.run_script_blocking("(magit-status)", cx));
    settle(&ed, cx);
    let magit_pane = ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 2, "magit should open in a new split panel");
        assert_eq!(
            e.active.name, "*magit*",
            "new magit panel should be focused"
        );
        assert_ne!(e.selected_pane, orig_pane);
        assert!(
            e.panes
                .iter()
                .any(|p| p.id == orig_pane && p.buffer == "hello.rs"),
            "original buffer stays visible in its pane"
        );
        e.selected_pane
    });

    // Focus back on `hello.rs` and run `magit-status` again: reuses and focuses
    // the existing `*magit*` panel instead of creating a 3rd split.
    ed.update(cx, |e, cx| {
        e.select_pane(orig_pane, cx);
        e.after_activation(true, cx);
    });
    settle(&ed, cx);
    ed.update(cx, |e, cx| e.run_script_blocking("(magit-status)", cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 2, "must reuse existing *magit* panel");
        assert_eq!(e.selected_pane, magit_pane);
        assert_eq!(e.active.name, "*magit*");
    });

    // Pressing `q` (`magit-quit`) kills `*magit*` and closes the split panel it
    // created, restoring the original single-pane layout.
    ed.update(cx, |e, cx| e.run_script_blocking("(magit-quit)", cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 1, "magit-quit should close the split panel");
        assert_eq!(e.active.name, "hello.rs");
    });

    // With `magit-display-mode` set to `"same-window"`, `*magit*` opens over the
    // current buffer without splitting and `q` restores `hello.rs`.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(r#"(set-option "magit-display-mode" "same-window")"#, cx);
    });
    settle(&ed, cx);
    ed.update(cx, |e, cx| e.run_script_blocking("(magit-status)", cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 1, "same-window must not split");
        assert_eq!(e.active.name, "*magit*");
    });
    ed.update(cx, |e, cx| e.run_script_blocking("(magit-quit)", cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.panes.len(), 1);
        assert_eq!(e.active.name, "hello.rs");
    });
}
