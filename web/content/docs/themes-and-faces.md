---
title: Themes & faces
description: Load themes, set faces, and control the line-number gutter and other chrome.
---

# Themes & faces

Macros styles text through **faces** (named foreground/background/weight bundles) and bundles them into **themes**. Both are Scheme, so you can load a theme, tweak individual faces, or write a theme of your own.

## Loading a theme

```scheme
(load-theme "macros-dark")   ; built-in themes live in scheme/themes/*.scm
```

Put `load-theme` in your `init.scm` (it accepts either a string or a `'symbol`), or switch themes live in **Settings › Appearance › Color Theme** (<kbd>Cmd-,</kbd> / <kbd>Ctrl-,</kbd>). The two built-in themes are `"macros-light"` and `"macros-dark"`; the default config loads `"macros-dark"`.

## Setting faces

Override or define a face with `set-face`:

```scheme
;; Tweak a single face after loading a theme.
(set-face "comment" "#7a8a6a")
```

Faces are referenced by name throughout the editor — syntax categories, diff lines, headings, diagnostics severities, and the rainbow-delimiter palette are all faces. A theme that doesn't define a particular face falls back to the default foreground, so partial themes are fine.

## Face attributes

Beyond a foreground color, a face can carry extra attributes. Each is its own call, so set them after `set-face`:

```scheme
(set-face-bold "occur-match" #t)                  ; bold weight
(set-face-underline "link" #t)                    ; straight underline
(set-face-wavy "spell-error" #t)                  ; wavy underline (colors only the squiggle)
(set-face-background "plot-heat-3-bg" "#277f8e")  ; background painted behind the text
(set-face-font "plot-series-0" "Macros Plot")     ; font family for text under the face
```

A face with **only** a background (no `set-face` color) keeps the text color it lands on, so it can be layered under another face. The bundled **Macros Plot** font holds the [text chart](/docs/plotting) glyphs (braille, blocks, `■`) at exactly the editor font's cell width; the built-in themes point the `plot-*` faces at it.

Like colors, theme-owned face attributes are reset by `load-theme`, so a theme file should declare every attribute it relies on; custom and module-defined faces are preserved.

## The overlay-face layer

Some features paint **overlay faces** — sub-line color spans layered on top of the buffer. [Rainbow delimiters](/docs/rainbow-delimiters), LSP semantic tokens, [Org](/docs/org-mode) heading colors, and Magit diff accents all share this one layer. Two features that both want it in the same buffer will fight, so enable just one per buffer (e.g. disable rainbow for a buffer where you turn on semantic tokens).

## Line numbers & chrome

The display chrome is controlled with options (see [Configuration](/docs/configuration)):

```scheme
(set-option "line-numbers"       #t)     ; gutter (per major mode)
(set-option "diagnostics-gutter" #t)     ; LSP severity dots in the gutter
(set-option "magit-gutter"       #t)     ; git diff bars in the gutter
(set-option "scroll-bar"         #t)
(set-option "mode-line-position" "top")  ; "top" (per-pane header bar with split/collapse/close buttons) or "bottom" (classic mode line)
(set-option "buffer-bevel"       #f)     ; rounded, beveled buffer & minibuffer cards (off by default)
(set-option "liquid-glass"       #t)     ; translucent glass chrome & frosted floating overlays
;; (set-option "title-bar-opacity" 0.8)  ; title-bar & outer chrome opacity (0.0–1.0, or #f / "auto" for platform default)
(set-option "hl-line"            #f)     ; highlight the current line (per major mode)
(set-option "word-wrap"          #t)     ; soft-wrap long lines (per major mode)
(set-option "split-action"       "term") ; per-mode header split action ("term" | "same" | "new" | "scratch" | command)
(set-option "cursor-style"       "auto") ; "auto" | "bar" | "block"
(set-option "cursor-blink"       #t)     ; blink cursor while idle ("cursor-blink-interval" in ms)
```

Line numbers are a per-mode option — toggle the current mode live with <kbd>M-x</kbd> `line-numbers-mode`, or scope it to one mode:

```scheme
(set-option "line-numbers:dired-sidebar-mode" #f)
```

`scroll-bar-mode` toggles the scroll bar live, and `buffer-bevel-mode` toggles beveled buffer cards. For the mode line, `toggle-mode-line-position` switches between each pane's top header bar (default) and the classic bottom mode line. Most of these controls are also available in **Settings › Appearance**.

Themes can also style the outer window chrome, title-bar hover pills, split dividers, and beveled buffer cards with `title-bar-bg`, `title-bar-active-bg`, `title-bar-fg`, `title-bar-pill-bg`, `title-bar-pill-border`, `window-divider`, `buffer-bevel-outer`, and `buffer-bevel-inner` (all optional, with automatic fallbacks). Use `(set-option "title-bar-opacity" 0.0–1.0)` (or **Settings › Appearance › Title Bar Opacity**) to override the title-bar and outer chrome opacity across the full `0.0` (transparent) to `1.0` (opaque) range — or pass `#f` / `"auto"` to return to the platform default.

## Mode line & buffer header

When `mode-line-position` is `"top"` (the default), each split pane gets a structured, width-responsive header bar:

- **Left (identity)**: buffer icon (drag handle when split), tinted modal badge (`NORMAL` / `INSERT` / `VISUAL` when Evil or Helix is active), medium-weight buffer name with ellipsis truncation, read-only lock icon, and an amber modified dot (`●` — clean buffers show nothing).
- **Right (context & status)**: colored diagnostic error/warning counts (omitting zeros), alert pills (`Narrow`, `Ovwrt`, active debugger / grid filters), contextual items (LSP indexing progress, grid cursor/range, shell environment, custom slots), project name and git branch (with branch icon and truncation), muted major/minor modes, and an idle `LSP` ready indicator — followed by a hairline divider and pane actions.
- **Responsive splits**: as a split pane narrows, the header progressively sheds lower-priority metadata across four width tiers (`>= 680px`, `460–680px`, `300–460px`, `< 300px`), compacts the modal badge (`NORMAL` → `NOR` → `N`), dims unfocused split headers, and hover-reveals secondary split/zoom buttons on unfocused or narrow splits. Hovering the buffer name always shows the full summary tooltip (path, project, git branch, modes, LSP) even when shed.

Switch to `(set-option "mode-line-position" "bottom")` (or <kbd>M-x</kbd> `toggle-mode-line-position`) for the classic single bottom Emacs mode line; it renders the same `*mode-line-format*` verbatim with `(ml-align-right)` separating left and right spans.

### Customizing the mode line in Scheme

Both the top pane header and the bottom mode line are driven in exact order by `*mode-line-format*` (defined in `scheme/modeline.scm`):

| Helper | Purpose |
| --- | --- |
| `(ml-field 'name)` / `(ml-field* 'name face prefix suffix)` | Live editor field: `'evil-mode`, `'modified`, `'buffer-name`, `'modes`, `'diagnostics`, `'lsp`, `'grid`, `'grid-cell`, `'grid-filter`, `'shell-env` |
| `(ml-slot "key")` / `(ml-slot* "key" face prefix suffix)` | Named slot updated via `(set-mode-line-slot "key" "value")` (built-ins: `"project"`, `"git"`, `"lsp-progress"`, `"multiplexer-focus"`, `"dap"`) |
| `(ml-text "str")` / `(ml-text* "str" face)` | Static text span |
| `(ml-align-right)` | Split left-aligned items from right-aligned items (like Emacs `mode-line-format-right-align`) |
| `(ml-priority prio seg)` | Top-header responsive shedding priority: `'always` (`<300px+`), `'high` (`>=300px`), `'medium` (`>=460px`), or `'low` (`>=680px`) |
| `(ml-style style seg)` | Top-header visual style: `'auto`, `'title`, `'pill`, `'text`, `'muted`, or `'git` |
| `(set-mode-line-format list)` | Replace `*mode-line-format*` and apply it live |
| `(mode-line-add-segment seg)` | Append a segment to the right group (idempotent) |
| `(mode-line-add-left-segment seg)` | Insert a segment into the left group before `(ml-align-right)` (idempotent) |

```scheme
;; Add a high-priority tinted pill for a custom slot on the right:
(mode-line-add-segment
  (ml-priority 'high
    (ml-style 'pill (ml-slot* "agent" "evil-insert" "  " ""))))
(set-mode-line-slot "agent" "claude")

;; Or replace the layout completely — e.g. move git branch to the left and hide modes:
(set-mode-line-format
  (list (ml-field* 'evil-mode "" "" "  ")
        (ml-field 'modified)
        (ml-field 'buffer-name)
        (ml-priority 'high (ml-slot* "git" "magit-branch" "  git:" ""))
        (ml-align-right)
        (ml-field* 'diagnostics "" "  " "")
        (ml-field* 'lsp "" "  lsp " "")))
```

## Rainbow palette

The rainbow-delimiter colors are registered as faces `rainbow-1` … `rainbow-N`, so a theme can style them and you can change the palette directly — see [Rainbow & tree-sitter](/docs/rainbow-delimiters).
