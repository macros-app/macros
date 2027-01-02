//! End-to-end evil, register, macro, ex, MCP, and minibuffer tests.

use gpui::{Entity, TestAppContext};

use super::test_harness::{
    KeyStyle, headless_editor, headless_keys as keys, headless_run_script as run_cmd,
    headless_settle, headless_text as text,
};
use super::*;

fn setup(cx: &mut TestAppContext, text: &str) -> Entity<Editor> {
    headless_editor(cx, KeyStyle::Evil, text)
}

fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 12);
}

/// C-h k reads REAL keystrokes (Emacs `describe-key`), not a typed chord name:
/// a prefix key pends (`ctrl-x-`), a full sequence describes its command
/// against the active keymaps, an unbound key reports and disarms the capture.
#[gpui::test]
fn describe_key_reads_keystrokes(cx: &mut TestAppContext) {
    let ed = setup(cx, "hello\n");
    ed.update(cx, |e, _| e.evil = EvilState::Disabled);
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(describe-key)", cx);
    });
    settle(&ed, cx);
    assert!(
        ed.read_with(cx, |e, _| e.read_key_pending.is_some()),
        "describe-key should arm the key capture"
    );
    keys(&ed, cx, "ctrl-x");
    assert_eq!(ed.read_with(cx, |e, _| e.status.to_string()), "ctrl-x-");
    assert!(
        ed.read_with(cx, |e, _| e.read_key_pending.is_some()),
        "a prefix keeps capturing"
    );
    keys(&ed, cx, "ctrl-f");
    assert_eq!(ed.read_with(cx, |e, _| e.active.name.clone()), "*Help*");
    let help = ed.read_with(cx, |e, _| e.active.buffer.full_text());
    assert!(
        help.starts_with("ctrl-x ctrl-f runs helm-find-files (fundamental)"),
        "help header: {help}"
    );
    // The command's source comment rides along as the documentation.
    assert!(help.contains("file navigator"), "helm doc: {help}");
    assert!(ed.read_with(cx, |e, _| e.read_key_pending.is_none()));

    // An unbound key reports and disarms.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(describe-key)", cx);
    });
    settle(&ed, cx);
    keys(&ed, cx, "z");
    assert_eq!(
        ed.read_with(cx, |e, _| e.status.to_string()),
        "z is undefined"
    );
    assert!(ed.read_with(cx, |e, _| e.read_key_pending.is_none()));

    // C-g aborts the capture quietly: disarmed, no *Help* buffer (switch back
    // to the file buffer first so "unchanged" is observable).
    run_cmd(&ed, cx, r#"(switch-to-buffer "test.txt")"#);
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(describe-key)", cx);
    });
    settle(&ed, cx);
    keys(&ed, cx, "ctrl-g");
    assert!(ed.read_with(cx, |e, _| e.read_key_pending.is_none()));
    assert_eq!(ed.read_with(cx, |e, _| e.active.name.clone()), "test.txt");
}

/// C-h k in an Org buffer resolves mode-keymap chords (C-c C-t → org-todo).
#[gpui::test]
fn describe_key_sees_mode_keymaps(cx: &mut TestAppContext) {
    let ed = setup(cx, "* head\nbody\n");
    ed.update(cx, |e, _| e.evil = EvilState::Disabled);
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(org-mode)", cx);
    });
    settle(&ed, cx);
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(describe-key)", cx);
    });
    settle(&ed, cx);
    keys(&ed, cx, "ctrl-c");
    keys(&ed, cx, "ctrl-t");
    assert_eq!(ed.read_with(cx, |e, _| e.active.name.clone()), "*Help*");
    let help = ed.read_with(cx, |e, _| e.active.buffer.full_text());
    assert!(
        help.starts_with("ctrl-c ctrl-t runs org-todo (org-mode)"),
        "help header: {help}"
    );
    // The command's source comment is pulled in as its documentation.
    assert!(help.contains("rotate"), "org-todo doc: {help}");
    assert!(ed.read_with(cx, |e, _| e.read_key_pending.is_none()));
}

fn point(editor: &Entity<Editor>, cx: &mut TestAppContext) -> usize {
    editor.read_with(cx, |e, _| e.point())
}

fn ex(editor: &Entity<Editor>, cx: &mut TestAppContext, line: &str) {
    editor.update(cx, |e, cx| e.run_ex_command(line, cx));
    settle(editor, cx);
}

#[gpui::test]
fn operators_counts_and_dot(cx: &mut TestAppContext) {
    let ed = setup(cx, "one two three four five six\n");
    keys(&ed, cx, "d w");
    assert_eq!(text(&ed, cx), "two three four five six\n");
    keys(&ed, cx, "2 d 2 w");
    assert_eq!(text(&ed, cx), "six\n");
    // dot repeats the last change, 3. with a new count.
    let ed = setup(cx, "abcdefgh\n");
    keys(&ed, cx, "x");
    keys(&ed, cx, ".");
    assert_eq!(text(&ed, cx), "cdefgh\n");
    keys(&ed, cx, "3 .");
    assert_eq!(text(&ed, cx), "fgh\n");
    // cw + typed text + Esc, then . on the next word; u undoes one change.
    let ed = setup(cx, "foo bar baz\n");
    keys(&ed, cx, "c w X Y escape");
    assert_eq!(text(&ed, cx), "XY bar baz\n");
    keys(&ed, cx, "w .");
    assert_eq!(text(&ed, cx), "XY XY baz\n");
    keys(&ed, cx, "u");
    assert_eq!(text(&ed, cx), "XY bar baz\n");
    keys(&ed, cx, "u");
    assert_eq!(text(&ed, cx), "foo bar baz\n");
    // dd / p, and dot of p.
    let ed = setup(cx, "a\nb\nc\n");
    keys(&ed, cx, "d d p");
    assert_eq!(text(&ed, cx), "b\na\nc\n");
    // Visual operator, gUiw, >j, dfx, dt with count.
    let ed = setup(cx, "hello world\n");
    keys(&ed, cx, "g shift-u i w");
    assert_eq!(text(&ed, cx), "HELLO world\n");
    let ed = setup(cx, "a.b.c.d\n");
    keys(&ed, cx, "d 2 f .");
    assert_eq!(text(&ed, cx), "c.d\n");
    // r is repeatable.
    let ed = setup(cx, "abcd\n");
    keys(&ed, cx, "r x l .");
    assert_eq!(text(&ed, cx), "xxcd\n");
    // A failed motion cancels: dh at column 0.
    let ed = setup(cx, "abc\n");
    keys(&ed, cx, "d h");
    assert_eq!(text(&ed, cx), "abc\n");
}

#[gpui::test]
fn registers_and_macros(cx: &mut TestAppContext) {
    let ed = setup(cx, "one\ntwo\n");
    keys(&ed, cx, "\" a y y j \" a p");
    assert_eq!(text(&ed, cx), "one\ntwo\none\n");
    // Black hole: the deleted line doesn't replace the unnamed register.
    let ed = setup(cx, "keep\ndrop\n");
    keys(&ed, cx, "y y j \" _ d d");
    assert_eq!(text(&ed, cx), "keep\n");
    keys(&ed, cx, "p");
    assert_eq!(text(&ed, cx), "keep\nkeep\n");
    // Macros in registers: qa A ; Esc j q, then @a and @@.
    let ed = setup(cx, "a\nb\nc\nd\n");
    keys(&ed, cx, "q a shift-a ; escape j q");
    assert_eq!(text(&ed, cx), "a;\nb\nc\nd\n");
    keys(&ed, cx, "@ a");
    assert_eq!(text(&ed, cx), "a;\nb;\nc\nd\n");
    keys(&ed, cx, "@ @");
    assert_eq!(text(&ed, cx), "a;\nb;\nc;\nd\n");
}

#[gpui::test]
fn marks_jumps_and_windows(cx: &mut TestAppContext) {
    let ed = setup(cx, "l1\nl2\nl3\nl4\n");
    keys(&ed, cx, "j m a shift-g");
    assert_eq!(point(&ed, cx), 9);
    keys(&ed, cx, "' a");
    assert_eq!(point(&ed, cx), 3);
    keys(&ed, cx, "' '");
    assert_eq!(point(&ed, cx), 9);
    // Marks follow edits: delete the first line, 'a still finds l2.
    keys(&ed, cx, "g g d d ' a");
    assert_eq!(point(&ed, cx), 0);
    // d'a — linewise to the mark.
    let ed = setup(cx, "l1\nl2\nl3\nl4\n");
    keys(&ed, cx, "j j m a g g d ' a");
    assert_eq!(text(&ed, cx), "l4\n");
    // The jump list: G then C-o comes back, C-i goes again.
    let ed = setup(cx, "l1\nl2\nl3\nl4\n");
    keys(&ed, cx, "shift-g");
    assert_eq!(point(&ed, cx), 9);
    keys(&ed, cx, "ctrl-o");
    assert_eq!(point(&ed, cx), 0);
    keys(&ed, cx, "ctrl-i");
    assert_eq!(point(&ed, cx), 9);
    // Windows: C-w v splits, C-w l / C-w h move between them.
    let first = ed.read_with(cx, |e, _| e.selected_pane);
    keys(&ed, cx, "ctrl-w v");
    let leaves = ed.read_with(cx, |e, _| e.layout.leaves());
    assert_eq!(leaves.len(), 2);
    keys(&ed, cx, "ctrl-w l");
    let right = ed.read_with(cx, |e, _| e.selected_pane);
    assert_ne!(right, first);
    keys(&ed, cx, "ctrl-w h");
    assert_eq!(ed.read_with(cx, |e, _| e.selected_pane), first);
    keys(&ed, cx, "ctrl-w o");
    let leaves = ed.read_with(cx, |e, _| e.layout.leaves());
    assert_eq!(leaves.len(), 1);
}

#[gpui::test]
fn ex_commands(cx: &mut TestAppContext) {
    let ed = setup(cx, "a x\nb x x\nc\nd x\n");
    ex(&ed, cx, "%s/x/y/g");
    assert_eq!(text(&ed, cx), "a y\nb y y\nc\nd y\n");
    ex(&ed, cx, "2,3d");
    assert_eq!(text(&ed, cx), "a y\nd y\n");
    ex(&ed, cx, "$m0");
    assert_eq!(text(&ed, cx), "d y\na y\n");
    ex(&ed, cx, "1t$");
    assert_eq!(text(&ed, cx), "d y\na y\nd y\n");
    ex(&ed, cx, "g/^d/d");
    assert_eq!(text(&ed, cx), "a y\n");
    let ed = setup(cx, "b\na\nc\n");
    ex(&ed, cx, "sort");
    assert_eq!(text(&ed, cx), "a\nb\nc\n");
    ex(&ed, cx, "%norm A!");
    assert_eq!(text(&ed, cx), "a!\nb!\nc!\n");
    ex(&ed, cx, "1,2j");
    assert_eq!(text(&ed, cx), "a! b!\nc!\n");
    ex(&ed, cx, "g/c/s/!/?/");
    assert_eq!(text(&ed, cx), "a! b!\nc?\n");
    // & repeats the last :s on the current line.
    let ed = setup(cx, "foo foo\nfoo\n");
    ex(&ed, cx, "s/foo/bar/");
    keys(&ed, cx, "j &");
    assert_eq!(text(&ed, cx), "bar foo\nbar\n");
    // :s///c — y, n, then q.
    let ed = setup(cx, "x x x\n");
    ex(&ed, cx, "s/x/y/gc");
    keys(&ed, cx, "y n y");
    assert_eq!(text(&ed, cx), "y x y\n");
}

/// Type into the open minibuffer and submit it (RET is a gpui action).
fn minibuffer(editor: &Entity<Editor>, cx: &mut TestAppContext, input: &str) {
    editor.update(cx, |e, cx| {
        e.type_text(None, input, cx);
        e.mb_submit(cx);
    });
    settle(editor, cx);
}

fn setup_file(cx: &mut TestAppContext, name: &str, text: &str) -> Entity<Editor> {
    let ed = setup(cx, "");
    ed.update(cx, |e, _cx| {
        let current = e.snapshot_active();
        e.inactive.push(current);
        let path = std::path::PathBuf::from(format!("/nonexistent-macros-test/{name}"));
        e.install_active(make_document(name.into(), Some(path), text));
        e.parse_full();
        e.evil = EvilState::Normal;
    });
    settle(&ed, cx);
    ed
}

#[gpui::test]
fn more_changes_and_repeats(cx: &mut TestAppContext) {
    // o / A / J / >> / ~ with dot.
    let ed = setup(cx, "a\nb\n");
    keys(&ed, cx, "o x escape j .");
    assert_eq!(text(&ed, cx), "a\nx\nb\nx\n");
    let ed = setup(cx, "a\nb\n");
    keys(&ed, cx, "shift-a ; escape j .");
    assert_eq!(text(&ed, cx), "a;\nb;\n");
    let ed = setup(cx, "a\nb\nc\nd\n");
    keys(&ed, cx, "shift-j j .");
    assert_eq!(text(&ed, cx), "a b\nc d\n");
    let ed = setup(cx, "a\nb\n");
    keys(&ed, cx, "> > j .");
    let t = text(&ed, cx);
    assert!(t.starts_with(' ') && t.contains("\n "), "{t:?}");
    let ed = setup(cx, "abc\n");
    keys(&ed, cx, "~ .");
    assert_eq!(text(&ed, cx), "ABc\n");
    // ci" + text, then . inside another string.
    let ed = setup(cx, "x \"aa\" \"bb\"\n");
    keys(&ed, cx, "f a c i \" Z escape f b .");
    assert_eq!(text(&ed, cx), "x \"Z\" \"Z\"\n");
    // cc keeps one (empty) line and inserts there.
    let ed = setup(cx, "one\ntwo\n");
    keys(&ed, cx, "c c N E W escape");
    assert_eq!(text(&ed, cx), "NEW\ntwo\n");
    // Visual delete, then . deletes the same-shaped selection again.
    let ed = setup(cx, "abcdef\n");
    keys(&ed, cx, "v l d");
    assert_eq!(text(&ed, cx), "cdef\n");
    keys(&ed, cx, ".");
    assert_eq!(text(&ed, cx), "ef\n");
    // C-a increments with a count; . repeats it.
    let ed = setup(cx, "n = 7;\n");
    keys(&ed, cx, "5 ctrl-a");
    assert_eq!(text(&ed, cx), "n = 12;\n");
    keys(&ed, cx, ".");
    assert_eq!(text(&ed, cx), "n = 17;\n");
    // gc{motion} comments via the language leader, gcc toggles back.
    let ed = setup_file(cx, "t.py", "x = 1\ny = 2\n");
    keys(&ed, cx, "g c j");
    assert_eq!(text(&ed, cx), "# x = 1\n# y = 2\n");
    keys(&ed, cx, "g c c");
    assert_eq!(text(&ed, cx), "x = 1\n# y = 2\n");
}

#[gpui::test]
fn registers_more(cx: &mut TestAppContext) {
    // "A appends; "0 survives a delete; C-r in Insert.
    let ed = setup(cx, "one\ntwo\nthree\n");
    keys(&ed, cx, "\" a y y j \" A y y");
    keys(&ed, cx, "shift-g \" a p");
    assert_eq!(text(&ed, cx), "one\ntwo\nthree\none\ntwo\n");
    let ed = setup(cx, "keep\ngone\n");
    keys(&ed, cx, "y w j d d \" 0 shift-p");
    assert_eq!(text(&ed, cx), "keepkeep\n");
    let ed = setup(cx, "word\n");
    keys(&ed, cx, "\" b y i w shift-a SPC ctrl-r b escape");
    assert_eq!(text(&ed, cx), "word word\n");
    // 3@a.
    let ed = setup(cx, "1\n2\n3\n4\n5\n");
    keys(&ed, cx, "q a shift-a . escape j q 3 @ a");
    assert_eq!(text(&ed, cx), "1.\n2.\n3.\n4.\n5\n");
}

#[gpui::test]
fn search_jumps_visual_ex_and_tree_sitter(cx: &mut TestAppContext) {
    // / search then C-o back.
    let ed = setup(cx, "aa\nbb\ncc\n");
    keys(&ed, cx, "/");
    minibuffer(&ed, cx, "cc");
    assert_eq!(point(&ed, cx), 6);
    keys(&ed, cx, "ctrl-o");
    assert_eq!(point(&ed, cx), 0);
    // d/pat — the search motion of an operator.
    let ed = setup(cx, "one two three\n");
    keys(&ed, cx, "d /");
    minibuffer(&ed, cx, "three");
    assert_eq!(text(&ed, cx), "three\n");
    // : from Visual Line runs on the selection.
    let ed = setup(cx, "x\nx\nx\n");
    keys(&ed, cx, "j shift-v j :");
    minibuffer(&ed, cx, "s/x/y/");
    assert_eq!(text(&ed, cx), "x\ny\ny\n");
    // :g/…/normal.
    let ed = setup(cx, "a\nb\na\n");
    ex(&ed, cx, "g/a/normal Az");
    assert_eq!(text(&ed, cx), "az\nb\naz\n");
    // Tree-sitter: ]m motion, daf on a Rust function, cia.
    let src = "fn a(x: i32, y: i32) {\n    x;\n}\n\nfn b() {}\n";
    let ed = setup_file(cx, "t.rs", src);
    keys(&ed, cx, "] m");
    assert_eq!(point(&ed, cx), src.find("fn b").unwrap());
    let ed = setup_file(cx, "t.rs", src);
    keys(&ed, cx, "j d a f");
    assert_eq!(text(&ed, cx), "\nfn b() {}\n");
    let ed = setup_file(cx, "t.rs", src);
    keys(&ed, cx, "f y c i a z escape");
    assert!(
        text(&ed, cx).starts_with("fn a(x: i32, z) {"),
        "{:?}",
        text(&ed, cx)
    );
    // Windows: C-w s then C-w j / k / p.
    let ed = setup(cx, "x\n");
    let top = ed.read_with(cx, |e, _| e.selected_pane);
    keys(&ed, cx, "ctrl-w s ctrl-w j");
    let bottom = ed.read_with(cx, |e, _| e.selected_pane);
    assert_ne!(top, bottom);
    keys(&ed, cx, "ctrl-w k");
    assert_eq!(ed.read_with(cx, |e, _| e.selected_pane), top);
    keys(&ed, cx, "ctrl-w p");
    assert_eq!(ed.read_with(cx, |e, _| e.selected_pane), bottom);
}

#[gpui::test]
fn classic_commands_still_work(cx: &mut TestAppContext) {
    let cases: &[(&str, usize, &str, &str)] = &[
        // (text, point, keys, expected)
        ("foo bar baz\n", 5, "c i w X escape w .", "foo X X\n"),
        ("a b c\n", 0, "d a w .", "c\n"),
        ("p1\np1\n\np2\n", 0, "d a p", "p2\n"),
        ("x\ny\n", 0, "y i p shift-g p", "x\ny\nx\ny\n"),
        ("abc\ndef\n", 1, "d v j", "aef\n"),
        ("Hello\n", 0, "g shift-u shift-u", "HELLO\n"),
        ("Hello\n", 0, "g u u", "hello\n"),
        ("Hello\n", 0, "g ~ ~", "hELLO\n"),
        ("a\nb\nc\nd\n", 0, "2 c c Z escape", "Z\nc\nd\n"),
        ("abc def\n", 4, "shift-d", "abc \n"),
        ("abc def\n", 4, "shift-c Z escape", "abc Z\n"),
        ("abc\n", 0, "s Z escape", "Zbc\n"),
        ("abc\n", 2, "x x", "a\n"),
        ("one two\n", 0, "y w shift-p", "one one two\n"),
        ("a\nb\nc\nd\n", 0, "3 shift-j", "a b c\nd\n"),
        ("x1\nx2\nx3\n", 0, "d 2 j", ""),
        ("x1\nx2\nx3\n", 3, "d k", "x3\n"),
        ("  a\nb\n", 3, "= j", "  a\n  b\n"),
        ("a b\n", 0, "> > .", "        a b\n"),
        ("one two three\n", 0, "d t h", "hree\n"),
        ("one two three\n", 0, "d e .", " three\n"),
        ("one two three\n", 8, "d b", "one three\n"),
        ("one two three\n", 12, "d 0", "e\n"),
        ("    abc\n", 6, "d ^", "    c\n"),
        ("(a (b) c)\n", 4, "d i (", "(a () c)\n"),
        ("(a (b) c)\n", 4, "c a ( Z escape", "(a Z c)\n"),
        ("f(x, y)\n", 0, "d %", "\n"),
    ];
    for (text_in, pt, seq, want) in cases {
        let ed = setup(cx, text_in);
        ed.update(cx, |e, _| e.collapse_to(*pt));
        keys(&ed, cx, seq);
        assert_eq!(&text(&ed, cx), want, "{seq:?} on {text_in:?}");
    }
}

#[gpui::test]
fn marks_search_and_ex_extras(cx: &mut TestAppContext) {
    // Exact mark jump and a marked range in ex.
    let ed = setup(cx, "l1\nl2 xy\nl3\nl4\nl5\n");
    keys(&ed, cx, "j l l l m a j j m b g g ` a");
    assert_eq!(point(&ed, cx), 6);
    ex(&ed, cx, "'a,'bd");
    assert_eq!(text(&ed, cx), "l1\nl5\n");
    // dn after a search; @: repeats the last ex command.
    let ed = setup(cx, "a x b x c x\n");
    keys(&ed, cx, "/");
    minibuffer(&ed, cx, "x");
    keys(&ed, cx, "0 d n");
    assert_eq!(text(&ed, cx), "x b x c x\n");
    let ed = setup(cx, "a\na\na\n");
    ex(&ed, cx, "s/a/b/");
    keys(&ed, cx, "j @ :");
    assert_eq!(text(&ed, cx), "b\nb\na\n");
    // :s with groups and &.
    let ed = setup(cx, "key=val\n");
    ex(&ed, cx, r"s/(\w+)=(\w+)/\2=\1 [&]/");
    assert_eq!(text(&ed, cx), "val=key [key=val]\n");
    // :g!/pat/d and :v.
    let ed = setup(cx, "keep 1\ndrop\nkeep 2\n");
    ex(&ed, cx, "v/keep/d");
    assert_eq!(text(&ed, cx), "keep 1\nkeep 2\n");
    // Undo of a :g is one step.
    keys(&ed, cx, "u");
    assert_eq!(text(&ed, cx), "keep 1\ndrop\nkeep 2\n");
    // :{n} goes to a line; :$ the last; jump list records it.
    ex(&ed, cx, "2");
    assert_eq!(point(&ed, cx), 7);
    // Visual block delete still works.
    let ed = setup(cx, "abc\ndef\n");
    keys(&ed, cx, "ctrl-v j l d");
    assert_eq!(text(&ed, cx), "c\nf\n");
}

/// The MCP server, end to end: options start it, and over real HTTP an
/// `eval` edits the buffer and reports its value and messages, which
/// `buffer_text` then sees. Turning the option off stops it.
#[gpui::test]
fn mcp_server_eval_and_buffer_text(cx: &mut TestAppContext) {
    use std::io::{Read as _, Write as _};

    let editor = setup(cx, "");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            &format!(
                r#"(set-option "mcp-server-token" "test-token")
                   (set-option "mcp-server-port" {port})
                   (set-option "mcp-server" #t)"#
            ),
            cx,
        )
    });
    settle(&editor, cx);
    assert!(
        editor.read_with(cx, |e, _| e.mcp.is_some()),
        "server should be running"
    );

    // POST one tools/call from a worker thread, pumping the editor's executor
    // until it answers (the server blocks on foreground replies).
    let call = |cx: &mut TestAppContext,
                tool: &str,
                args: serde_json::Value|
     -> serde_json::Value {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                      "params": {"name": tool, "arguments": args}})
        .to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                s,
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer test-token\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            tx.send(out).unwrap();
        });
        for _ in 0..1000 {
            cx.run_until_parked();
            if let Ok(out) = rx.try_recv() {
                let json = out.split("\r\n\r\n").nth(1).unwrap();
                return serde_json::from_str(json).unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no MCP response");
    };
    let reply = |r: &serde_json::Value| {
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let r = call(
        cx,
        "eval",
        serde_json::json!({"code": r#"(insert "hi from mcp") (message "inserted") (+ 40 2)"#}),
    );
    let out = reply(&r);
    assert!(out.starts_with("=> 42"), "{out}");
    assert!(out.contains("inserted"), "{out}");
    assert_eq!(text(&editor, cx), "hi from mcp");

    let r = call(cx, "buffer_text", serde_json::json!({}));
    let out = reply(&r);
    assert!(
        out.contains("buffer: test.txt") && out.ends_with("---\nhi from mcp"),
        "{out}"
    );

    let r = call(cx, "eval", serde_json::json!({"code": "(car '())"}));
    assert_eq!(r["result"]["isError"], true, "{r}");

    let r = call(
        cx,
        "describe",
        serde_json::json!({"name": "plot-sparkline"}),
    );
    assert!(reply(&r).starts_with("plot-sparkline"), "{r}");

    editor.update(cx, |e, cx| {
        e.run_script_blocking(r#"(set-option "mcp-server" #f)"#, cx)
    });
    settle(&editor, cx);
    assert!(
        editor.read_with(cx, |e, _| e.mcp.is_none()),
        "server should stop"
    );
}

/// Refreshing a special buffer in place keeps the view where the user left
/// it, even when they wheel-scrolled away from point (dashboards that
/// auto-refresh used to snap back to the cursor on every redraw).
#[gpui::test]
fn render_buffer_refresh_keeps_scroll_position(cx: &mut TestAppContext) {
    let ed = setup(cx, "");
    let body: String = (0..300).map(|i| format!("row {i}\\n")).collect();
    let render = format!("(render-buffer \"*rows*\" \"rows-mode\" \"{body}\" '())");
    ed.update(cx, |e, cx| e.run_script_blocking(&render, cx));
    settle(&ed, cx);
    let wheel = ed.update(cx, |e, _| {
        // The headless platform never lays out, so give the view real geometry.
        e.viewport_height = px(400.);
        e.line_height = px(20.);
        // Wheel-scroll far down without moving point (it stays on line 0).
        let to = px(20. * 120.);
        e.active.scroll_offset = to;
        e.cursor_follow_pending = false;
        to
    });
    ed.update(cx, |e, cx| e.run_script_blocking(&render, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*rows*");
        assert_eq!(e.active.scroll_offset, wheel, "refresh scrolled the view");
        assert_eq!(
            e.active.buffer.line_index_at_byte(e.point()),
            0,
            "point kept its line"
        );
    });
}

/// `]` (last changed char) lands on the START of a multibyte last char, never
/// inside it.
#[gpui::test]
fn change_end_mark_is_a_char_boundary(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, _| {
        e.edit(0..0, "aé");
    });
    ed.read_with(cx, |e, _| {
        let m = e.vim.marks.get("test.txt").expect("marks");
        assert_eq!(m.get(&']'), Some(&1), "`]` on é's first byte");
        assert_eq!(m.get(&'['), Some(&0));
    });
}

/// An electric-pair opener refused by read-only text leaves point alone
/// (it used to step back by the closer's length — underflowing at 0).
#[gpui::test]
fn electric_pair_on_read_only_text_keeps_point(cx: &mut TestAppContext) {
    // Next char is a space, so `(` would pair (`()`) were the text writable.
    let ed = setup(cx, " ab\n");
    ed.update(cx, |e, cx| {
        e.electric_pair = true;
        e.active
            .overlays
            .props
            .push((0..3, "read-only".into(), "t".into()));
        e.collapse_to(0);
        assert!(e.electric_pair_insert(&(0..0), "(", cx));
        assert_eq!(e.point(), 0);
        assert_eq!(e.active.buffer.full_text(), " ab\n");
    });
}

/// Text inserted at the start of a hidden range (a markdown heading's `## `)
/// lands before the hide instead of being swallowed by it, and newlines inserted
/// at column 0 carry the line's scale down with the heading. Markdown only
/// repaints when the heading-level sequence changes, so a hide stretched over
/// typed text used to blank the whole line whenever point left it.
#[gpui::test]
fn insert_at_hidden_range_start_stays_visible(cx: &mut TestAppContext) {
    let ed = setup(cx, "a\n## H\nb\n");
    ed.update(cx, |e, _| {
        e.active.overlays.hidden.push(2..5);
        e.active.overlays.scales.insert(1, 1.4);
        // Enter at column 0 of the heading.
        e.edit(2..2, "\n");
        assert_eq!(e.active.overlays.hidden, vec![3..6]);
        assert_eq!(e.active.overlays.scales.get(&2), Some(&1.4));
        assert_eq!(e.active.overlays.scales.get(&1), None);
        // Typing on the opened line, right before the heading's newline… and
        // directly at the hide's start.
        e.edit(2..2, "xy");
        e.edit(5..5, "z");
        assert_eq!(e.active.buffer.full_text(), "a\nxy\nz## H\nb\n");
        assert_eq!(e.active.overlays.hidden, vec![6..9]);
        // Typing after the hide (the title) never grows it.
        e.edit(9..9, "Q");
        assert_eq!(e.active.overlays.hidden, vec![6..9]);
    });
}

/// Nested undo groups merge into the outer one; an edit in another buffer
/// mid-group starts its own node there.
#[gpui::test]
fn undo_groups_nest_and_respect_buffer_switches(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, _| {
        let before = e.active.undo.len();
        e.begin_undo_group();
        e.edit(0..0, "a");
        e.begin_undo_group(); // e.g. a `C-u 3` repeat inside a Scheme batch
        e.edit(1..1, "b");
        e.end_undo_group();
        e.edit(2..2, "c"); // still inside the outer group
        e.end_undo_group();
        assert_eq!(e.active.undo.len(), before + 1, "one undo node");
        assert_eq!(e.active.undo.nodes[e.active.undo.current].edit.len(), 3);

        // Group open in buffer A, then the batch switches to B and edits.
        e.begin_undo_group();
        e.edit(0..0, "x");
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document("other.txt".into(), None, "zz"));
        e.edit(0..0, "y");
        e.end_undo_group();
        // B's edit is its own node off B's root — not appended to the root.
        assert_eq!(e.active.undo.len(), 2);
        assert_eq!(e.active.undo.current, 1);
        assert!(e.active.undo.nodes[0].edit.is_empty());
    });
}

/// Backward isearch repeat from a match at byte 0 wraps to the last match.
#[gpui::test]
fn isearch_backward_repeat_wraps_from_buffer_start(cx: &mut TestAppContext) {
    let ed = setup(cx, "foo bar foo\n");
    ed.update(cx, |e, cx| {
        e.collapse_to(0);
        e.isearch_start(Direction::Backward, cx);
        e.minibuffer.as_mut().unwrap().input = "foo".into();
        e.isearch_update(cx);
        assert_eq!(e.point(), 0);
        e.isearch_repeat(Direction::Backward, cx);
        assert_eq!(e.point(), 8, "wrapped to the last match");
    });
}

/// Trimming an inactive log buffer's head shifts point back with its text.
#[gpui::test]
fn log_buffer_trim_shifts_selection(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, _| {
        let body: String = (0..LOG_BUFFER_LINES_CAP)
            .map(|i| format!("l{i:05}\n"))
            .collect();
        let mut doc = make_log_document("*log*".into(), &body);
        // Point on the start of line 100 (`l00100`).
        let at = doc.buffer.line_range(100).start;
        doc.selected_range = at..at;
        e.inactive.push(doc);
        e.append_to_log_buffer("*log*", "new");
        let doc = e.inactive.iter().find(|d| d.name == "*log*").unwrap();
        let p = doc.selected_range.start;
        let line = doc.buffer.line_range_at(p);
        assert_eq!(doc.buffer.slice_to_string(line), "l00100");
    });
}

/// A chained counted run whose script errors ends the chain.
#[gpui::test]
fn counted_chain_error_clears_count_repeat(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        e.count_repeat = Some(CountRepeat {
            source: "(begin (boom) (count-repeat-step))".into(),
            total: 3,
            done: 0,
            undo_base: e.undo_base(),
        });
        e.apply_script_outcome(
            crate::script::ScriptOutcome::Commands {
                commands: Vec::new(),
                message: Some("error: boom".into()),
            },
            cx,
        );
        assert!(e.count_repeat.is_none());
    });
}

/// Async completion replies computed against since-changed text are dropped;
/// fresh ones are snapped to char boundaries.
#[gpui::test]
fn stale_completion_replies_are_dropped(cx: &mut TestAppContext) {
    let ed = setup(cx, "é\n");
    ed.update(cx, |e, cx| {
        e.evil = EvilState::Insert; // completion runs while typing
        e.collapse_to(2);
        e.stamp_completion_request();
        e.edit(0..0, "zz"); // typed after the request went out
        e.apply_capf_result(0, 2, vec![("éa".into(), None)], cx);
        assert!(e.completion_popup.is_none(), "stale reply dropped");

        e.collapse_to(4);
        e.stamp_completion_request();
        // A mid-codepoint start (byte 3 is inside `é`) is snapped, not sliced.
        e.apply_capf_result(3, 4, vec![("éa".into(), None)], cx);
        let anchor = e.completion_popup.as_ref().map(|p| p.anchor);
        assert_eq!(anchor, Some(2));
        let _ = e.completion_view();
    });
}

/// Session restore names two same-named files uniquely and treats a symlink
/// to an open file as already open.
#[cfg(unix)]
#[gpui::test]
fn restore_file_buffers_uniquifies_and_dedups(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("macros-restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("a")).unwrap();
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::write(dir.join("a/mod.rs"), "a\n").unwrap();
    std::fs::write(dir.join("b/mod.rs"), "b\n").unwrap();
    std::os::unix::fs::symlink(dir.join("a/mod.rs"), dir.join("link.rs")).unwrap();
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        let s = |p: &str| dir.join(p).to_string_lossy().into_owned();
        let entries = vec![(s("a/mod.rs"), 0), (s("b/mod.rs"), 0), (s("link.rs"), 1)];
        e.restore_file_buffers(entries, cx);
        let mods: Vec<&str> = e
            .inactive
            .iter()
            .filter(|d| d.name.starts_with("mod.rs") || d.name == "link.rs")
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(mods.len(), 2, "symlink reused the open buffer: {mods:?}");
        assert_ne!(mods[0], mods[1], "unique names: {mods:?}");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// A workspace edit for a file open through a symlink edits the buffer.
#[cfg(unix)]
#[gpui::test]
fn workspace_edit_matches_buffers_by_file_identity(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("macros-wsedit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let real = dir.join("real.txt");
    std::fs::write(&real, "old\n").unwrap();
    let link = dir.join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document(
            "link.txt".into(),
            Some(link.clone()),
            "old\n",
        ));
        let edit = lsp::WorkspaceEdit {
            changes: vec![(
                lsp::path_to_uri(&real),
                vec![lsp::TextEdit {
                    start: lsp::Position::new(0, 0),
                    end: lsp::Position::new(0, 3),
                    new_text: "new".into(),
                }],
            )],
        };
        let failed = e.apply_workspace_edit(edit, cx);
        assert!(failed.is_empty());
        assert_eq!(e.active.buffer.full_text(), "new\n");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn ex_move_keeps_anchors_and_marks(cx: &mut TestAppContext) {
    // :g/x/m$ moves every match, not just the first (anchors survive :m).
    let ed = setup(cx, "x1\na\nx2\nb\n");
    ex(&ed, cx, "g/x/m$");
    assert_eq!(text(&ed, cx), "a\nb\nx1\nx2\n");
    ex(&ed, cx, "g/x/m0");
    assert_eq!(text(&ed, cx), "x2\nx1\na\nb\n");
    // A mark on a line in between stays on it; one on the moved line moves.
    let ed = setup(cx, "one\ntwo\nthree\n");
    keys(&ed, cx, "m a j m b");
    ex(&ed, cx, "1m$");
    assert_eq!(text(&ed, cx), "two\nthree\none\n");
    keys(&ed, cx, "' b");
    assert_eq!(point(&ed, cx), 0);
    keys(&ed, cx, "' a");
    assert_eq!(point(&ed, cx), 10);
    // Moving up over the buffer's last (unterminated) line.
    let ed = setup(cx, "a\nb");
    ex(&ed, cx, "2m0");
    assert_eq!(text(&ed, cx), "b\na");
    ex(&ed, cx, "1m$");
    assert_eq!(text(&ed, cx), "a\nb");
}

#[gpui::test]
fn dot_counts_and_registers(cx: &mut TestAppContext) {
    // "add then 3. deletes three lines (the count skips the register prefix).
    let ed = setup(cx, "1\n2\n3\n4\n5\n6\n");
    keys(&ed, cx, "\" a d d");
    assert_eq!(text(&ed, cx), "2\n3\n4\n5\n6\n");
    keys(&ed, cx, "3 .");
    assert_eq!(text(&ed, cx), "5\n6\n");
    // 3rx then . replaces three more.
    let ed = setup(cx, "abcdefgh\n");
    keys(&ed, cx, "3 r x");
    assert_eq!(text(&ed, cx), "xxxdefgh\n");
    keys(&ed, cx, "l .");
    assert_eq!(text(&ed, cx), "xxxxxxgh\n");
}

#[gpui::test]
fn ex_put_zero_and_crlf(cx: &mut TestAppContext) {
    // :0put goes above the first line.
    let ed = setup(cx, "a\nb\n");
    keys(&ed, cx, "j y y");
    ex(&ed, cx, "0put");
    assert_eq!(text(&ed, cx), "b\na\nb\n");
    // CRLF: :d removes the whole break, :t / :put / :m use CRLF.
    let ed = setup(cx, "a\r\nb\r\n");
    ex(&ed, cx, "1d");
    assert_eq!(text(&ed, cx), "b\r\n");
    let ed = setup(cx, "a\r\nb\r\n");
    ex(&ed, cx, "1t$");
    assert_eq!(text(&ed, cx), "a\r\nb\r\na\r\n");
    ex(&ed, cx, "1m$");
    assert_eq!(text(&ed, cx), "b\r\na\r\na\r\n");
    keys(&ed, cx, "g g y y");
    ex(&ed, cx, "$put");
    assert_eq!(text(&ed, cx), "b\r\na\r\na\r\nb\r\n");
    // The last line (no trailing break) takes the CRLF before it.
    let ed = setup(cx, "a\r\nb");
    ex(&ed, cx, "2d");
    assert_eq!(text(&ed, cx), "a");
}

#[gpui::test]
fn block_ops_respect_registers(cx: &mut TestAppContext) {
    // "_ block delete leaves the unnamed register alone.
    let ed = setup(cx, "keep\nabc\nabc\n");
    keys(&ed, cx, "y w j ctrl-v j l \" _ d");
    assert_eq!(text(&ed, cx), "keep\nc\nc\n");
    keys(&ed, cx, "g g shift-p");
    assert_eq!(text(&ed, cx), "keepkeep\nc\nc\n");
    // "a block change fills register a.
    let ed = setup(cx, "abc\nabc\n");
    keys(&ed, cx, "ctrl-v j \" a c Z escape");
    assert_eq!(text(&ed, cx), "Zbc\nZbc\n");
    let a = ed.update(cx, |e, cx| e.evil_register_value('a', cx).map(|v| v.text));
    assert_eq!(a.as_deref(), Some("a\na"));
    // "_ block yank doesn't touch the unnamed register either.
    let ed = setup(cx, "keep\nxy\n");
    keys(&ed, cx, "y w j ctrl-v l \" _ y");
    keys(&ed, cx, "g g shift-p");
    assert_eq!(text(&ed, cx), "keepkeep\nxy\n");
}

#[gpui::test]
fn sub_pattern_case_atoms_and_n(cx: &mut TestAppContext) {
    let ed = setup(cx, "Foo\nbar\nfoo\nFOO\n");
    ex(&ed, cx, "s/foo\\c/X/");
    assert_eq!(text(&ed, cx), "X\nbar\nfoo\nFOO\n");
    keys(&ed, cx, "n");
    assert_eq!(point(&ed, cx), 6);
    keys(&ed, cx, "n");
    assert_eq!(point(&ed, cx), 10);
    let ed = setup(cx, "a\nfoo\nFoo\n");
    ex(&ed, cx, "g/\\cfoo/y");
    keys(&ed, cx, "g g n");
    assert_eq!(point(&ed, cx), 2);
    keys(&ed, cx, "n");
    assert_eq!(point(&ed, cx), 6);
}

#[gpui::test]
fn mc_mark_next_keeps_the_original_cursor(cx: &mut TestAppContext) {
    let ed = setup(cx, "foo bar foo baz foo\n");
    ed.update(cx, |e, cx| e.mc_mark_next(cx));
    let cursors = ed.read_with(cx, |e, _| e.all_cursor_positions());
    assert_eq!(cursors, vec![0, 8]);
    ed.update(cx, |e, cx| e.mc_mark_next(cx));
    let cursors = ed.read_with(cx, |e, _| e.all_cursor_positions());
    assert_eq!(cursors, vec![0, 8, 16]);
    ed.update(cx, |e, cx| e.mc_mark_next(cx));
    let cursors = ed.read_with(cx, |e, _| e.all_cursor_positions());
    assert_eq!(cursors, vec![0, 8, 16]);
}

#[gpui::test]
fn marks_and_jumps_into_gone_buffers(cx: &mut TestAppContext) {
    // A file mark / jump into a fileless buffer that no longer exists is
    // reported gone — it must not land in some other fileless buffer.
    let ed = setup(cx, "l1\nl2\n");
    ed.update(cx, |e, _| {
        e.vim.global_marks.insert(
            'A',
            vim::GlobalMark {
                buffer: "*gone*".into(),
                path: None,
                pos: 3,
            },
        );
    });
    keys(&ed, cx, "' shift-a");
    let (name, pt) = ed.read_with(cx, |e, _| (e.active.name.clone(), e.point()));
    assert_eq!((name.as_str(), pt), ("test.txt", 0));
    ed.update(cx, |e, _| {
        e.vim.jumps = vec![vim::Jump {
            buffer: "*gone*".into(),
            path: None,
            pos: 3,
        }];
        e.vim.jump_idx = 1;
    });
    keys(&ed, cx, "ctrl-o");
    let (name, n) = ed.read_with(cx, |e, _| (e.active.name.clone(), e.vim.jumps.len()));
    assert_eq!(name, "test.txt");
    assert_eq!(n, 1, "the gone entry is dropped, the current spot stays");
}

/// `read-passwd` renders masked, skips history (both recording and M-p
/// browsing), and keeps the input verbatim (spaces are part of a password).
#[gpui::test]
fn read_passwd_masks_and_skips_history(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        e.minibuffer_history.push("older entry");
        e.script
            .eval("(define got-pw #f) (define (take-pw pw) (set! got-pw pw))")
            .unwrap();
        e.apply_command(
            EditorCommand::ReadPasswd {
                prompt: "Password: ".into(),
                callback: "take-pw".into(),
                on_cancel: None,
            },
            cx,
        );
        assert!(e.mb_is_secret());
        e.mb_insert(" pä ss ", cx);
        let view = e.minibuffer_view().unwrap();
        assert_eq!(view.before, "•••••••", "one bullet per char, no plaintext");
        // M-p must not pull history into (or out of) a password read.
        e.mb_history(-1, cx);
        assert_eq!(e.minibuffer.as_ref().unwrap().input, " pä ss ");
        e.mb_submit(cx);
        assert!(e.minibuffer.is_none());
        assert_eq!(e.minibuffer_history.entries(), ["older entry".to_string()]);
        // The engine is FIFO: this sync eval runs after the dispatched call.
        assert_eq!(
            e.script.eval("got-pw").unwrap().value.as_deref(),
            Some("\" pä ss \""),
            "callback gets the input untrimmed"
        );
    });
}

/// C-g on a password read, or another read displacing it, runs on-cancel.
#[gpui::test]
fn read_passwd_cancel_and_displace_run_on_cancel(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        e.script
            .eval("(define cancels 0) (define (pw-cancel _) (set! cancels (+ cancels 1)))")
            .unwrap();
        let open = |e: &mut Editor, cx: &mut Context<Editor>| {
            e.apply_command(
                EditorCommand::ReadPasswd {
                    prompt: "Password: ".into(),
                    callback: "ignore".into(),
                    on_cancel: Some("pw-cancel".into()),
                },
                cx,
            );
        };
        open(e, cx);
        e.mb_abort(cx);
        assert!(e.minibuffer.is_none());
        open(e, cx);
        e.find_file_prompt(cx); // displaces the password read
        assert!(!e.mb_is_secret());
        assert_eq!(
            e.script.eval("cancels").unwrap().value.as_deref(),
            Some("2")
        );
    });
}

/// cmd-v / C-y paste into a minibuffer read. A secret read takes the
/// clipboard (one line, newline dropped) and leaves the kill ring alone; a
/// normal read's C-y yanks the kill ring's top.
#[gpui::test]
fn minibuffer_paste_and_yank(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("s3 cret\n".into()));
    ed.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::ReadPasswd {
                prompt: "Password: ".into(),
                callback: "ignore".into(),
                on_cancel: None,
            },
            cx,
        );
    });
    keys(&ed, cx, "cmd-v");
    keys(&ed, cx, "ctrl-y");
    ed.update(cx, |e, _| {
        assert_eq!(e.minibuffer.as_ref().unwrap().input, "s3 crets3 cret");
        assert_eq!(e.minibuffer_view().unwrap().before, "••••••••••••••");
        assert!(
            e.kill_ring.is_empty(),
            "a secret never enters the kill ring"
        );
        assert_eq!(
            e.active.buffer.full_text(),
            "\n",
            "nothing pasted into the buffer behind"
        );
    });
    // A normal read: C-y yanks (clipboard adopted into the ring first).
    ed.update(cx, |e, cx| {
        e.mb_abort(cx);
        e.apply_command(
            EditorCommand::ReadString {
                prompt: "Name: ".into(),
                initial: String::new(),
                callback: "ignore".into(),
            },
            cx,
        );
    });
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("one\ntwo".into()));
    keys(&ed, cx, "ctrl-y");
    ed.update(cx, |e, _| {
        let mb = e.minibuffer.as_ref().unwrap();
        assert_eq!(mb.input, "one");
        assert_eq!(mb.message, "[Pasted the first line only]");
        assert_eq!(e.kill_ring.last().map(String::as_str), Some("one\ntwo"));
    });
}

/// Adding a secret via the echo bar (`read-passwd`) must never capture a
/// newline — whether from IME/text insertion (`\n` / `\r` / `\u{2028}`),
/// `shift-enter` (e.g. Shift still held after a shifted char), `Edit -> Paste`
/// (`ClipboardPaste`, even over a read-only special buffer), or a clipboard
/// entry with leading/trailing newlines — while still preserving spaces.
#[gpui::test]
fn read_passwd_never_captures_newline(cx: &mut TestAppContext) {
    let ed = setup(cx, "\n");
    ed.update(cx, |e, cx| {
        e.script
            .eval("(define got-pw #f) (define (take-pw pw) (set! got-pw pw))")
            .unwrap();
        e.apply_command(
            EditorCommand::ReadPasswd {
                prompt: "Password: ".into(),
                callback: "take-pw".into(),
                on_cancel: None,
            },
            cx,
        );
        // IME / text insertion containing trailing or lone line breaks must not
        // add a newline character (or extra mask bullet) to the secret.
        e.type_text(None, "s3cret!\n", cx);
        e.type_text(None, "\n", cx);
        e.type_text(None, "\r\n", cx);
        e.type_text(None, "\u{2028}", cx);
        assert_eq!(e.minibuffer.as_ref().unwrap().input, "s3cret!");
        assert_eq!(e.minibuffer_view().unwrap().before, "•••••••");
    });
    // `shift-enter` submits cleanly instead of falling through to the IME.
    keys(&ed, cx, "shift-enter");
    ed.update(cx, |e, _| {
        assert!(e.minibuffer.is_none());
        assert_eq!(
            e.script.eval("got-pw").unwrap().value.as_deref(),
            Some("\"s3cret!\"")
        );
    });

    // `Edit -> Paste` (`ClipboardPaste`) while a secret prompt is open over a
    // read-only special buffer routes to the minibuffer, strips leading and
    // trailing newlines, and keeps the secret out of the kill ring.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("\n tok_abc \r\n".into()));
    ed.update(cx, |e, cx| {
        e.active.special = Some("help-mode".into());
        e.apply_command(
            EditorCommand::ReadPasswd {
                prompt: "Password: ".into(),
                callback: "take-pw".into(),
                on_cancel: None,
            },
            cx,
        );
        e.apply_command(EditorCommand::ClipboardPaste, cx);
        assert_eq!(e.minibuffer.as_ref().unwrap().input, " tok_abc ");
        assert!(e.kill_ring.is_empty(), "secret must never enter kill ring");
        e.mb_submit(cx);
        assert_eq!(
            e.script.eval("got-pw").unwrap().value.as_deref(),
            Some("\" tok_abc \""),
            "newlines stripped, intentional spaces preserved"
        );
    });
}

#[gpui::test]
fn ex_q_bang_and_wq_bang_kill_only_current_buffer_in_evil_and_helix(cx: &mut TestAppContext) {
    let quit_count = |cx: &mut TestAppContext| cx.read(crate::workspace::test_app_quit_count);

    for style in [KeyStyle::Evil, KeyStyle::Helix] {
        let base_quits = quit_count(cx);

        let dir = super::test_harness::TempDir::new("ex-force-quit");
        let a_path = dir.join("a.txt");
        let b_path = dir.join("b.txt");
        let c_path = dir.join("c.txt");
        std::fs::write(&a_path, "orig a\n").unwrap();
        std::fs::write(&b_path, "orig b\n").unwrap();
        std::fs::write(&c_path, "orig c\n").unwrap();

        let ed = headless_editor(cx, style, "");
        // Replace initial `test.txt` with real file buffers `a.txt` and `b.txt`,
        // plus non-real internal/placeholder/companion buffers.
        ed.update(cx, |e, cx| {
            e.open_file("b.txt".into(), b_path.clone(), "orig b\n".into(), cx);
            e.open_file("a.txt".into(), a_path.clone(), "orig a\n".into(), cx);
            e.kill_buffer_named("test.txt", cx);
            if !e.has_buffer("*scratch*") {
                e.inactive
                    .push(make_document("*scratch*".into(), None, "scratch\n"));
            }
            e.inactive
                .push(make_document("*Messages*".into(), None, "log\n"));
            let mut welcome = make_document("*welcome*".into(), None, "hi\n");
            welcome.special = Some("welcome-mode".into());
            e.inactive.push(welcome);
            let mut help = make_document("*Help*".into(), None, "help\n");
            help.special = Some("help-mode".into());
            e.inactive.push(help);
            // Make `a.txt` dirty so `:q!` proves it discards without prompting.
            let end = e.active.buffer.len();
            e.edit(end..end, "unsaved a\n");
        });
        settle(&ed, cx);

        // Press `:q!` in `a.txt` while `b.txt` is still open: kills only `a.txt`.
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q!");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :q! must not quit Macros while b.txt is still open"
        );
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("a.txt"), "{style:?}: a.txt should be killed");
            assert!(e.has_buffer("b.txt"), "{style:?}: b.txt should remain open");
            assert_eq!(e.active.name, "b.txt");
        });
        assert_eq!(std::fs::read_to_string(&a_path).unwrap(), "orig a\n");

        // Open `c.txt`, modify it, and press `:wq!`: writes `c.txt` and kills
        // only `c.txt` while `b.txt` stays open.
        ed.update(cx, |e, cx| {
            e.open_file("c.txt".into(), c_path.clone(), "orig c\n".into(), cx);
            let end = e.active.buffer.len();
            e.edit(end..end, "saved c\n");
        });
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "wq!");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :wq! must not quit Macros while b.txt is still open"
        );
        assert_eq!(
            std::fs::read_to_string(&c_path).unwrap(),
            "orig c\nsaved c\n"
        );
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("c.txt"), "{style:?}: c.txt should be killed");
            assert!(e.has_buffer("b.txt"), "{style:?}: b.txt should remain open");
        });

        // Pressing `:q!` in a non-real editable buffer (`*scratch*`) while `b.txt`
        // is open kills `*scratch*` and keeps Macros running.
        ed.update(cx, |e, cx| e.switch_to_buffer("*scratch*", cx));
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q!");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :q! in *scratch* must not quit Macros while b.txt is open"
        );
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("*scratch*"));
            assert_eq!(e.active.name, "b.txt");
        });

        // Running `:q!` in a companion buffer (`*Help*`) while `b.txt` is open
        // kills `*Help*` and keeps Macros running.
        ed.update(cx, |e, cx| e.switch_to_buffer("*Help*", cx));
        settle(&ed, cx);
        ex(&ed, cx, "q!");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :q! in *Help* must not quit Macros while b.txt is open"
        );
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("*Help*"));
            assert_eq!(e.active.name, "b.txt");
        });

        // Now `b.txt` is the last real buffer (only `*Messages*`, `*welcome*`,
        // and a companion `*compilation*` remain): `:wq!` saves `b.txt` and quits.
        ed.update(cx, |e, _| {
            let mut comp = make_document("*compilation*".into(), None, "ok\n");
            comp.special = Some("compile-mode".into());
            e.inactive.push(comp);
            let end = e.active.buffer.len();
            e.edit(end..end, "saved b\n");
        });
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "wq!");
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&b_path).unwrap(),
            "orig b\nsaved b\n"
        );
        assert_eq!(
            quit_count(cx),
            base_quits + 1,
            "{style:?}: :wq! on the last real buffer must quit Macros"
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[gpui::test]
fn ex_q_bang_quits_on_last_real_buffer_and_qa_bang_quits_all(cx: &mut TestAppContext) {
    let quit_count = |cx: &mut TestAppContext| cx.read(crate::workspace::test_app_quit_count);

    // 1. `:wq!` on an unnamed buffer that cannot be saved neither kills nor quits.
    let base_quits = quit_count(cx);
    let ed = setup(cx, "hello\n");
    ed.update(cx, |e, _| {
        e.inactive
            .push(make_document("other.rs".into(), None, "fn main() {}\n"));
        e.switch_to_doc(make_document("[No Name]".into(), None, "unsaved\n"));
    });
    settle(&ed, cx);
    ex(&ed, cx, "wq!");
    cx.run_until_parked();
    assert_eq!(quit_count(cx), base_quits);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "[No Name]");
        assert!(e.has_buffer("other.rs"));
    });

    // 2. `:qa!` still quits the whole app even when multiple real buffers are open.
    ex(&ed, cx, "qa!");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        ":qa! must quit Macros even when multiple real buffers are open"
    );

    // 3. `:q!` on the last real buffer (ignoring internal/placeholder/companion
    //    buffers) quits Macros.
    let ed2 = setup(cx, "dirty\n");
    ed2.update(cx, |e, _| {
        let end = e.active.buffer.len();
        e.edit(end..end, "more\n");
        e.inactive.push(make_document("*scratch*".into(), None, ""));
        e.inactive
            .push(make_document("*Messages*".into(), None, ""));
        let mut help = make_document("*Help*".into(), None, "");
        help.special = Some("help-mode".into());
        e.inactive.push(help);
    });
    settle(&ed2, cx);
    ex(&ed2, cx, "q!");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 2,
        ":q! on the last real buffer must quit Macros"
    );
}

#[gpui::test]
fn ex_q_bang_checks_real_buffers_across_workspace_windows(cx: &mut TestAppContext) {
    let quit_count = |cx: &mut TestAppContext| cx.read(crate::workspace::test_app_quit_count);

    cx.background_executor.allow_parking();
    crate::editor::set_fs_watcher_suppressed(true);
    cx.update(|cx| {
        cx.set_global(crate::theme::Theme::default());
        cx.set_global(crate::settings::Settings::default());
    });
    let base_quits = quit_count(cx);

    let w1 = cx.add_window(|_, cx| {
        let ed = cx.new(Editor::new);
        crate::workspace::Workspace::new(ed, cx)
    });
    let w2 = cx.add_window(|_, cx| {
        let ed = cx.new(Editor::new);
        crate::workspace::Workspace::new(ed, cx)
    });

    w1.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, _| {
            e.switch_to_doc(make_document("a.rs".into(), None, "fn a() {}\n"));
        });
    })
    .unwrap();
    w2.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, _| {
            e.switch_to_doc(make_document("b.rs".into(), None, "fn b() {}\n"));
        });
    })
    .unwrap();

    // Window 1 only has `a.rs`, but Window 2 has `b.rs`: `:q!` in Window 1
    // must kill `a.rs` without quitting Macros.
    w1.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, cx| e.run_ex_command("q!", cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits,
        ":q! must not quit Macros while another window has a real buffer"
    );
    let a_exists = w1
        .read_with(cx, |ws, cx| ws.editor().read(cx).has_buffer("a.rs"))
        .unwrap();
    assert!(!a_exists, "a.rs should have been killed in Window 1");

    // Kill `b.rs` in Window 2 (leaving only internal `*scratch*`), open `c.rs`
    // in Window 1, and run `:q!`: now `c.rs` is the last real buffer across all
    // windows, so Macros quits.
    w2.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, cx| e.kill_active_buffer(cx));
    })
    .unwrap();
    w1.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, cx| {
            e.switch_to_doc(make_document("c.rs".into(), None, "fn c() {}\n"));
            e.run_ex_command("q!", cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        ":q! on the last real buffer across all windows must quit Macros"
    );
}

#[gpui::test]
fn ex_q_and_wq_close_only_current_buffer_in_evil_and_helix(cx: &mut TestAppContext) {
    let quit_count = |cx: &mut TestAppContext| cx.read(crate::workspace::test_app_quit_count);

    for style in [KeyStyle::Evil, KeyStyle::Helix] {
        let base_quits = quit_count(cx);

        let dir = super::test_harness::TempDir::new("ex-quit");
        let b_path = dir.join("b.txt");
        let c_path = dir.join("c.txt");
        std::fs::write(&b_path, "orig b\n").unwrap();
        std::fs::write(&c_path, "orig c\n").unwrap();

        let ed = headless_editor(cx, style, "");
        ed.update(cx, |e, cx| {
            e.open_file("b.txt".into(), b_path.clone(), "orig b\n".into(), cx);
            e.kill_buffer_named("test.txt", cx);
            // Make `b.txt` dirty so we also verify another modified buffer does
            // not block closing a clean current buffer with `:q` or `:wq`.
            let end = e.active.buffer.len();
            e.edit(end..end, "dirty b\n");
            if !e.has_buffer("*scratch*") {
                e.inactive
                    .push(make_document("*scratch*".into(), None, "scratch\n"));
            }
            e.inactive
                .push(make_document("*Messages*".into(), None, "log\n"));
            let mut welcome = make_document("*welcome*".into(), None, "hi\n");
            welcome.special = Some("welcome-mode".into());
            e.inactive.push(welcome);
            let mut help = make_document("*Help*".into(), None, "help\n");
            help.special = Some("help-mode".into());
            e.inactive.push(help);
            // Open a clean empty `[No Name]` buffer while `b.txt` stays open.
            e.new_empty_buffer(cx);
        });
        settle(&ed, cx);

        // Press `:q` on the empty `[No Name]` buffer while `b.txt` is open:
        // closes only `[No Name]` and does not exit Macros.
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :q on an empty buffer must not quit Macros while b.txt is open"
        );
        ed.read_with(cx, |e, _| {
            assert!(
                !e.has_buffer("[No Name]"),
                "{style:?}: [No Name] should be closed"
            );
            assert!(e.has_buffer("b.txt"), "{style:?}: b.txt should remain open");
            assert_eq!(e.active.name, "b.txt");
            assert!(
                e.active.modified,
                "{style:?}: b.txt edits must be preserved"
            );
        });

        // A modified `[No Name]` buffer refuses `:q` with E37 without closing
        // or quitting Macros.
        ed.update(cx, |e, cx| {
            e.new_empty_buffer(cx);
            e.edit(0..0, "unsaved draft\n");
        });
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q");
        cx.run_until_parked();
        assert_eq!(quit_count(cx), base_quits);
        ed.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "[No Name]");
            assert!(
                e.status.starts_with("E37:"),
                "{style:?}: expected E37 status, got {:?}",
                e.status
            );
        });
        // Discard that draft with `:q!`: kills only `[No Name]`.
        ex(&ed, cx, "q!");
        cx.run_until_parked();
        assert_eq!(quit_count(cx), base_quits);
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("[No Name]"));
            assert_eq!(e.active.name, "b.txt");
        });

        // `:wq` on `c.txt` saves and closes only `c.txt` while `b.txt` stays open.
        ed.update(cx, |e, cx| {
            e.open_file("c.txt".into(), c_path.clone(), "orig c\n".into(), cx);
            let end = e.active.buffer.len();
            e.edit(end..end, "saved c\n");
        });
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "wq");
        cx.run_until_parked();
        assert_eq!(
            quit_count(cx),
            base_quits,
            "{style:?}: :wq must not quit Macros while b.txt is still open"
        );
        assert_eq!(
            std::fs::read_to_string(&c_path).unwrap(),
            "orig c\nsaved c\n"
        );
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("c.txt"));
            assert_eq!(e.active.name, "b.txt");
        });

        // `:q` on `*scratch*` while `b.txt` is open closes `*scratch*` only.
        ed.update(cx, |e, cx| e.switch_to_buffer("*scratch*", cx));
        settle(&ed, cx);
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q");
        cx.run_until_parked();
        assert_eq!(quit_count(cx), base_quits);
        ed.read_with(cx, |e, _| {
            assert!(!e.has_buffer("*scratch*"));
            assert_eq!(e.active.name, "b.txt");
        });

        // Now `b.txt` is the last real buffer and is modified: `:q` refuses
        // with E37, then `:wq` saves `b.txt` and quits Macros.
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "q");
        cx.run_until_parked();
        assert_eq!(quit_count(cx), base_quits);
        ed.read_with(cx, |e, _| {
            assert!(
                e.status.starts_with("E37:"),
                "{style:?}: expected E37 on last modified buffer, got {:?}",
                e.status
            );
        });
        keys(&ed, cx, ":");
        minibuffer(&ed, cx, "wq");
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&b_path).unwrap(),
            "orig b\ndirty b\n"
        );
        assert_eq!(
            quit_count(cx),
            base_quits + 1,
            "{style:?}: :wq on the last real buffer must quit Macros"
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[gpui::test]
fn ex_q_on_empty_buffer_closes_tab_or_split_and_quits_when_last_real(cx: &mut TestAppContext) {
    let quit_count = |cx: &mut TestAppContext| cx.read(crate::workspace::test_app_quit_count);
    let base_quits = quit_count(cx);

    let ed = setup(cx, "fn main() {}\n");

    // 1. Empty buffer in a second workspace tab: `:q` closes that tab and
    //    returns to `test.txt` without exiting Macros.
    ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(
            super::titlebar_menu::NewBufferMenuAction::NewEmptyBuffer,
            cx,
        );
        assert_eq!(e.workspace_tabs.len(), 2);
        assert_eq!(e.active.name, "[No Name]");
    });
    settle(&ed, cx);
    ex(&ed, cx, "q");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits,
        ":q on an empty workspace tab must not quit Macros while test.txt is open"
    );
    ed.read_with(cx, |e, _| {
        assert_eq!(e.workspace_tabs.len(), 1);
        assert!(!e.has_buffer("[No Name]"));
        assert_eq!(e.active.name, "test.txt");
    });

    // 2. Empty buffer in a split pane (`:vnew`): `:q` collapses the split and
    //    kills `[No Name]` without exiting Macros.
    ex(&ed, cx, "vnew");
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.layout.leaves().len(), 2);
        assert_eq!(e.active.name, "[No Name]");
    });
    ex(&ed, cx, "q");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits,
        ":q on an empty split pane must not quit Macros while test.txt is open"
    );
    ed.read_with(cx, |e, _| {
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(!e.has_buffer("[No Name]"));
        assert_eq!(e.active.name, "test.txt");
    });

    // 3. `:qa` still checks all buffers for modifications (E162) and quits
    //    Macros when all buffers are clean even with multiple real buffers open.
    ed.update(cx, |e, cx| {
        let end = e.active.buffer.len();
        e.edit(end..end, "// dirty\n");
        e.new_empty_buffer(cx);
    });
    settle(&ed, cx);
    ex(&ed, cx, "qa");
    cx.run_until_parked();
    assert_eq!(quit_count(cx), base_quits);
    ed.read_with(cx, |e, _| {
        assert!(
            e.status.starts_with("E162:"),
            "expected E162 for modified inactive buffer on :qa, got {:?}",
            e.status
        );
    });
    ed.update(cx, |e, _| {
        for doc in e.docs_mut() {
            doc.modified = false;
        }
    });
    ex(&ed, cx, "qa");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        ":qa must quit Macros when all buffers are clean"
    );

    // 4. Empty buffer as the ONLY real buffer (only internal/placeholder/
    //    companion buffers alongside it): `:q` quits Macros.
    let ed2 = setup(cx, "");
    ed2.update(cx, |e, cx| {
        e.new_empty_buffer(cx);
        e.kill_buffer_named("test.txt", cx);
        e.inactive.push(make_document("*scratch*".into(), None, ""));
        e.inactive
            .push(make_document("*Messages*".into(), None, ""));
        let mut welcome = make_document("*welcome*".into(), None, "");
        welcome.special = Some("welcome-mode".into());
        e.inactive.push(welcome);
        let mut help = make_document("*Help*".into(), None, "");
        help.special = Some("help-mode".into());
        e.inactive.push(help);
    });
    settle(&ed2, cx);
    ex(&ed2, cx, "q");
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 2,
        ":q on an empty buffer with no other real buffers must quit Macros"
    );
}

#[gpui::test]
fn modal_state_shows_abbreviated_tag_in_mode_line_without_echo(cx: &mut TestAppContext) {
    let ed = setup(cx, "hello world\nsecond line\n");
    let first_seg = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            e.mode_line_segments()
                .first()
                .map(|(t, f)| (t.to_string(), f.as_ref().map(|s| s.to_string())))
        })
    };

    // Plain Emacs mode: no modal tag, leads with the modified marker.
    ed.update(cx, |e, cx| e.run_script_blocking("(evil-disable)", cx));
    assert_eq!(first_seg(&ed, cx), Some(("--".into(), None)));

    // Evil states: <N>, <I>, <V>, <L>, <B> in the mode line with per-state faces
    // and no echo status banner.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(evil-mode)", cx);
        e.status = SharedString::default();
    });
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<N>  ".into(), Some("evil-normal".into())))
    );
    ed.update(cx, |e, cx| e.evil_insert_state(cx));
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<I>  ".into(), Some("evil-insert".into())))
    );
    assert!(ed.read_with(cx, |e, _| e.status.is_empty()));

    ed.update(cx, |e, cx| e.evil_visual_state(cx));
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<V>  ".into(), Some("evil-visual".into())))
    );
    assert!(ed.read_with(cx, |e, _| e.status.is_empty()));

    ed.update(cx, |e, cx| e.evil_visual_line_state(cx));
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<L>  ".into(), Some("evil-visual".into())))
    );
    ed.update(cx, |e, cx| e.evil_visual_block_state(cx));
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<B>  ".into(), Some("evil-visual".into())))
    );
    ed.update(cx, |e, cx| e.evil_normal_state(cx));
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<N>  ".into(), Some("evil-normal".into())))
    );

    // Helix states: <N>, <S> (toggle extend via `v`), <I>, back to <N> — none
    // of them populate the echo bar.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(helix-mode)", cx);
        e.status = SharedString::default();
    });
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<N>  ".into(), Some("evil-normal".into())))
    );
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(helix-toggle-extend)", cx);
    });
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<S>  ".into(), Some("evil-visual".into())))
    );
    assert!(
        ed.read_with(cx, |e, _| e.status.is_empty()),
        "Helix select mode must not pop the bottom echo bar"
    );
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(helix-insert-before)", cx);
    });
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<I>  ".into(), Some("evil-insert".into())))
    );
    assert!(ed.read_with(cx, |e, _| e.status.is_empty()));

    ed.update(cx, |e, cx| {
        e.run_script_blocking("(helix-normal-state)", cx);
    });
    assert_eq!(
        first_seg(&ed, cx),
        Some(("<N>  ".into(), Some("evil-normal".into())))
    );
}

#[gpui::test]
fn helix_paste_read_only_blank_line_narrowed_and_utf8(cx: &mut TestAppContext) {
    // 1. Read-only guard: `p` and `P` refuse without modifying text or selections.
    let ed = headless_editor(cx, KeyStyle::Helix, "hello world\n");
    ed.update(cx, |e, cx| {
        e.kill_ring.push("PASTED".into());
        e.active.read_only = true;
        e.set_selections(vec![(0, 0)], cx);
    });
    ed.update(cx, |e, cx| e.helix_paste(true, cx));
    assert_eq!(text(&ed, cx), "hello world\n");
    assert_eq!(ed.read_with(cx, |e, _| e.all_selections()), vec![(0, 0)]);
    assert!(
        ed.read_with(cx, |e, _| e.status.starts_with("Buffer is read-only")),
        "expected read-only refusal"
    );
    ed.update(cx, |e, cx| {
        e.status = SharedString::default();
        e.helix_paste(false, cx);
    });
    assert_eq!(text(&ed, cx), "hello world\n");
    assert_eq!(ed.read_with(cx, |e, _| e.all_selections()), vec![(0, 0)]);
    assert!(
        ed.read_with(cx, |e, _| e.status.starts_with("Buffer is read-only")),
        "expected read-only refusal"
    );

    // 2. Pasting a real blank line (`"\n"`) selects the pasted newline rather than collapsing empty.
    let ed = headless_editor(cx, KeyStyle::Helix, "\nhello\n");
    ed.update(cx, |e, cx| {
        e.kill_ring.push("\n".into());
        e.set_selections(vec![(1, 1)], cx);
        e.helix_paste(true, cx);
    });
    assert_eq!(text(&ed, cx), "\nhello\n\n");
    assert_eq!(ed.read_with(cx, |e, _| e.all_selections()), vec![(7, 8)]);

    // 3. Narrowed line-wise paste when narrowed region has no trailing newline.
    let ed = headless_editor(cx, KeyStyle::Helix, "TOP\nmid1\nmid2\nBOT\n");
    ed.update(cx, |e, cx| {
        e.kill_ring.push("mid1\n".into());
        e.narrow_to(4, 13, cx); // "mid1\nmid2"
        e.set_selections(vec![(9, 9)], cx); // "mid2"
        e.helix_paste(true, cx);
        e.widen(cx);
    });
    assert_eq!(text(&ed, cx), "TOP\nmid1\nmid2\nmid1\nBOT\n");

    // 4. UTF-8 multibyte EOF without trailing newline.
    let ed = headless_editor(cx, KeyStyle::Helix, "αβγ\nδεζ");
    ed.update(cx, |e, cx| {
        e.kill_ring.push("αβγ\n".into());
        let line2 = e.active.buffer.line_range(1).start;
        e.set_selections(vec![(line2, line2)], cx);
        e.helix_paste(true, cx);
    });
    assert_eq!(text(&ed, cx), "αβγ\nδεζ\nαβγ");
}

#[gpui::test]
fn helix_shift_lines_multicursor_read_only_and_narrowed(cx: &mut TestAppContext) {
    // 1. Multi-cursor `>` and `<` shift every cursor's line in one undo group.
    let ed = headless_editor(cx, KeyStyle::Helix, "foo\nbar\nbaz\n");
    ed.update(cx, |e, cx| {
        e.set_selections(vec![(0, 0), (4, 4)], cx);
        e.shift_lines(1, cx);
    });
    assert_eq!(text(&ed, cx), "    foo\n    bar\nbaz\n");
    assert_eq!(
        ed.read_with(cx, |e, _| e.all_selections()),
        vec![(4, 4), (12, 12)]
    );
    ed.update(cx, |e, cx| e.shift_lines(-1, cx));
    assert_eq!(text(&ed, cx), "foo\nbar\nbaz\n");
    assert_eq!(
        ed.read_with(cx, |e, _| e.all_selections()),
        vec![(0, 0), (4, 4)]
    );
    // Undo of `<` restores both indented lines in a single undo step.
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::Undo, cx));
    assert_eq!(text(&ed, cx), "    foo\n    bar\nbaz\n");

    // 2. Read-only guard: `>` / `<` refuse without moving point or modifying text.
    let ed = headless_editor(cx, KeyStyle::Helix, "  foo\n  bar\n");
    ed.update(cx, |e, cx| {
        e.active.read_only = true;
        e.set_selections(vec![(0, 0)], cx);
        e.shift_lines(1, cx);
    });
    assert_eq!(text(&ed, cx), "  foo\n  bar\n");
    assert_eq!(ed.read_with(cx, |e, _| e.all_selections()), vec![(0, 0)]);
    assert!(
        ed.read_with(cx, |e, _| e.status.starts_with("Buffer is read-only")),
        "expected read-only refusal"
    );

    // 3. Narrowed counted `3>` clamps to the narrowed region (doesn't touch BOT).
    let ed = headless_editor(cx, KeyStyle::Helix, "TOP\nmid1\nmid2\nBOT\n");
    ed.update(cx, |e, cx| {
        e.narrow_to(4, 14, cx); // "mid1\nmid2\n"
        e.set_selections(vec![(4, 4)], cx);
        e.prefix_count = 5;
        e.shift_lines(1, cx);
        e.prefix_count = 1;
        e.widen(cx);
    });
    assert_eq!(text(&ed, cx), "TOP\n    mid1\n    mid2\nBOT\n");
}
