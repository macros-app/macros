//! MCP Resources (`resources/list`, `resources/templates/list`, `resources/read`).
//!
//! Exposes a static Steel Scheme cookbook (`macros://guides/cookbook`) plus
//! live editor state snapshots (`macros://layout`, `macros://buffers`,
//! `macros://messages`, and the `macros://buffer/{name}` resource template).

use serde_json::{Value, json};

use super::Backend;

/// MCP JSON-RPC error code for Resource Not Found.
pub(super) const RESOURCE_NOT_FOUND_CODE: i64 = -32002;

/// Static + live resource metadata advertised by `resources/list`.
pub(super) fn resource_definitions() -> Value {
    json!([
        {
            "uri": "macros://guides/cookbook",
            "name": "cookbook",
            "title": "Macros Steel Cookbook",
            "description": "Idiomatic Steel Scheme recipes and gotchas for buffers, windows, editing, commands, keybindings, modes, overlays, and live package development.",
            "mimeType": "text/markdown"
        },
        {
            "uri": "macros://layout",
            "name": "layout",
            "title": "Workspace Layout",
            "description": "Live snapshot of all workspace tab groups, split trees, panes (with terminal cwd/title), and unattached buffers.",
            "mimeType": "text/plain"
        },
        {
            "uri": "macros://buffers",
            "name": "buffers",
            "title": "Open Buffers (Grouped)",
            "description": "Live list of open buffers grouped by workspace tab group with status flags.",
            "mimeType": "text/plain"
        },
        {
            "uri": "macros://messages",
            "name": "messages",
            "title": "Messages Log",
            "description": "Recent echo-area messages (*Messages* log), oldest first.",
            "mimeType": "text/plain"
        }
    ])
}

/// Resource templates advertised by `resources/templates/list`.
pub(super) fn resource_template_definitions() -> Value {
    json!([
        {
            "uriTemplate": "macros://buffer/{name}",
            "name": "buffer",
            "title": "Buffer Contents",
            "description": "Live contents and metadata of an open buffer by name (percent-encode reserved characters such as spaces, '#', or '%').",
            "mimeType": "text/plain"
        }
    ])
}

/// Read one resource URI. Returns `Ok((mime_type, text))` or `Err((code, message))`.
pub(super) fn read_resource(
    uri: &str,
    backend: &dyn Backend,
) -> Result<(&'static str, String), (i64, String)> {
    match uri {
        "macros://guides/cookbook" => Ok(("text/markdown", COOKBOOK.to_string())),
        "macros://layout" => backend
            .workspace_layout()
            .map(|text| ("text/plain", text))
            .map_err(|e| (-32603, e)),
        "macros://buffers" => backend
            .list_buffers(true)
            .map(|text| ("text/plain", text))
            .map_err(|e| (-32603, e)),
        "macros://messages" => backend
            .messages(50)
            .map(|text| ("text/plain", text))
            .map_err(|e| (-32603, e)),
        other => {
            if let Some(encoded) = other.strip_prefix("macros://buffer/") {
                let name = percent_decode(encoded);
                if name.is_empty() {
                    return Err((RESOURCE_NOT_FOUND_CODE, format!("unknown resource: {uri}")));
                }
                backend
                    .buffer_text(Some(&name), None, None, false)
                    .map(|text| ("text/plain", text))
                    .map_err(|e| (RESOURCE_NOT_FOUND_CODE, e))
            } else {
                Err((RESOURCE_NOT_FOUND_CODE, format!("unknown resource: {uri}")))
            }
        }
    }
}

/// Percent-decode a URI path segment (`%XX` -> byte), preserving invalid escapes.
pub(super) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

const COOKBOOK: &str = r#"# Macros Steel Scheme Cookbook

Quick recipes and key conventions for driving the live Macros editor and developing Steel Scheme packages via MCP.

## Choosing the Right MCP Tool

- **Inspecting layout & buffers**: Prefer `workspace_layout`, `list_buffers` (with `grouped: true`), `buffer_text` (with `start_line`/`end_line` or `tail_lines`), and `messages` over `eval`.
- **Arranging panes & tab groups**: Prefer `manage_layout` (`split_right`, `split_below`, `close_pane`, `focus_pane`, `toggle_zoom`, `move_pane`, `balance`, `new_tab_group`, `switch_tab_group`, `close_tab_group`). Splits accept `new_buffer: true`, `file`, `buffer`, or `terminal: true`. Pane actions also accept `tab_group_id` and/or `terminal_id` (from `$MACROS_TERM_ID` / `$MACROS_TAB_GROUP_ID`) to run in a specific tab group in the background without stealing focus.
- **Creating/opening/switching/saving/killing/renaming buffers**: Prefer `manage_buffer` (`create`, `open_file`, `switch`, `save`, `kill`, `rename`) when you don't need arbitrary Scheme. `create`, `open_file`, and `switch` also accept `tab_group_id` and/or `terminal_id`.
- **Testing keybindings**: Use `press_keys` (Emacs notation like `"C-x b"` or gpui notation like `"ctrl-x b"`, plus `"quoted text"`).
- **Discovering APIs**: Call `api` (use `category`, `search`, `primitives_only: true`, and `limit` to keep results focused), `describe`, and `apropos`.
- **Scripting & live package dev**: Use `eval` to run Steel Scheme in the live editor.

## Essential Macros Conventions & Gotchas

1. **Byte offsets, 0-based positions**: Buffer positions (`(point)`, `(goto-char pos)`, `(buffer-substring start end)`, `(delete-region start end)`) and overlay ranges are **UTF-8 byte offsets**, not character indices. Lines and columns are 0-based.
2. **Callbacks must be global function names**: Any primitive taking a `callback` (hooks, timers, `read-string`, `completing-read`, `helm`, `edit-file-text`, `make-process`) requires a `'symbol` or `"string"` naming a top-level `(define …)` function — **not** an inline `(lambda …)`.
3. **Editor commands queue during `eval`**: Mutating primitives (`insert`, `switch-to-buffer`, `split-window-right`, `set-option`, `render-buffer`, …) enqueue commands that are applied on the UI thread after `eval` finishes. Read primitives (`point`, `buffer-text`, `buffer-names`, `window-list`) read the snapshot published before `eval` began. To inspect the state *after* a command takes effect, run a second tool call (`buffer_text`, `workspace_layout`, or another `eval`).
4. **Errors from async callbacks and hooks**: Check `messages` (`*Messages*`) whenever a hook, timer, process callback, or `open-file` fails silently.

## Buffers & Windows

```scheme
;; List open buffers and check which pane displays a buffer (-1 if hidden)
(buffer-names)
(get-buffer-window "*scratch*")
(selected-window)
(window-list)

;; Switch to an existing buffer (or create/switch via manage_buffer)
(switch-to-buffer "*scratch*")

;; Open a file in the current pane or another pane
(open-file "/path/to/file.rs")
(open-file-other-window "/path/to/file.rs")

;; Split right with a brand-new empty buffer (like Vim :vnew)
(evil-window-vnew)

;; Split right/below keeping the same buffer, or with a custom ratio (0.1..0.9)
(split-window-right)
(split-window-right-ratio 0.35)
(split-window-below)

;; Move, zoom, balance, or close panes
(select-window 1)
(toggle-window-zoom)
(move-window-to-split 1 0 "bottom") ; side: "left" | "right" | "top" | "bottom"
(balance-windows)
(delete-window)

;; Rename or kill buffers
(rename-buffer-impl "notes.md")
(kill-buffer-named "notes.md")
```

## Reading & Editing Buffer Text

```scheme
;; Inspect current buffer metadata & text
(current-buffer)
(buffer-file-name)
(point)
(buffer-size)
(buffer-substring 0 (min 200 (buffer-size)))

;; Insert, move point, and delete a byte range
(goto-char (buffer-size))
(insert "\nHello from Steel!\n")
(delete-region 0 5)

;; Read-modify-write a file safely (edits open buffer if visiting, else disk)
(define (my-add-header path text)
  (set-file-text path (string-append ";; header\n" text)))
(edit-file-text "/path/to/file.scm" 'my-add-header)
```

## Commands, Keybindings, & Modes

```scheme
;; Define an M-x interactive command and bind it in fundamental mode
(define-command (my-hello)
  (message "Hello from Macros!"))
(define-key "fundamental" "ctrl-c h" 'my-hello)

;; Define a minor mode with a mode-line lighter
(define-minor-mode my-focus-mode
  "Highlight focus state."
  #:lighter " Focus"
  #:init-value #f
  (if my-focus-mode
      (message "Focus mode on")
      (message "Focus mode off")))

;; Define a derived major mode
(define-derived-mode my-notes-mode "fundamental" "MyNotes"
  (message "Entered my-notes-mode"))
```

## Special Buffers, Overlays, & Faces

```scheme
;; Render a read-only special buffer with per-line face highlights
;; line-faces entries are (line-index face-name)
(render-buffer "*My Report*" "help-mode"
               "Report Title\n\n- item one\n- item two\n"
               (list (list 0 "tabulated-header")
                     (list 2 "success")))

;; Add an overlay face over a byte range [start, end) in the active buffer
(add-overlay-face 0 12 "warning")
(clear-overlay-faces)
```

## Hooks, Timers, & Live Package Development

```scheme
;; Register a named hook function (never pass an anonymous lambda)
(define (on-my-save)
  (message (string-append "Saved " (current-buffer))))
(add-hook "after-save-hook" 'on-my-save)

;; One-shot timer (milliseconds)
(define (my-delayed-ping)
  (message "Timer fired!"))
(run-with-timer 500 'my-delayed-ping)

;; Reload a package file live during development and re-index its docs
(load-file "/path/to/my-package.scm")
(index-doc-file "/path/to/my-package.scm")
```
"#;
