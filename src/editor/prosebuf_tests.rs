//! Prose / Writer buffers end to end: a real `Editor` on GPUI's headless test
//! platform with the bundled Scheme (`scheme/prose.scm`). Exercises entering
//! prose mode, toggling raw Markdown (`C-c C-t`) while preserving edits &
//! view preferences, Emacs/Evil typing & saving, focus/lens/typewriter/outline
//! toggles, heading jumps, Scheme primitives, and `M-x prose-demo`.

use gpui::{Entity, TestAppContext};

use crate::prose::{FocusMode, ProseLens};

use super::test_harness::{KeyStyle, TempFile, boot_startup, headless_settle, parse_keystroke};
use super::*;

fn setup(
    cx: &mut TestAppContext,
    name: &str,
    text: &str,
    mode: &str,
) -> (Entity<Editor>, TempFile) {
    test_context(cx);
    let file = TempFile::new("prose", name, text.as_bytes());
    let editor = cx.new(Editor::new);
    let style = KeyStyle::from_str(mode);
    editor.update(cx, |e, cx| boot_startup(e, style, cx));
    let p = file.to_string_lossy().into_owned();
    editor.update(cx, |e, cx| e.find_file(&p, cx));
    settle(&editor, cx);
    (editor, file)
}

fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 6);
}

fn keys(editor: &Entity<Editor>, cx: &mut TestAppContext, seq: &str) {
    for k in seq.split(' ').filter(|k| !k.is_empty()) {
        editor.update(cx, |e, cx| {
            let ks = parse_keystroke(k);
            e.dispatch_keystroke(&ks, cx);
        });
        settle(editor, cx);
    }
}

const SAMPLE_POST: &str = "\
---
title: Quiet Tools
date: 2026-12-29
draft: true
tags: [writing, rust]
---

# First Section

A quiet paragraph with **bold** and *italic* words[^1].

## Second Section

\"Hello there,\" she said. It was very luminous and luminous.

[^1]: Margin footnote text.
";

#[gpui::test]
fn markdown_toggles_into_prose_mode_and_back_preserving_settings(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "post.md", SAMPLE_POST, "emacs");
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_none());
        assert_eq!(e.active.modes.major(), "markdown");
    });

    // C-c C-t enters prose mode from Markdown; pane header toggle icon is supported both ways.
    assert!(ed.read_with(cx, |e, _| e.doc_supports_prose_toggle(&e.active)));
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_ref().expect("in prose mode");
        assert_eq!(e.active.modes.major(), "prose-mode");
        assert!(
            p.view.show_toolbar,
            "ghost formatting toolbar should be on by default"
        );
        assert!(e.doc_supports_prose_toggle(&e.active));
    });

    // Clicking the pane header toggle icon flips out of Writer mode and back in.
    ed.update(cx, |e, cx| {
        let pane = e.selected_pane;
        e.pane_header_toggle_prose(pane, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_none());
        assert!(e.doc_supports_prose_toggle(&e.active));
    });
    ed.update(cx, |e, cx| {
        let pane = e.selected_pane;
        e.pane_header_toggle_prose(pane, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_some());
    });

    // C-c C-b toggles the ghost top formatting toolbar off and back on.
    keys(&ed, cx, "ctrl-c ctrl-b");
    ed.read_with(cx, |e, _| {
        assert!(!e.active.prose.as_ref().unwrap().view.show_toolbar);
    });
    keys(&ed, cx, "ctrl-c ctrl-b");
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.as_ref().unwrap().view.show_toolbar);
    });

    // Customize view settings: Focus -> Sentence, Lens -> Dialogue, Typewriter -> true, Book indent -> true.
    keys(
        &ed,
        cx,
        "ctrl-c ctrl-f ctrl-c ctrl-l ctrl-c ctrl-z ctrl-c ctrl-i",
    );
    ed.read_with(cx, |e, _| {
        let v = &e.active.prose.as_ref().unwrap().view;
        assert_eq!(v.focus, FocusMode::Sentence);
        assert_eq!(v.lens, ProseLens::Dialogue);
        assert!(v.typewriter);
        assert!(v.book_indent);
    });

    // C-c C-t returns to raw Markdown; text and edits stay intact.
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_none());
        assert_eq!(e.active.modes.major(), "markdown");
        assert_eq!(e.active.buffer.full_text(), SAMPLE_POST);
    });

    // C-c C-t back into prose mode restores stashed view settings!
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.read_with(cx, |e, _| {
        let v = &e.active.prose.as_ref().unwrap().view;
        assert_eq!(v.focus, FocusMode::Sentence);
        assert_eq!(v.lens, ProseLens::Dialogue);
        assert!(v.typewriter);
        assert!(v.book_indent);
    });
}

#[gpui::test]
fn editing_and_saving_in_prose_mode_writes_clean_markdown(cx: &mut TestAppContext) {
    let (ed, file) = setup(
        cx,
        "chapter.md",
        "# Chapter One\n\nOnce upon a time.\n",
        "emacs",
    );
    keys(&ed, cx, "ctrl-c ctrl-t");

    ed.update(cx, |e, cx| {
        let end = e.active.buffer.len();
        e.goto(end, cx);
        e.type_text(None, "And then it rained.", cx);
    });
    settle(&ed, cx);

    // Save with C-x C-s.
    keys(&ed, cx, "ctrl-x ctrl-s");
    let on_disk = std::fs::read_to_string(file.as_path()).expect("read saved file");
    assert_eq!(
        on_disk,
        "# Chapter One\n\nOnce upon a time.\nAnd then it rained."
    );
    ed.read_with(cx, |e, _| assert!(!e.active.modified));
}

#[gpui::test]
fn heading_navigation_and_scheme_primitives_work(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "story.md", SAMPLE_POST, "emacs");
    keys(&ed, cx, "ctrl-c ctrl-t");

    // Jump to first and second headings using C-c ].
    keys(&ed, cx, "ctrl-c ]");
    let first_pos = ed.read_with(cx, |e, _| e.point());
    let first_line = ed.read_with(cx, |e, _| {
        e.active
            .buffer
            .line(e.active.buffer.line_index_at_byte(first_pos))
            .1
    });
    assert_eq!(first_line, "# First Section");

    keys(&ed, cx, "ctrl-c ]");
    let second_pos = ed.read_with(cx, |e, _| e.point());
    let second_line = ed.read_with(cx, |e, _| {
        e.active
            .buffer
            .line(e.active.buffer.line_index_at_byte(second_pos))
            .1
    });
    assert_eq!(second_line, "## Second Section");

    keys(&ed, cx, "ctrl-c [");
    assert_eq!(ed.read_with(cx, |e, _| e.point()), first_pos);

    // Exercise Scheme reads & setters.
    ed.update(cx, |e, cx| {
        e.run_script(
            "(begin
               (prose-set-word-goal 600)
               (prose-set-focus \"paragraph\")
               (prose-set-lens \"rhythm\")
               (prose-set-font-size 19))",
            cx,
        );
    });
    settle(&ed, cx);

    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_ref().unwrap();
        assert_eq!(p.view.word_goal, 600);
        assert_eq!(p.view.focus, FocusMode::Paragraph);
        assert_eq!(p.view.lens, ProseLens::Rhythm);
        assert!((p.view.font_size.unwrap() - 19.0).abs() < 0.01);
        assert_eq!(p.parsed.headings.len(), 2);
        assert!(p.stats.words > 15);
    });

    // Invalid focus / lens names leave the active setting unchanged and echo a helpful message.
    ed.update(cx, |e, cx| {
        e.run_script("(prose-set-focus \"bogus\")", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active.prose.as_ref().unwrap().view.focus,
            FocusMode::Paragraph
        );
        assert!(
            e.messages.iter().any(|m| m.contains("Unknown focus mode")),
            "expected unknown focus mode message, got {:?}",
            e.messages.iter().collect::<Vec<_>>()
        );
    });

    ed.update(cx, |e, cx| {
        e.run_script("(prose-set-lens \"adverbs\")", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active.prose.as_ref().unwrap().view.lens,
            ProseLens::Rhythm
        );
        assert!(
            e.messages.iter().any(|m| m.contains("Unknown prose lens")),
            "expected unknown prose lens message, got {:?}",
            e.messages.iter().collect::<Vec<_>>()
        );
    });
}

#[gpui::test]
fn prose_demo_opens_populated_showcase_buffer(cx: &mut TestAppContext) {
    test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));
    // Pin a no-op spell backend so auto-enable runs deterministically on every
    // OS (including Linux CI runners without aspell).
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(set! *spell-backend* 'test)", cx);
    });
    ed.update(cx, |e, cx| e.run_script("(prose-demo)", cx));
    settle(&ed, cx);

    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*Prose Demo*");
        let p = e.active.prose.as_ref().expect("demo is in prose mode");
        assert_eq!(p.view.word_goal, 400);
        assert!(p.parsed.headings.len() >= 3);
        assert!(p.parsed.footnotes.contains_key("1"));
        assert!(p.parsed.footnotes.contains_key("2"));
        assert!(p.stats.words > 150);
        assert!(
            e.active.modes.minor("spell-mode"),
            "spell-mode should auto-enable in prose-mode"
        );
    });
}

#[gpui::test]
fn prose_element_paints_cleanly_in_gpui_window(cx: &mut TestAppContext) {
    test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
    let handle = vcx.window_handle();
    vcx.simulate_window_resize(handle, gpui::size(px(1280.), px(800.)));
    ed.update(vcx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));
    ed.update(vcx, |e, cx| e.run_script_blocking("(prose-demo)", cx));
    vcx.run_until_parked();

    // Trigger full GPUI layout + prepaint + paint pass (catches lifecycle asserts
    // such as calling `insert_hitbox` outside `prepaint`).
    vcx.refresh().expect("initial prose paint");
    vcx.run_until_parked();

    // Also paint across every focus mode and craft lens.
    for _ in 0..4 {
        ed.update(vcx, |e, cx| {
            e.dispatch_keystroke(&parse_keystroke("ctrl-c"), cx);
            e.dispatch_keystroke(&parse_keystroke("ctrl-f"), cx);
            e.dispatch_keystroke(&parse_keystroke("ctrl-c"), cx);
            e.dispatch_keystroke(&parse_keystroke("ctrl-l"), cx);
        });
        vcx.refresh().expect("prose lens/focus repaint");
        vcx.run_until_parked();
    }

    ed.read_with(vcx, |e, _| {
        let geom = e
            .prose_geom
            .get(&e.selected_pane)
            .expect("ProseElement populated pane geometry");
        assert!(!geom.lines.is_empty());
        assert!(!geom.targets.is_empty());
        assert!(geom.toolbar_bounds.is_some());
        assert!(geom.content_height > 0.0);
    });
}

#[gpui::test]
fn formatting_commands_toggle_headings_inline_and_blocks(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "draft.md", "Hello world", "emacs");
    keys(&ed, cx, "ctrl-c ctrl-t");

    // Heading H2 toggle on and off.
    keys(&ed, cx, "ctrl-c 2");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "## Hello world"
    );
    keys(&ed, cx, "ctrl-c 2");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello world"
    );

    // Bullet -> Task -> off.
    keys(&ed, cx, "ctrl-c u");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "- Hello world"
    );
    keys(&ed, cx, "ctrl-c x");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "- [ ] Hello world"
    );
    keys(&ed, cx, "ctrl-c x");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello world"
    );

    // Select "world" and toggle bold on, then off.
    ed.update(cx, |e, cx| {
        e.active.selected_range = 6..11;
        e.active.selection_reversed = false;
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FormatBold),
            cx,
        );
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello **world**"
    );
    ed.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FormatBold),
            cx,
        );
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello world"
    );

    // Smart Backspace at start of a heading removes the hidden `# ` prefix in one press.
    keys(&ed, cx, "ctrl-c 1");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "# Hello world"
    );
    ed.update(cx, |e, cx| {
        e.move_to(2, cx);
        e.apply_command(EditorCommand::DeleteBackwardChar, cx);
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello world"
    );
}

#[gpui::test]
fn startup_buffer_prose_and_titlebar_menu_open_prose_tab(cx: &mut TestAppContext) {
    test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));

    // Set `startup-buffer` to "prose" and open a new workspace tab (+ button).
    cx.update(|cx| {
        cx.global_mut::<crate::settings::Settings>().set(
            "startup-buffer".into(),
            crate::settings::OptionValue::Str("prose".into()),
        );
    });
    ed.update(cx, |e, cx| e.new_workspace_tab(cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            e.active.prose.is_some(),
            "new tab should open in prose-mode"
        );
        assert_eq!(e.active.modes.major(), "prose-mode");
        assert_eq!(e.active.name, "untitled.md");
    });

    // Also test choosing "Prose Writer" directly from the titlebar `+` menu.
    ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(titlebar_menu::NewBufferMenuAction::NewProseBuffer, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_some());
        assert_eq!(e.active.name, "untitled<2>.md");
    });
}

#[gpui::test]
fn prose_honors_global_font_size_and_per_buffer_text_scaling(cx: &mut TestAppContext) {
    test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
    let handle = vcx.window_handle();
    vcx.simulate_window_resize(handle, gpui::size(px(1000.), px(700.)));
    ed.update(vcx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));
    ed.update(vcx, |e, cx| {
        e.prose_open_buffer("essay.md".into(), "A simple paragraph of prose.".into(), cx);
    });
    vcx.refresh().expect("paint at default font size");
    vcx.run_until_parked();

    let lh_initial = ed.read_with(vcx, |e, _| {
        f32::from(e.prose_geom[&e.selected_pane].lines[0].line_height)
    });

    // Global font-size increase (`(set-option "font-size" 24)` / Settings / Cmd+=).
    ed.update(vcx, |e, cx| {
        e.run_script_blocking(r#"(set-option "font-size" 24)"#, cx);
    });
    vcx.refresh().expect("paint at 24px global font size");
    vcx.run_until_parked();

    let lh_larger = ed.read_with(vcx, |e, _| {
        f32::from(e.prose_geom[&e.selected_pane].lines[0].line_height)
    });
    assert!(
        lh_larger > lh_initial * 1.4,
        "prose line height should grow with global font-size ({lh_initial} -> {lh_larger})"
    );

    // Per-buffer text-scale (`C-x C-+` / `prose-font-larger`).
    ed.update(vcx, |e, cx| {
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FontLarger),
            cx,
        );
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FontLarger),
            cx,
        );
    });
    vcx.refresh().expect("paint after per-buffer zoom");
    vcx.run_until_parked();

    let lh_zoomed = ed.read_with(vcx, |e, _| {
        f32::from(e.prose_geom[&e.selected_pane].lines[0].line_height)
    });
    assert!(
        lh_zoomed > lh_larger,
        "prose line height should grow with per-buffer text scaling ({lh_larger} -> {lh_zoomed})"
    );
}

#[gpui::test]
fn multiplexer_syncs_prose_mode_between_host_and_client(cx: &mut TestAppContext) {
    use crate::multiplexer::protocol::{BufferKind, BufferSummary, ServerMsg, TextMeta};

    test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));

    let summary = BufferSummary {
        buf_id: 42,
        name: "post.md".into(),
        path: Some("/tmp/post.md".into()),
        kind: BufferKind::Text,
        major_mode: "prose-mode".into(),
        special_mode: None,
        modified: false,
        read_only: false,
        rev: 1,
        size_hint: 15,
        command_running: false,
        has_unread: false,
    };

    // Simulate a remote proxy doc created from a host buffer in prose-mode.
    ed.update(cx, |e, cx| {
        let mut doc = make_document("host:post.md".into(), None, "# Remote Prose\n");
        doc.remote = Some(Box::new(multiplexer_client::RemoteDocHandle {
            host_alias: "host".into(),
            remote_buf_id: summary.buf_id,
            remote_name: summary.name.clone(),
            kind: BufferKind::Text,
            rev: 1,
            inflight: None,
            pending: Vec::new(),
            remote_peers: Vec::new(),
            disconnected: false,
            suppress_send: false,
            last_sent_scroll: None,
        }));
        e.switch_to_doc(doc);
        e.handle_remote_server_msg(
            "host",
            ServerMsg::TextSnapshot {
                buf_id: 42,
                rev: 1,
                text: "# Remote Prose\n\nHello from host.".into(),
                meta: Box::new(TextMeta {
                    name: "post.md".into(),
                    path: Some("/tmp/post.md".into()),
                    major_mode: "prose-mode".into(),
                    special_mode: None,
                    modified: false,
                    read_only: false,
                    ..Default::default()
                }),
                decorations: Box::default(),
            },
            cx,
        );
    });

    ed.read_with(cx, |e, _| {
        assert!(
            e.active.prose.is_some(),
            "remote TextSnapshot with major_mode=prose-mode should attach ProseDoc"
        );
        assert_eq!(e.active.modes.major(), "prose-mode");
        assert_eq!(e.active.prose.as_ref().unwrap().stats.words, 5);
    });

    // When the host flips back to raw Markdown, BufferUpdated detaches ProseDoc.
    let mut raw_summary = summary.clone();
    raw_summary.major_mode = "markdown".into();
    ed.update(cx, |e, cx| {
        e.handle_remote_server_msg(
            "host",
            ServerMsg::BufferUpdated {
                summary: raw_summary,
            },
            cx,
        );
    });
    ed.read_with(cx, |e, _| {
        assert!(
            e.active.prose.is_none(),
            "BufferUpdated with major_mode=markdown should switch client back to raw Markdown"
        );
        assert_eq!(e.active.modes.major(), "markdown");
    });
}

#[gpui::test]
fn prose_find_file_opens_disk_file_without_converting_previous_buffer(cx: &mut TestAppContext) {
    test_context(cx);
    let file = TempFile::new("prose-open", "essay.md", b"# Essay\n\nBody text.\n");
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));

    let prev_name = ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_none());
        e.active.name.clone()
    });

    let p = file.to_string_lossy().into_owned();
    ed.update(cx, |e, cx| e.prose_find_file(&p, cx));
    settle(&ed, cx);

    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "essay.md");
        assert!(
            e.active.prose.is_some(),
            "opened file should be in prose-mode"
        );
        assert_eq!(e.active.modes.major(), "prose-mode");
        let prev = e.doc(&prev_name).expect("previous buffer still exists");
        assert!(
            prev.prose.is_none(),
            "previous buffer ({prev_name}) must not be converted to prose-mode"
        );
    });
}

#[gpui::test]
fn prose_toggle_view_from_fundamental_avoids_duplicate_mode_and_roundtrips(
    cx: &mut TestAppContext,
) {
    test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        boot_startup(e, KeyStyle::Emacs, cx);
        let doc = make_document("*notes*".into(), None, "# Notes\n\nHello.\n");
        e.switch_to_doc(doc);
        e.after_activation(true, cx);
    });
    settle(&ed, cx);

    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.modes.names(), vec!["fundamental"]);
    });

    // Enter writer-mode, then toggle out with C-c C-t.
    ed.update(cx, |e, cx| e.prose_enter(cx));
    settle(&ed, cx);
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.read_with(cx, |e, _| {
        assert!(e.active.prose.is_none());
        assert_eq!(e.active.modes.major(), "fundamental");
        let fund_count = e
            .active
            .modes
            .names()
            .into_iter()
            .filter(|&n| n == "fundamental")
            .count();
        assert_eq!(
            fund_count,
            1,
            "mode stack must not contain duplicate fundamental entries: {:?}",
            e.active.modes.names()
        );
    });

    // Pressing C-c C-t again toggles cleanly back into prose-mode (not `term`).
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*notes*");
        assert!(e.active.prose.is_some());
        assert_eq!(e.active.modes.major(), "prose-mode");
        assert!(!e.active.modes.minor("prose-text-mode"));
    });
}

#[gpui::test]
fn prose_beginning_of_line_and_left_arrow_respect_concealed_prefixes(cx: &mut TestAppContext) {
    let (ed, _f) = setup(
        cx,
        "motion.md",
        "# Top Heading\n\n- Bullet item\n> Quote line\n",
        "emacs",
    );
    keys(&ed, cx, "ctrl-c ctrl-t");

    // C-a on line 0 heading lands after `# `, not at byte 0.
    ed.update(cx, |e, cx| e.goto(6, cx));
    keys(&ed, cx, "ctrl-a");
    assert_eq!(ed.read_with(cx, |e, _| e.point()), 2);

    // Pressing <left> at start of line-0 heading stays at byte 2 (never before `# `).
    keys(&ed, cx, "left");
    assert_eq!(ed.read_with(cx, |e, _| e.point()), 2);

    // C-a on bullet item lands after `- `.
    ed.update(cx, |e, cx| e.goto(20, cx));
    keys(&ed, cx, "ctrl-a");
    let bullet_line_start = ed.read_with(cx, |e, _| e.active.buffer.line_range(2).start);
    assert_eq!(ed.read_with(cx, |e, _| e.point()), bullet_line_start + 2);
}

#[gpui::test]
fn prose_code_block_navigation_skips_fences_and_smart_backspace_clears_empty_block(
    cx: &mut TestAppContext,
) {
    let (ed, _f) = setup(
        cx,
        "code.md",
        "Before\n\n```rust\nlet x = 1;\n```\n\nAfter\n",
        "emacs",
    );
    keys(&ed, cx, "ctrl-c ctrl-t");

    // From start of `let x = 1;` (byte 16), <left> skips hidden ` ```rust ` fence.
    ed.update(cx, |e, cx| e.goto(16, cx));
    keys(&ed, cx, "left");
    let after_left = ed.read_with(cx, |e, _| {
        let p = e.point();
        e.active
            .buffer
            .line(e.active.buffer.line_index_at_byte(p))
            .1
    });
    assert_ne!(after_left, "```rust");

    // From end of `let x = 1;` (byte 26), <right> skips hidden closing ` ``` ` fence.
    ed.update(cx, |e, cx| e.goto(26, cx));
    keys(&ed, cx, "right");
    let after_right = ed.read_with(cx, |e, _| {
        let p = e.point();
        e.active
            .buffer
            .line(e.active.buffer.line_index_at_byte(p))
            .1
    });
    assert_ne!(after_right, "```");

    // Insert empty code block and press Backspace: removes whole empty code block.
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("*empty-code*".into(), String::new(), cx);
    });
    settle(&ed, cx);
    keys(&ed, cx, "ctrl-c f");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "```\n\n```"
    );
    ed.update(cx, |e, cx| {
        e.apply_command(EditorCommand::DeleteBackwardChar, cx);
    });
    settle(&ed, cx);
    assert_eq!(ed.read_with(cx, |e, _| e.active.buffer.full_text()), "");
}

#[gpui::test]
fn prose_toggle_inline_handles_bold_italic_nesting_and_cursor_inside_span(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "fmt.md", "Hello **bold** world", "emacs");
    keys(&ed, cx, "ctrl-c ctrl-t");

    // Select `bold` inside `**bold**` and toggle Italic -> `***bold***` (not `*bold*`).
    ed.update(cx, |e, cx| {
        e.active.selected_range = 8..12;
        e.active.selection_reversed = false;
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FormatItalic),
            cx,
        );
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello ***bold*** world"
    );

    // Toggle Italic again -> unwraps back to `**bold**`.
    ed.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FormatItalic),
            cx,
        );
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Hello **bold** world"
    );

    // Cursor inside `**bo|ld**`: pressing C-c b unwraps cleanly to `Hello bo|ld world`.
    ed.update(cx, |e, cx| e.move_to(10, cx));
    keys(&ed, cx, "ctrl-c b");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.buffer.full_text(), "Hello bold world");
        assert_eq!(e.point(), 8);
    });
}

#[gpui::test]
fn prose_indented_list_toggle_and_smart_backspace(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "list.md", "  - Indented item\n", "emacs");
    keys(&ed, cx, "ctrl-c ctrl-t");

    // Swapping bullet -> task preserves indentation.
    ed.update(cx, |e, cx| e.move_to(6, cx));
    keys(&ed, cx, "ctrl-c x");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "  - [ ] Indented item\n"
    );

    // Toggling task off clears the indented prefix cleanly.
    keys(&ed, cx, "ctrl-c x");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Indented item\n"
    );

    // Smart Backspace right after `  - ` removes the entire hidden prefix.
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("*ind-bs*".into(), "  - Indented\n".into(), cx);
        e.move_to(4, cx);
        e.apply_command(EditorCommand::DeleteBackwardChar, cx);
    });
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "Indented\n"
    );
}

#[gpui::test]
fn prose_footnote_avoids_collision_triple_newline_and_undoes_atomically(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "fn.md", "First[^1] and second\n", "emacs");
    keys(&ed, cx, "ctrl-c ctrl-t");

    // Cursor before trailing newline; `[^1]` is already referenced (even without def).
    ed.update(cx, |e, cx| e.move_to(20, cx));
    keys(&ed, cx, "ctrl-c n");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "First[^1] and second[^2]\n\n[^2]: "
    );

    // Single undo reverts both the inline reference and bottom definition.
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::Undo, cx));
    settle(&ed, cx);
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "First[^1] and second\n"
    );
}

#[gpui::test]
fn prose_font_size_primitive_reports_positive_effective_size(cx: &mut TestAppContext) {
    test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        boot_startup(e, KeyStyle::Emacs, cx);
        e.prose_open_buffer("*fs*".into(), "Hello".into(), cx);
    });
    settle(&ed, cx);

    let initial = ed.update(cx, |e, _| {
        e.publish_point();
        let (_, val, err) = e.script.action_handle().eval_sync("(prose-font-size)");
        assert!(err.is_none(), "unexpected error: {err:?}");
        val.unwrap().parse::<f32>().unwrap()
    });
    assert!(
        initial > 0.0,
        "expected positive default font size, got {initial}"
    );

    ed.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::FontLarger),
            cx,
        );
    });
    settle(&ed, cx);

    let larger = ed.update(cx, |e, _| {
        e.publish_point();
        let (_, val, err) = e.script.action_handle().eval_sync("(prose-font-size)");
        assert!(err.is_none(), "unexpected error: {err:?}");
        val.unwrap().parse::<f32>().unwrap()
    });
    assert!(
        larger > initial,
        "expected prose-font-size to increase after prose-font-larger ({initial} -> {larger})"
    );
}

#[gpui::test]
fn prose_drop_image_inserts_relative_markdown_renders_and_reveals_on_cursor(
    cx: &mut TestAppContext,
) {
    test_context(cx);
    let tmp = std::env::temp_dir().join(format!("macros-prose-drop-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let img_dir = tmp.join("images");
    std::fs::create_dir_all(&img_dir).unwrap();

    let md_path = tmp.join("post.md");
    std::fs::write(&md_path, "# Draft\n\nOpening paragraph.\n").unwrap();

    // Write two real PNGs: one plain, one portrait with spaces in the filename.
    let plain_png = img_dir.join("diagram.png");
    image::RgbaImage::from_pixel(64, 32, image::Rgba([40, 120, 220, 255]))
        .save_with_format(&plain_png, image::ImageFormat::Png)
        .unwrap();
    let spaced_png = img_dir.join("Screenshot 2026-12-28.png");
    image::RgbaImage::from_pixel(200, 800, image::Rgba([220, 100, 40, 255]))
        .save_with_format(&spaced_png, image::ImageFormat::Png)
        .unwrap();
    let sibling_md = tmp.join("other.md");
    std::fs::write(&sibling_md, "# Other\n").unwrap();

    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
    let handle = vcx.window_handle();
    vcx.simulate_window_resize(handle, gpui::size(px(1100.), px(760.)));
    ed.update(vcx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));
    let md_str = md_path.to_string_lossy().into_owned();
    ed.update(vcx, |e, cx| e.prose_find_file(&md_str, cx));
    vcx.run_until_parked();
    vcx.refresh().expect("initial prose paint");
    vcx.run_until_parked();

    // Move cursor to end of buffer and drop `images/diagram.png` onto the window.
    ed.update(vcx, |e, cx| {
        let end = e.active.buffer.len();
        e.goto(end, cx);
    });
    vcx.update(|window, cx| {
        ed.update(cx, |e, cx| {
            let paths = gpui::ExternalPaths(std::iter::once(plain_png.clone()).collect());
            e.on_drop_files(&paths, window, cx);
        });
    });
    vcx.run_until_parked();

    // Should stay in prose-mode (not open PNG in hex), insert relative path,
    // and place cursor inside `![|](images/diagram.png)` ready for a caption.
    ed.read_with(vcx, |e, _| {
        assert_eq!(e.active.name, "post.md");
        assert!(e.active.prose.is_some());
        assert_eq!(
            e.active.buffer.full_text(),
            "# Draft\n\nOpening paragraph.\n\n![](images/diagram.png)"
        );
        let p = e.point();
        let before = e.active.buffer.slice_to_string((p - 2)..p);
        let after = e.active.buffer.slice_to_string(p..(p + 2));
        assert_eq!(before, "![");
        assert_eq!(after, "](");
    });

    // Type a caption right where the drop left the cursor!
    ed.update(vcx, |e, cx| e.type_text(None, "System diagram", cx));
    vcx.refresh().expect("paint active image line");
    vcx.run_until_parked();
    vcx.refresh().expect("paint decoded image");
    vcx.run_until_parked();

    ed.read_with(vcx, |e, _| {
        assert_eq!(
            e.active.buffer.full_text(),
            "# Draft\n\nOpening paragraph.\n\n![System diagram](images/diagram.png)"
        );
        let resolved =
            crate::prose::image::resolve_image_path(e.active.path.as_deref(), "images/diagram.png")
                .unwrap();
        assert!(
            e.image_cache.contains_key(&resolved),
            "dropped relative image should decode into image_cache"
        );
        // Active image line must have NO concealment holes so syntax is editable.
        let geom = &e.prose_geom[&e.selected_pane];
        let img_hit = geom
            .lines
            .iter()
            .find(|l| e.point() >= l.range.start && e.point() <= l.range.end)
            .expect("image line hit");
        assert!(
            img_hit.holes.is_empty(),
            "active image line should reveal raw markdown syntax"
        );
    });

    // Move cursor back to line 0: image line collapses into clean typeset view.
    ed.update(vcx, |e, cx| e.move_to(2, cx));
    vcx.refresh().expect("paint collapsed image");
    vcx.run_until_parked();
    ed.read_with(vcx, |e, _| {
        let geom = &e.prose_geom[&e.selected_pane];
        let img_line_range = e.active.buffer.line_range(4);
        let img_hit = geom
            .lines
            .iter()
            .find(|l| l.range == img_line_range)
            .expect("collapsed image line hit");
        assert!(
            !img_hit.holes.is_empty(),
            "inactive image line should conceal raw markdown syntax"
        );
    });

    // Drop a spaced portrait image via `prose_drop_images`: wrapped in `<...>`
    // and decoded into `image_cache`.
    ed.update(vcx, |e, cx| {
        let end = e.active.buffer.len();
        e.goto(end, cx);
        e.prose_drop_images(&[&spaced_png], None, cx);
    });
    vcx.refresh().expect("paint spaced portrait image");
    vcx.run_until_parked();
    vcx.refresh().expect("paint decoded spaced portrait image");
    vcx.run_until_parked();

    ed.read_with(vcx, |e, _| {
        assert!(
            e.active
                .buffer
                .full_text()
                .contains("![](<images/Screenshot 2026-12-28.png>)"),
            "spaced image filename should use CommonMark angle brackets: {:?}",
            e.active.buffer.full_text()
        );
        let resolved = crate::prose::image::resolve_image_path(
            e.active.path.as_deref(),
            "images/Screenshot 2026-12-28.png",
        )
        .unwrap();
        assert!(e.image_cache.contains_key(&resolved));
    });

    // Dropping a non-image file (`.md`) on a prose pane still visits it normally.
    vcx.update(|window, cx| {
        ed.update(cx, |e, cx| {
            let paths = gpui::ExternalPaths(std::iter::once(sibling_md.clone()).collect());
            e.on_drop_files(&paths, window, cx);
        });
    });
    vcx.run_until_parked();
    ed.read_with(vcx, |e, _| {
        assert_eq!(e.active.name, "other.md");
    });

    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn prose_drop_multiple_images_insert_cmd_and_corrupt_image_handling(cx: &mut TestAppContext) {
    test_context(cx);
    let tmp = std::env::temp_dir().join(format!("macros-prose-multi-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let md_path = tmp.join("notes.md");
    std::fs::write(&md_path, "Intro\n").unwrap();
    let a = tmp.join("a.png");
    let b = tmp.join("b.jpg");
    let broken = tmp.join("broken.png");
    std::fs::write(&a, b"not needed for drop test").unwrap();
    std::fs::write(&b, b"not needed for drop test").unwrap();
    std::fs::write(&broken, b"corrupt image bytes").unwrap();

    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
    let handle = vcx.window_handle();
    vcx.simulate_window_resize(handle, gpui::size(px(1000.), px(700.)));
    ed.update(vcx, |e, cx| boot_startup(e, KeyStyle::Emacs, cx));
    let md_str = md_path.to_string_lossy().into_owned();
    ed.update(vcx, |e, cx| e.prose_find_file(&md_str, cx));
    vcx.run_until_parked();

    // Multi-image drop inserts both blocks and undoes atomically.
    ed.update(vcx, |e, cx| {
        e.prose_drop_images(&[&a, &b], None, cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        ed.read_with(vcx, |e, _| e.active.buffer.full_text()),
        "Intro\n\n![](a.png)\n\n![](b.jpg)\n"
    );
    ed.update(vcx, |e, cx| e.apply_command(EditorCommand::Undo, cx));
    vcx.run_until_parked();
    assert_eq!(
        ed.read_with(vcx, |e, _| e.active.buffer.full_text()),
        "Intro\n"
    );

    // Scheme `(prose-insert-image-file ...)` inserts relative path cleanly.
    let broken_str = broken.to_string_lossy().replace('\\', "/");
    ed.update(vcx, |e, cx| {
        e.run_script_blocking(&format!("(prose-insert-image-file \"{broken_str}\")"), cx);
    });
    vcx.refresh().expect("paint broken image");
    vcx.run_until_parked();
    vcx.refresh().expect("repaint after failed decode");
    vcx.run_until_parked();

    ed.read_with(vcx, |e, _| {
        assert_eq!(e.active.buffer.full_text(), "Intro\n\n![](broken.png)\n");
        let resolved =
            crate::prose::image::resolve_image_path(e.active.path.as_deref(), "broken.png")
                .unwrap();
        assert!(
            e.image_failed.contains_key(&resolved),
            "corrupt image decode failure should be negative-cached"
        );
    });

    // Toolbar `ProseCmd::InsertImage` inserts `![]()` with cursor inside `()`.
    ed.update(vcx, |e, cx| {
        let end = e.active.buffer.len();
        e.goto(end, cx);
        e.apply_command(
            EditorCommand::Prose(crate::prose::cmd::ProseCmd::InsertImage),
            cx,
        );
    });
    vcx.run_until_parked();
    ed.read_with(vcx, |e, _| {
        assert_eq!(
            e.active.buffer.full_text(),
            "Intro\n\n![](broken.png)\n\n![]()"
        );
        let p = e.point();
        assert_eq!(e.active.buffer.slice_to_string((p - 1)..(p + 1)), "()");
    });

    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn prose_font_size_heading_inline_evil_visual_log_guard_and_chapter_fixes(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "notes.md", "hello\n", "emacs");

    // 1. `prose-set-font-size` and `prose-font-larger`/`smaller`/`reset` compose cleanly.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(prose-mode)", cx);
        e.run_script_blocking("(prose-set-font-size 22)", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_deref().unwrap();
        let steps = e.text_scale_steps(&e.active.name);
        assert!((p.effective_font_size(steps) - 22.0).abs() < 0.01);
    });
    keys(&ed, cx, "ctrl-c +");
    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_deref().unwrap();
        let steps = e.text_scale_steps(&e.active.name);
        assert!(
            p.effective_font_size(steps) > 22.0,
            "C-c + after prose-set-font-size 22 must grow from 22px, not shrink"
        );
    });
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(prose-set-font-size 20)", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_deref().unwrap();
        let steps = e.text_scale_steps(&e.active.name);
        assert!(
            (p.effective_font_size(steps) - 20.0).abs() < 0.01,
            "prose-set-font-size 20 should reset text_scale and apply exact 20px"
        );
    });
    keys(&ed, cx, "ctrl-c 0");
    ed.read_with(cx, |e, _| {
        let p = e.active.prose.as_deref().unwrap();
        assert_eq!(p.view.font_size, None);
        assert_eq!(e.text_scale_steps(&e.active.name), 0);
    });

    // 2. Indented ATX headings (`  # Indented`) and bare headings (`#`) toggle cleanly.
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("h.md".into(), "  # Indented\n".into(), cx);
        e.goto(6, cx);
    });
    keys(&ed, cx, "ctrl-c 2");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "## Indented\n"
    );
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("h.md".into(), "#\n".into(), cx);
        e.goto(1, cx);
    });
    keys(&ed, cx, "ctrl-c 1");
    assert_eq!(ed.read_with(cx, |e, _| e.active.buffer.full_text()), "\n");

    // 3. Underscore emphasis selection unwrap (`_hello_`, `__hello__`) and `***hello|***` exit.
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("u.md".into(), "_hello_\n".into(), cx);
        e.active.selected_range = 1..6;
        e.active.selection_reversed = false;
    });
    keys(&ed, cx, "ctrl-c i");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "hello\n"
    );
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("u.md".into(), "__hello__\n".into(), cx);
        e.active.selected_range = 2..7;
        e.active.selection_reversed = false;
    });
    keys(&ed, cx, "ctrl-c b");
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "hello\n"
    );
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("u.md".into(), "***hello*** after\n".into(), cx);
        e.goto(8, cx);
    });
    keys(&ed, cx, "ctrl-c b");
    assert_eq!(
        ed.read_with(cx, |e, _| e.point()),
        11,
        "C-c b at ***hello|*** must exit past all closing asterisks"
    );

    // 4. `prose-mode` refuses internal log buffers (`*Messages*`).
    ed.update(cx, |e, cx| {
        e.echo("seed log", cx);
        e.switch_to_buffer("*Messages*", cx);
        e.run_script_blocking("(prose-mode)", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*Messages*");
        assert!(
            e.active.prose.is_none(),
            "*Messages* must not enter prose-mode"
        );
    });

    // 5. `prose--create-chapter` keeps book-indent enabled when invoked twice.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(r#"(prose--create-chapter "Ch1")"#, cx);
        e.run_script_blocking(r#"(prose--create-chapter "Ch1")"#, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            e.active.prose.as_deref().unwrap().view.book_indent,
            "second prose--create-chapter must keep book-indent enabled"
        );
    });

    // 6. `prose-editorial-note` (`C-c ;`) does not mutate or move cursor in read-only buffers.
    ed.update(cx, |e, cx| {
        e.prose_open_buffer("ro.md".into(), "Read only.\n".into(), cx);
        e.goto(0, cx);
        e.active.read_only = true;
    });
    keys(&ed, cx, "ctrl-c ;");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.buffer.full_text(), "Read only.\n");
        assert_eq!(e.point(), 0);
    });

    // 7. Evil Visual inclusive selection (`v l l`) wraps all 3 chars of `One` (not `On`).
    let (evil_ed, _ef) = setup(cx, "evil.md", "# One\n", "evil");
    evil_ed.update(cx, |e, cx| {
        e.run_script_blocking("(prose-mode)", cx);
        e.goto(2, cx);
    });
    settle(&evil_ed, cx);
    keys(&evil_ed, cx, "v l l");
    keys(&evil_ed, cx, "ctrl-c b");
    assert_eq!(
        evil_ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "# **One**\n"
    );
    keys(&evil_ed, cx, "ctrl-c i");
    assert_eq!(
        evil_ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "# ***One***\n"
    );
    keys(&evil_ed, cx, "ctrl-c k");
    evil_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.buffer.full_text(), "# ***[One]()***\n");
        assert!(matches!(e.evil, EvilState::Normal));
    });
}

/// Regression: in Writer/prose mode, `ProseElement` does not paint the code
/// completion popup. Auto-completion (dabbrev CAPF) used to silently populate
/// `completion_popup` when typing a matching word at EOL, causing the first
/// Enter press to accept the invisible popup instead of inserting a newline.
#[gpui::test]
fn prose_mode_enter_not_hijacked_by_invisible_completion_popup(cx: &mut TestAppContext) {
    use super::input::KEY_ENTER;

    let (ed, _f) = setup(cx, "draft.md", "writer harbor\n", "emacs");
    ed.read_with(cx, |_, cx| {
        let s = cx.global::<crate::settings::Settings>();
        assert!(
            s.completion_auto(),
            "completion-auto is enabled by default in init.scm"
        );
    });

    // Enter Writer/prose mode and move to end of buffer.
    keys(&ed, cx, "ctrl-c ctrl-t");
    ed.update(cx, |e, cx| {
        let end = e.active.buffer.len();
        e.goto(end, cx);
    });
    settle(&ed, cx);

    // 1. Typing a prefix that matches an earlier word ("writer") must NOT open
    //    an invisible completion popup, and a single Enter must immediately
    //    insert a newline.
    for ch in ["w", "r", "i", "t", "e"] {
        ed.update(cx, |e, cx| e.type_text(None, ch, cx));
        settle(&ed, cx);
    }
    ed.read_with(cx, |e, _| {
        assert!(
            e.completion_popup.is_none(),
            "prose mode must not auto-open an invisible completion popup"
        );
        assert!(!e.completion_auto_pending);
    });
    ed.update(cx, |e, cx| {
        assert!(
            !e.route_action_key(&KEY_ENTER, cx),
            "Enter must not be swallowed in prose mode"
        );
        e.apply_command(EditorCommand::Newline, cx);
    });
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "writer harbor\nwrite\n"
    );

    // 2. Typing an exact repeated word ("harbor") at EOL also lets Enter go to
    //    the next line on the first press.
    for ch in ["h", "a", "r", "b", "o", "r"] {
        ed.update(cx, |e, cx| e.type_text(None, ch, cx));
        settle(&ed, cx);
    }
    ed.update(cx, |e, cx| {
        assert!(e.completion_popup.is_none());
        assert!(!e.route_action_key(&KEY_ENTER, cx));
        e.apply_command(EditorCommand::Newline, cx);
    });
    assert_eq!(
        ed.read_with(cx, |e, _| e.active.buffer.full_text()),
        "writer harbor\nwrite\nharbor\n"
    );

    // 3. Even if a stale completion_popup is somehow present in prose mode,
    //    popup_special_key must not hijack Enter.
    ed.update(cx, |e, cx| {
        let items = crate::lsp::parse_completion(&serde_json::json!([{"label": "writer"}]));
        e.completion_popup = Some(CompletionPopup {
            items,
            anchor: e.point(),
            selected: 0,
        });
        assert!(
            !e.route_action_key(&KEY_ENTER, cx),
            "stale popup must not steal Enter in prose mode"
        );
        e.completion_popup = None;
    });

    // 4. Explicit completion (`M-i` / completion_at_point) in prose mode routes
    //    to the visible minibuffer instead of installing an invisible popup.
    for ch in ["w", "r", "i"] {
        ed.update(cx, |e, cx| e.type_text(None, ch, cx));
    }
    ed.update(cx, |e, cx| e.completion_at_point(cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            e.completion_popup.is_none(),
            "explicit completion in prose mode must not install an invisible popup"
        );
        assert!(
            matches!(
                e.minibuffer.as_ref().map(|m| &m.purpose),
                Some(MinibufferPurpose::CompleteAtPoint)
            ),
            "explicit completion in prose mode should open the visible minibuffer"
        );
    });
    keys(&ed, cx, "ctrl-g");

    // 5. Entering prose mode while a completion popup is open in raw Markdown
    //    clears the popup and invalidates any pending auto-completion request.
    keys(&ed, cx, "ctrl-c ctrl-t"); // back to raw Markdown
    ed.update(cx, |e, _| {
        assert!(!e.is_prose());
        let items = crate::lsp::parse_completion(&serde_json::json!([{"label": "writer"}]));
        e.completion_popup = Some(CompletionPopup {
            items,
            anchor: e.point(),
            selected: 0,
        });
        e.completion_auto_pending = true;
        e.stamp_completion_request();
    });
    keys(&ed, cx, "ctrl-c ctrl-t"); // re-enter prose mode
    ed.read_with(cx, |e, _| {
        assert!(e.is_prose());
        assert!(e.completion_popup.is_none());
        assert!(!e.completion_auto_pending);
        assert!(e.completion_stamp.is_none());
    });
}
