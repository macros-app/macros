//! MCP Resources (`resources/list`, `resources/templates/list`, `resources/read`).
//!
//! Exposes static guides (`macros://guides/cookbook`, `macros://guides/plotting`)
//! plus live editor state snapshots (`macros://theme`, `macros://layout`,
//! `macros://buffers`, `macros://messages`, and `macros://buffer/{name}`).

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
            "uri": "macros://guides/plotting",
            "name": "plotting",
            "title": "Macros Plotting & Dashboards Guide",
            "description": "Recipes for text charts (bars, stacked bars, lines, scatter, histograms, heatmaps, sparklines, side-by-side layouts), Macros Plot faces, collapsible sections, transient menus, and live dashboards.",
            "mimeType": "text/markdown"
        },
        {
            "uri": "macros://theme",
            "name": "theme",
            "title": "Active Theme & Faces",
            "description": "Live snapshot of the active theme name, dark/light polarity, and every defined face with its fg/bg hex colors, font, and style attributes.",
            "mimeType": "text/plain"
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
        "macros://guides/plotting" => Ok(("text/markdown", PLOTTING_GUIDE.to_string())),
        "macros://theme" => backend
            .theme_palette()
            .map(|text| ("text/plain", text))
            .map_err(|e| (-32603, e)),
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
;; line-faces entries are (line-index face-name); read `macros://theme` for valid faces
(render-buffer "*My Report*" "help-mode"
               "Report Title\n\n- item one\n- item two\n"
               (list (list 0 "tabulated-header")
                     (list 2 "diff-added")))

;; Add an overlay face over a byte range [start, end) in the active buffer
(overlay-set-face 0 12 "diagnostic-warning")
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
(load "/path/to/my-package.scm")
(index-doc-file "/path/to/my-package.scm")
```
"#;

const PLOTTING_GUIDE: &str = r#"# Macros Plotting & Interactive Dashboards Guide

Recipes for building rich text-mode charts and Magit-style live dashboards in Macros (`scheme/plot.scm`, `scheme/lib-section.scm`, `transient`, and `render_plot`).

## Quick Charts Without Scheme (`render_plot` MCP Tool)

For one-off charts, call the structured `render_plot` tool with JSON (`type`, `data`, optional `title`, `width`, `height`, `buffer`, `split: "right" | "below"`, and `terminal_id` / `tab_group_id`). Set `preview_only: true` to inspect the rendered text without opening a buffer.

## Plot Constructors (`scheme/plot.scm`)

Every constructor returns a list of `(text spans)` rows where `spans` are `(start end face)` **UTF-8 byte offsets** into that row.

- **`(plot-sparkline values . opts)`** / **`(plot-sparkline-string values . opts)`** — 1-row `▁…█` sparkline (`'min`, `'max`, `'face`).
- **`(plot-bars items . opts)`** — horizontal bars at ⅛-cell resolution:
  - Simple: `(list (list "web" 250) (list "db" 512))`
  - Per-bar face: `(list (list "ok" 26 "plot-ok") (list "hot" 84 "plot-error"))`
  - Stacked bar: `(list (list "pod-a" (list (list 250 "plot-series-0") (list 120 "plot-series-1"))))`
  - Options: `'width 40`, `'max`, `'face`, `'colors #t`, `'values #t`, `'title`.
- **`(plot-lines series . opts)`** & **`(plot-scatter series . opts)`** — multi-series plots:
  - `series`: `(list y0 y1 …)` or `(list (list "name" (list y0 …)) …)` or `((x y) …)` points.
  - Options: `'width 60`, `'height 12`, `'mode 'braille|'quadrant|'block`, `'x-min`, `'x-max`, `'y-min`, `'y-max`, `'x-ticks ((x label) …)`, `'x-labels (list "t0" "t1" …)`, `'hlines (list (list 70 "plot-warn"))`, `'vlines`, `'title`, `'legend`.
- **`(plot-function fns lo hi . opts)`** & **`(plot-normal mu sigma . opts)`** — continuous curves with optional `'shade (a b)` area fill.
- **`(plot-histogram values . opts)`** — vertical block histogram (`'bins`, `'height`, `'bin-width`, `'min`, `'max`, `'face`, `'title`).
- **`(plot-heatmap matrix . opts)`** — viridis heatmap:
  - `'mode 'cell` (default, robust with any line height) or `'half` (2 rows per line via `▀`).
  - `'values #t` (in `'cell` mode): centers formatted values inside each tile using contrast-tuned `plot-heat-0..7-cell` faces.
  - `'cell-width`, `'row-labels`, `'col-labels`, `'min`, `'max`, `'scale #t`, `'title`.
- **`(plot-beside plot-a plot-b . opts)`** — place two plots side-by-side (`'gap 2`, default), padding heights/widths automatically while preserving every byte span.
- **Custom canvas**: `(textplot-render width height mode ops)` with `("point" x y face)`, `("line" x0 y0 x1 y1 face)`, `("rect" x0 y0 x1 y1 face)`, `("polyline" face (x0 y0 …))`, `("text" col row str face)`.

## Faces & the `"Macros Plot"` Font Rule

Check `macros://theme` for the exact active palette. Always prefer built-in theme faces so dashboards adapt to dark & light themes:
- **Chart faces (bound to `"Macros Plot"` for gapless block/braille tiling)**:
  `plot-series-0`..`plot-series-5`, `plot-ok`, `plot-warn`, `plot-error`, `plot-shade`, `plot-heat-0`..`plot-heat-7`, `plot-heat-0-bg`..`plot-heat-7-bg`, `plot-heat-0-cell`..`plot-heat-7-cell`.
- **Structural / semantic faces**: `plot-title`, `plot-axis`, `plot-label`, `magit-section-heading`, `tabulated-header`, `diff-added`, `diagnostic-warning`, `diagnostic-error`, `comment`, `dim`, `keyword`, `function`, `type`, `constant`, `string`.
- If you define a custom face for inline `textplot-hbar` / sparklines, also call `(set-face-font "my-bar" "Macros Plot")` so block glyphs align seamlessly.

## Collapsible Dashboards, Decorations, & Modal Keys

```scheme
;; 1. Build a collapsible dashboard with lib-section + plot-section-emit
(section-begin)
(section-line "CLUSTER OVERVIEW" "plot-title")
(section-open 'nodes "▾ Nodes (3)" "magit-section-heading")
  (plot-section-emit
    (plot-beside
      (plot-bars (list (list "main" 26 "plot-ok") (list "edge" 82 "plot-error")) 'width 20 'max 100 'title "CPU %")
      (plot-bars (list (list "main" 68 "plot-warn") (list "edge" 41 "plot-ok")) 'width 20 'max 100 'title "MEM %")))
(section-close 'nodes)
(section-render "*my-dash*" "my-dash")
(set-major-mode "my-dash")
(set-special-mode "my-dash")

;; 2. Visual polish: scaled title, gutter status dots, and bundled SVG icons
(set-line-scale 0 1.35)
(set-gutter-dot 2 "plot-ok")
;; Bundled icons for set-line-icon / add-line-icon:
;; braces, chevron-down, chevron-right, copy, file, file-code, file-text,
;; folder, folder-open, globe, grid, image, laptop, layers, lock, menu,
;; minus, move, plus, search, settings-2, square, x, zap-off

;; 3. Bind keys for plain, Evil Normal, and Helix Normal modes
(register-mode "my-dash" "fundamental" "")
(define-key "my-dash" "?" 'my-dash-menu)
(define-key "evil-normal:my-dash" "?" 'my-dash-menu)
(define-key "helix-normal:my-dash" "?" 'my-dash-menu)
```

## Transient Menus & Async Polling

- **Multi-column transient**: `(transient "Title" (list (list "Col 1" (list "g" "Refresh" 'my-refresh)) (list "Col 2" (list "q" "Quit" 'my-quit))))`.
- **Sticky toggle menu**: use `transient-sticky` for checkbox toggles (each command flips a flag, re-renders, and re-opens the menu; `q` calls `(transient-quit)`).
- **Async subprocesses (`make-process`)**: `on-output` is called **once per stdout line with `\n` stripped**. Accumulate lines into a list and join with `(join-lines (reverse lines))` in `on-exit`.
- **Background refresh without stealing focus**: check `(string=? (current-buffer) *my-buf*)` before `section-render`, or mark dirty and re-render in `buffer-select-hook`.
"#;
