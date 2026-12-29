;; Dark theme — the "Cursor Dark" palette (github.com/CedricVerlinden/cursor-dark).
;; Editor/syntax token colors are taken from that VS Code theme; the chrome
;; (mode line, completion popup, selection) is mapped from its workbench colors.
;; A theme is just a set of faces: (set-face "<face>" "#rrggbb[aa]").

;; UI / chrome
(set-face "background" "#18181a")        ; inset buffer background
(set-face "foreground" "#d8dee9")        ; editor.foreground
(set-face "cursor" "#ffffff")            ; editorCursor.foreground
(set-face "region" "#40404099")          ; editor.selectionBackground (translucent gray)
(set-face "mode-line-bg" "#242426")      ; outer chrome status bar
(set-face "mode-line-fg" "#b8b8c0")      ; statusBar.foreground (full opacity for legibility)
(set-face "evil-normal" "#87c3ff")       ; modal mode-line tag (<N>)
(set-face-bold "evil-normal" #t)
(set-face "evil-insert" "#8ec07c")       ; modal mode-line tag (<I>)
(set-face-bold "evil-insert" #t)
(set-face "evil-visual" "#e394dc")       ; modal mode-line tag (<V>/<L>/<B>/<S>)
(set-face-bold "evil-visual" #t)
(set-face "minibuffer-prompt" "#87c3ff")
(set-face "dim" "#64646c")               ; editorLineNumber.foreground
(set-face "ghost" "#5f6672")             ; inline suggestion (ghost text): dimmer than comments, cool tint
;; Window chrome: elevated charcoal shell around the recessed buffer card.
(set-face "title-bar-bg" "#242426")
(set-face "title-bar-fg" "#ccccccb8")
(set-face "title-bar-pill-bg" "#3c3c40")
(set-face "title-bar-pill-border" "#ffffff33")
(set-face "title-bar-tab-accent" "#87c3ff")
;; Buffer card bevel: dark outer groove + subtle lighter inner catchlight.
(set-face "buffer-bevel-outer" "#101012")
(set-face "buffer-bevel-inner" "#343438")

;; Completion popup (corfu-style)
(set-face "completion-bg" "#141414")             ; editorSuggestWidget.background
(set-face "completion-fg" "#d8dee9")
(set-face "completion-selected-bg" "#404040")    ; editorSuggestWidget.selectedBackground
(set-face "completion-selected-fg" "#ffffff")
(set-face "completion-border" "#2a2a2a")         ; editorSuggestWidget.border
(set-face "completion-kind" "#efb080")

;; Helm panel bevel (light top/left edge, dark bottom/right edge). Set both to
;; the panel background for a flat look.
(set-face "helm-bevel-light" "#2a2a2a")
(set-face "helm-bevel-shadow" "#000000")

;; Syntax (font-lock) — Cursor Dark token colors
(set-face "comment" "#6d6d6d")
(set-face "string" "#e394dc")
(set-face "keyword" "#83d6c5")
(set-face "function" "#e3c893")
(set-face "number" "#ebc88d")
(set-face "constant" "#ebc88d")
(set-face "type" "#efb080")
(set-face "operator" "#d6d6dd")
(set-face "punctuation" "#d6d6dd")
(set-face "variable" "#d6d6dd")
(set-face "bracket" "#7d818a")           ; dimmed structural delimiters

;; LSP feature faces (document highlight, inlay hints, code lens)
(set-face "lsp-highlight" "#ffffff21")   ; editor.wordHighlightBackground
(set-face "lsp-inlay-hint" "#505050")    ; editorInlayHint.foreground
(set-face "lsp-code-lens" "#505050")     ; editorCodeLens.foreground

;; Diagnostics (gutter dots + underlines) — VS Code dark severity colors.
(set-face "diagnostic-error" "#f14c4c")
(set-face "diagnostic-warning" "#cca700")
(set-face "diagnostic-info" "#3794ff")
(set-face "diagnostic-hint" "#3794ff")

;; Semantic-token faces (opt-in via 'semantic-tokens) — mirror the syntax palette,
;; with Cursor Dark's distinct blue namespaces and purple properties.
(set-face "lsp-sem-namespace" "#87c3ff")
(set-face "lsp-sem-type" "#efb080")
(set-face "lsp-sem-class" "#efb080")
(set-face "lsp-sem-struct" "#efb080")
(set-face "lsp-sem-interface" "#efb080")
(set-face "lsp-sem-enum" "#efb080")
(set-face "lsp-sem-typeParameter" "#efb080")
(set-face "lsp-sem-function" "#e3c893")
(set-face "lsp-sem-method" "#e3c893")
(set-face "lsp-sem-macro" "#e3c893")
(set-face "lsp-sem-keyword" "#83d6c5")
(set-face "lsp-sem-variable" "#d6d6dd")
(set-face "lsp-sem-parameter" "#d6d6dd")
(set-face "lsp-sem-property" "#aa9bf5")
(set-face "lsp-sem-string" "#e394dc")
(set-face "lsp-sem-number" "#ebc88d")
(set-face "lsp-sem-comment" "#6d6d6d")
(set-face "lsp-sem-operator" "#d6d6dd")

;; Magit (status buffer). magit.scm sets these same defaults at load time, so a
;; theme that omits them still works; defining them here keeps the magit buffer
;; colorized after a runtime `load-theme` (which resets the palette first).
(set-face "magit-section-heading" "#a6e22e")
(set-face "magit-file" "#e6db74")
(set-face "magit-key" "#66d9ef")
(set-face "magit-added" "#7a9a3a")        ; +line body
(set-face "magit-removed" "#b34a5f")      ; -line body
(set-face "magit-hunk" "#66d9ef")         ; @@ hunk headers
(set-face "magit-context" "#888888")      ; unchanged context
(set-face "magit-group" "#7fb0a8")        ; funcname sub-heading
(set-face "magit-add-marker" "#a6e22e")   ; leading + marker
(set-face "magit-remove-marker" "#f92672"); leading - marker
(set-face "magit-added-dim" "#4e5e34")    ; unchanged text on a modified +line
(set-face "magit-removed-dim" "#6e4651")  ; unchanged text on a modified -line
(set-face "magit-word-added" "#cdee69")   ; changed span on a +line
(set-face "magit-word-removed" "#fc6a8a") ; changed span on a -line
(set-face "magit-label-modified" "#e2c08d")
(set-face "magit-label-new"      "#a6e22e")
(set-face "magit-label-deleted"  "#f92672")
(set-face "magit-label-renamed"  "#66d9ef")
(set-face "magit-label-other"    "#e6db74")
(set-face "magit-hash" "#b58900")         ; commit short hashes
(set-face "magit-header" "#9a9a9a")       ; "Head:" label column
(set-face "magit-branch" "#66d9ef")       ; branch / upstream names
(set-face "hl-line" "#ffffff14")          ; current-line band (translucent white)
(set-face "magit-gutter-added" "#6cae3e")    ; git-gutter added bar
(set-face "magit-gutter-modified" "#c7a23a") ; git-gutter modified bar
(set-face "magit-gutter-removed" "#c1574b")  ; git-gutter deletion mark
(set-face "magit-blame-recent" "#a6e22e")    ; blame < ~1 month
(set-face "magit-blame-mid"    "#b58900")    ; blame < ~1 year
(set-face "magit-blame-old"    "#6a6a6a")    ; blame older
(set-face "magit-blame-line"   "#5c5c5c")    ; inline blame suffix

;; Compilation & diff / ediff faces
(set-face "compilation-error"   "#f92672")
(set-face "compilation-warning" "#e6db74")
(set-face "compilation-info"    "#a6e22e")
(set-face "diff-added"   "#98c379")
(set-face "diff-removed" "#e06c75")
(set-face "ediff-header" "#61afef")

;; Rainbow delimiters (rainbow.scm)
(set-face "rainbow-1" "#e6194b")
(set-face "rainbow-2" "#f58231")
(set-face "rainbow-3" "#ffe119")
(set-face "rainbow-4" "#3cb44b")
(set-face "rainbow-5" "#4363d8")
(set-face "rainbow-6" "#911eb4")
(set-face "rainbow-7" "#f032e6")

;; Org / tabulated / projectile. Each module sets these same defaults at load
;; time, but `load-theme` wipes every face first, so they must live here too or
;; they vanish on a runtime theme switch.
(set-face "org-level-1" "#8ec07c")
(set-face "org-level-2" "#83a598")
(set-face "org-level-3" "#d3869b")
(set-face "org-level-4" "#fabd2f")
(set-face "org-level-5" "#fe8019")
(set-face "org-level-6" "#b8bb26")
(set-face "org-level-7" "#fb4934")
(set-face "org-level-8" "#458588")
(set-face "org-todo" "#fb4934")
(set-face "org-done" "#8ec07c")
(set-face "org-tag" "#83a598")
(set-face "org-priority" "#d3869b")
(set-face "org-meta" "#928374")
(set-face "org-drawer" "#665c54")
(set-face "org-block" "#bdae93")
(set-face "org-table" "#83a598")
(set-face "org-link" "#458588")
(set-face "org-date" "#b16286")
(set-face "org-bold" "#ebdbb2")
(set-face "org-italic" "#d5c4a1")
(set-face "org-verbatim" "#b8bb26")
(set-face "org-code" "#b8bb26")
(set-face "org-checkbox" "#fabd2f")
(set-face "org-checkbox-done" "#8ec07c")
(set-face "org-strike" "#928374")
(set-face "org-underline" "#83a598")
(set-face "org-footnote" "#d3869b")
(set-face "tabulated-header" "#66d9ef")
(set-face "projectile-modeline" "#66d9ef")

;; spell.scm — misspelled-word and grammar squiggles (wavy is an attribute, so it
;; is re-declared here: load-theme wipes attributes along with colors).
(set-face "spell-error" "#f14c4c")
(set-face-wavy "spell-error" #t)
(set-face "grammar-error" "#3794ff")
(set-face-wavy "grammar-error" #t)

;; dap.scm / ui-dap.scm — debugger faces (breakpoint gutter dots, the stopped
;; line, inline locals, the *dap* panel).
(set-face "dap-breakpoint"         "#f14c4c")  ; verified breakpoint dot
(set-face "dap-breakpoint-pending" "#8a6a6a")  ; not (yet) bound by the adapter
(set-face "dap-stopped-line"       "#efb080")  ; line execution stopped on
(set-face "dap-inline"             "#8a8a72")  ; inline locals after the stopped line
(set-face "dap-heading"            "#87c3ff")  ; panel section headings
(set-face "dap-dim"                "#707070")  ; panel de-emphasis

;; occur.scm — *occur* / *grep* result buffers (header, dimmed file:line
;; prefixes, bold match highlight; bold re-declared like the wavy above).
(set-face "occur-header" "#87c3ff")
(set-face "occur-prefix" "#6d6d6d")
(set-face "occur-match" "#ebc88d")
(set-face-bold "occur-match" #t)

;; plot.scm — text charts. Series colors cycle 0…5; heat-0…7 is a viridis-like
;; ramp, each step both a foreground (half-block glyphs) and a `-bg`
;; background (heatmap cells) via set-face-background.
(set-face "plot-series-0" "#87c3ff")
(set-face "plot-series-1" "#efb080")
(set-face "plot-series-2" "#83d6c5")
(set-face "plot-series-3" "#e394dc")
(set-face "plot-series-4" "#ebc88d")
(set-face "plot-series-5" "#f14c4c")
;; Traffic-light severity faces for dashboard bars & sparklines (bound to
;; "Macros Plot" by theme-set-plot-shared-faces so blocks tile cleanly).
(set-face "plot-ok" "#8ec07c")
(set-face "plot-warn" "#ebc88d")
(set-face "plot-error" "#f14c4c")
;; Area under a curve (plot-function / plot-normal 'shade): a dimmer
;; plot-series-0, so the curve drawn over it stays legible.
(set-face "plot-shade" "#3f6488")
(set-face "plot-axis" "#505050")
(set-face "plot-label" "#8a8a8a")
(set-face "plot-title" "#d8dee9")
(set-face-bold "plot-title" #t)
(theme-set-plot-shared-faces)

;; Embedded terminal (term / ansi-term) — the 16 ANSI system colors, mapped
;; onto this theme's palette. 0–7 normal, 8–15 bright; unset ones fall back to
;; a VS Code-style default. `terminal-foreground` / `-background` /
;; `-selection` are also honored (default: foreground / background / region).
(set-face "terminal-color-0"  "#404040")  ; black
(set-face "terminal-color-1"  "#f14c4c")  ; red
(set-face "terminal-color-2"  "#8ec07c")  ; green
(set-face "terminal-color-3"  "#ebc88d")  ; yellow
(set-face "terminal-color-4"  "#87c3ff")  ; blue
(set-face "terminal-color-5"  "#e394dc")  ; magenta
(set-face "terminal-color-6"  "#83d6c5")  ; cyan
(set-face "terminal-color-7"  "#d8dee9")  ; white
(set-face "terminal-color-8"  "#6d6d6d")  ; bright black (fish autosuggestions)
(set-face "terminal-color-9"  "#ff7b7b")  ; bright red
(set-face "terminal-color-10" "#b5e09a")  ; bright green
(set-face "terminal-color-11" "#f5d98f")  ; bright yellow
(set-face "terminal-color-12" "#a8d4ff")  ; bright blue
(set-face "terminal-color-13" "#f0b0ea")  ; bright magenta
(set-face "terminal-color-14" "#a3e6d9")  ; bright cyan
(set-face "terminal-color-15" "#ffffff")  ; bright white
