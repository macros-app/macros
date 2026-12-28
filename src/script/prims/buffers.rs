//! Buffer and window primitives: names, files, buffer-locals and window
//! layout.

use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue,
        buffers,
        buffer_paths,
        tab_groups,
        mode_parents,
        snapshot,
        ..
    } = ctx;
    reg.section(Section::Buffers);
    {
        // Read-side bridge: Scheme can query the open buffers (for pickers).
        let shared = buffers.clone();
        reg.register_fn("buffer-names", move || -> Vec<String> {
            shared.lock().unwrap().clone()
        });
    }
    {
        // `(buffer-file-name-of name)` → that buffer's absolute file path, or ""
        // if the buffer has no file (or doesn't exist). Unlike `buffer-file-name`
        // (active buffer only), this resolves any open buffer by name.
        let shared = buffer_paths.clone();
        reg.register_fn("buffer-file-name-of", move |name: String| -> String {
            shared
                .lock()
                .unwrap()
                .get(&name)
                .cloned()
                .unwrap_or_default()
        });
    }
    // `(switch-to-buffer name)` — switch the active pane to an existing buffer
    // named `name` (shifting to its tab group when shown elsewhere).
    register_unary(
        reg,
        queue,
        "switch-to-buffer",
        EditorCommand::SwitchToBufferNamed,
    );
    {
        // `(tab-groups)` → ordered list of workspace tab groups:
        // `((id label active? (buf1 buf2 …)) …)`.
        let shared = tab_groups.clone();
        let to_steel = |g: &TabGroupSnap| -> SchemeValue {
            let bufs: Vec<SchemeValue> = g
                .buffers
                .iter()
                .map(|b| SchemeValue::String(b.clone()))
                .collect();
            SchemeValue::List(vec![
                SchemeValue::Int(g.id as i64),
                SchemeValue::String(g.label.clone()),
                SchemeValue::Bool(g.active),
                SchemeValue::List(bufs),
            ])
        };
        reg.register_fn("tab-groups", move || -> SchemeValue {
            let groups = shared.lock().unwrap();
            let list: Vec<SchemeValue> = groups.iter().map(to_steel).collect();
            SchemeValue::List(list)
        });
    }
    {
        // `(current-tab-group)` → `(id label active? (buf1 buf2 …))` for the
        // currently focused tab group, or `#f` when none is published.
        let shared = tab_groups.clone();
        reg.register_fn("current-tab-group", move || -> SchemeValue {
            let groups = shared.lock().unwrap();
            match groups.iter().find(|g| g.active).or_else(|| groups.first()) {
                Some(g) => {
                    let bufs: Vec<SchemeValue> = g
                        .buffers
                        .iter()
                        .map(|b| SchemeValue::String(b.clone()))
                        .collect();
                    SchemeValue::List(vec![
                        SchemeValue::Int(g.id as i64),
                        SchemeValue::String(g.label.clone()),
                        SchemeValue::Bool(g.active),
                        SchemeValue::List(bufs),
                    ])
                }
                None => SchemeValue::Bool(false),
            }
        });
    }
    {
        // `(buffer-tab-group name)` → workspace tab group id containing `name`
        // (preferring the active tab group when shown in multiple), or `#f`.
        let shared = tab_groups.clone();
        reg.register_fn("buffer-tab-group", move |name: String| -> SchemeValue {
            let groups = shared.lock().unwrap();
            let hit = groups
                .iter()
                .find(|g| g.active && g.buffers.iter().any(|b| b == &name))
                .or_else(|| {
                    groups
                        .iter()
                        .find(|g| g.buffers.iter().any(|b| b == &name))
                });
            match hit {
                Some(g) => SchemeValue::Int(g.id as i64),
                None => SchemeValue::Bool(false),
            }
        });
    }
    // `(switch-to-buffer-in-tab-group id name)` — shift to workspace tab group
    // `id` (if different from the focused group) and focus/show `name` there.
    register_cmd!(
        reg,
        queue,
        "switch-to-buffer-in-tab-group",
        (id: isize, name: String) => EditorCommand::SwitchToBufferInTabGroup {
            tab_group_id: id.max(0) as u64,
            name,
        }
    );
    // `(switch-tab-group id)` — switch directly to workspace tab group `id`.
    register_cmd!(
        reg,
        queue,
        "switch-tab-group",
        (id: isize) => EditorCommand::SwitchTabGroup(id.max(0) as u64)
    );
    // `(close-tab-group id)` — close workspace tab group `id`.
    register_cmd!(
        reg,
        queue,
        "close-tab-group",
        (id: isize) => EditorCommand::CloseTabGroupById(id.max(0) as u64)
    );
    // `(edit-file-text path callback)` — read-modify-write a file that a buffer
    // may be visiting. Calls Steel fn `callback` with `path` and the file's
    // current text — the visiting buffer's text when a buffer has it open, so
    // its unsaved edits are included — and the callback answers with
    // `(set-file-text path new-text)`. The callback may be run again (on fresh
    // text) if the text changes in between, so it should only compute.
    register_binary(
        reg,
        queue,
        "edit-file-text",
        |path, Callback(callback)| EditorCommand::EditFileText { path, callback },
    );
    // `(set-file-text path text)` — the answer to `edit-file-text`: puts `text`
    // into the buffer visiting `path` (one undoable edit, left for the user to
    // save), or atomically rewrites the file when no buffer has it open. Never
    // writes a file underneath its buffer, where the next save would lose it.
    register_binary(reg, queue, "set-file-text", |path, text| {
        EditorCommand::SetFileText { path, text }
    });
    // `(kill-buffer-named name)` — kill the buffer named `name` immediately.
    register_unary(
        reg,
        queue,
        "kill-buffer-named",
        EditorCommand::KillBufferNamed,
    );
    // `(kill-buffer-and-window-named name)` — kill the buffer named `name` and
    // close its pane if other panes remain.
    register_unary(
        reg,
        queue,
        "kill-buffer-and-window-named",
        EditorCommand::KillBufferAndWindowNamed,
    );
    // `(retarget-file-buffers old new)`: after moving `old` to `new` on disk,
    // point every buffer visiting `old` (or a file under it) at the new path.
    register_binary(
        reg,
        queue,
        "retarget-file-buffers",
        EditorCommand::RetargetFileBuffers,
    );
    // `(set-major-mode mode)` — switch the active buffer's major mode to `mode`.
    register_unary(reg, queue, "set-major-mode", EditorCommand::SetMajorMode);
    // `(register-mode name parent language)` — register a mode definition
    // (derivation parent + language; "" means none). Queued: it is installed
    // when the command applies, before any later set-major-mode. The parent
    // edge is also recorded right away in the engine-side map behind
    // `mode-parent`, normalized like ModeRegistry::register.
    {
        let parents = mode_parents.clone();
        register_ternary(
            reg,
            queue,
            "register-mode",
            move |name: String, parent: String, language| {
                let edge = (!parent.is_empty() && parent != "fundamental").then(|| parent.clone());
                parents.lock().unwrap().insert(name.clone(), edge);
                EditorCommand::RegisterMode {
                    name,
                    parent,
                    language,
                }
            },
        );
    }
    {
        // `(mode-parent name)` → the mode a registered major mode derives
        // from: its parent, "fundamental" for a root mode (every major mode
        // sits on the fundamental base), #f for fundamental itself or a mode
        // never registered. mode-local.scm's explicit form walks this chain.
        let parents = mode_parents.clone();
        reg.register_fn("mode-parent", move |name: String| -> SchemeValue {
            if name == "fundamental" {
                return SchemeValue::Bool(false);
            }
            match parents.lock().unwrap().get(&name) {
                None => SchemeValue::Bool(false),
                Some(parent) => {
                    SchemeValue::String(parent.as_deref().unwrap_or("fundamental").to_string())
                }
            }
        });
    }
    // `(register-minor-mode-def name lighter init-value)` — register a minor
    // mode's lighter/init-value ("" lighter = none). Named `-def` to avoid
    // the Scheme-level register-minor-mode (describe-mode's listing).
    register_ternary(
        reg,
        queue,
        "register-minor-mode-def",
        |name, lighter, init_value| EditorCommand::RegisterMinorMode {
            name,
            lighter,
            init_value,
            global: false,
        },
    );
    // `(register-global-minor-mode-def name lighter init-value)` — the same
    // for a `:global` minor mode (one editor-wide state).
    register_ternary(
        reg,
        queue,
        "register-global-minor-mode-def",
        |name, lighter, init_value| EditorCommand::RegisterMinorMode {
            name,
            lighter,
            init_value,
            global: true,
        },
    );
    // `(register-globalized-minor-mode name mode turn-on)` — the per-buffer
    // TURN-ON wiring behind `define-globalized-minor-mode`.
    register_ternary(
        reg,
        queue,
        "register-globalized-minor-mode",
        |name, mode, Callback(turn_on)| EditorCommand::RegisterGlobalizedMinorMode {
            name,
            mode,
            turn_on,
        },
    );
    // `(enable-minor-mode name)` — enable minor mode `name` on the active buffer.
    register_unary(
        reg,
        queue,
        "enable-minor-mode",
        EditorCommand::EnableMinorMode,
    );
    // `(disable-minor-mode name)` — disable minor mode `name` on the active buffer.
    register_unary(
        reg,
        queue,
        "disable-minor-mode",
        EditorCommand::DisableMinorMode,
    );
    // `(add-auto-mode-impl pattern mode)` — a user auto-mode entry. Queued;
    // consulted by open_file before the built-in extension detection. Named
    // `-impl` to avoid colliding with the Scheme-level add-auto-mode wrapper.
    register_binary(reg, queue, "add-auto-mode-impl", |pattern, mode| {
        EditorCommand::AddAutoMode { pattern, mode }
    });
    // `(open-file path)` — visit `path` asynchronously in a buffer.
    register_unary(reg, queue, "open-file", EditorCommand::OpenFile);
    // `(open-file-other-window path)` — visit `path` in another pane (splitting
    // if only one pane is open).
    register_unary(
        reg,
        queue,
        "open-file-other-window",
        EditorCommand::OpenFileOtherWindow,
    );
    // `(write-file-impl path)` — save the active buffer as `path` and visit it
    // (backing primitive for `write-file` in files.scm).
    register_unary(reg, queue, "write-file-impl", EditorCommand::WriteFile);
    // `(rename-buffer-impl name)` — rename the active buffer to an unused `name`.
    register_unary(
        reg,
        queue,
        "rename-buffer-impl",
        EditorCommand::RenameBuffer,
    );
    // `(insert-file-impl path)` — insert the contents of `path` at point.
    register_unary(reg, queue, "insert-file-impl", EditorCommand::InsertFile);
    // `(find-file-other-window-impl path)` — visit `path` in another window (`C-x 4 f`).
    register_unary(
        reg,
        queue,
        "find-file-other-window-impl",
        EditorCommand::FindFileOtherWindow,
    );
    // `(switch-to-buffer-other-window-impl name)` — show buffer `name` in another window (`C-x 4 b`).
    register_unary(
        reg,
        queue,
        "switch-to-buffer-other-window-impl",
        EditorCommand::SwitchToBufferOtherWindow,
    );
    // `(display-buffer-impl name)` — display buffer `name` in another window without selecting it.
    register_unary(
        reg,
        queue,
        "display-buffer-impl",
        EditorCommand::DisplayBuffer,
    );
    // `(select-window id)` — focus pane `id` in the active tab group.
    register_unary(reg, queue, "select-window", EditorCommand::SelectWindow);
    // `(move-window-to-split source target side)` — move pane `source` to split
    // pane `target` along `side` ("left", "right", "top", or "bottom").
    register_cmd!(
        reg,
        queue,
        "move-window-to-split",
        (source: isize, target: isize, side: String) => EditorCommand::MoveWindowToSplit {
            source: source.max(0) as usize,
            target: target.max(0) as usize,
            zone: side,
        }
    );
    // Any real number (an integer like `1` included); clamped when applied.
    register_unary(
        reg,
        queue,
        "split-window-right-ratio",
        |ratio: SchemeValue| {
            let r = steel_f64(&ratio).filter(|v| v.is_finite()).unwrap_or(0.5);
            EditorCommand::SplitWindowRightRatio(r)
        },
    );
    {
        // `(window-list)` → pane ids in cycle order; `(selected-window)` → the
        // focused pane id. Read bridges over the snapshot.
        register_snapshot_read(reg, snapshot, "window-list", |s| s.windows.clone());
        register_snapshot_read(reg, snapshot, "selected-window", |s| s.selected_window);
        // `(window-zoomed?)` → `#t` if a pane is zoomed in the active tab group.
        register_snapshot_read(reg, snapshot, "window-zoomed?", |s| {
            s.zoomed_window.is_some()
        });
        // `(zoomed-window)` → the zoomed pane id in the active tab group, or -1.
        register_snapshot_read(reg, snapshot, "zoomed-window", |s| {
            s.zoomed_window.map_or(-1isize, |id| id as isize)
        });
        {
            // `(get-buffer-window name)` → the pane id displaying buffer `name`,
            // or -1 if it isn't shown in any window (Emacs's `get-buffer-window`).
            let shared = snapshot.clone();
            reg.register_fn("get-buffer-window", move |name: String| -> isize {
                shared
                    .load()
                    .window_buffers
                    .iter()
                    .find(|(_, b)| *b == name)
                    .map_or(-1, |(id, _)| *id as isize)
            });
        }
        // `(visible-lines)` → (first-line last-line) currently on screen.
        register_snapshot_read(reg, snapshot, "visible-lines", |s| {
            let (a, b) = s.visible_lines;
            vec![a, b]
        });
        // `(window-cursor-row)` → 0-based screen row of the cursor in the active window.
        register_snapshot_read(reg, snapshot, "window-cursor-row", |s| {
            s.cursor_screen_row as i64
        });
    }
    // `(buffer-local-set key value)` — set buffer-local variable `key` on the active buffer.
    register_binary(reg, queue, "buffer-local-set", |key, value| {
        EditorCommand::BufferLocalSet { key, value }
    });
    {
        // Value of buffer-local `key` on the active buffer, or "".
        let shared = snapshot.clone();
        reg.register_fn("buffer-local-get", move |key: String| -> String {
            let snap = shared.load();
            snap.locals
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        });
    }
}
