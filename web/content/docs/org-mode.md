---
title: Org mode
description: Headings, TODOs, agenda, capture, tables, and babel — a full org-mode in Scheme.
---

# Org mode

Macros implements **Org mode** entirely in Scheme on the editor primitives. Opening a `.org` file activates it automatically (via `find-file-hook`), turning on fontification and the `org-mode` keymap (`*scratch*` also starts in `org-mode`).

It's built in five independently useful layers:

1. **Fontification + visibility cycling** — colored headings you fold and unfold.
2. **Structure editing** — TODO/tag/priority cycling, promote/demote, move subtree, insert heading, toggle checkbox.
3. **An Org AST parser** (`org-parse`) that both export and the agenda consume.
4. **Agenda + capture** across a set of `.org` files.
5. **Tables** (alignment, text charts) and **babel** (executing source blocks).

## Visibility & headings

| Key | Command | Action |
| --- | --- | --- |
| <kbd>Tab</kbd> | `org-tab` | Context-aware: cycle heading visibility (folded → children → subtree) or advance table cell |
| <kbd>S-Tab</kbd> | `org-shift-tab` | Context-aware: cycle whole buffer (overview → contents → show-all) or previous table cell |
| <kbd>M-Enter</kbd> | `org-meta-return` | Insert a sibling heading (or list item) |
| <kbd>M-←</kbd> / <kbd>M-→</kbd> | `org-meta-left` / `org-meta-right` | Promote / demote a heading (or move table column) |
| <kbd>M-↑</kbd> / <kbd>M-↓</kbd> | `org-meta-up` / `org-meta-down` | Move a subtree up / down (or move table row) |
| <kbd>C-k</kbd> | `org-kill-line` | Kill line (aware of folded subtrees) |
| <kbd>C-x n s</kbd> | `org-narrow-to-subtree` | Narrow the buffer to the current subtree (<kbd>C-x n w</kbd> widens) |

Leading stars are hidden, so a heading shows only its colored title (all stars collapse from display — the buffer text is untouched). Toggle it with `M-x org-toggle-leading-stars`, or set `(set! *org-hide-leading-stars* #f)` in `init.scm`.

Headings and their body text are **virtually indented** by depth, like Emacs `org-indent-mode`: a level-N heading is indented `(N-1)` levels and its body one level further. The indentation is display-only — no spaces are written to the file, so there is nothing for the cursor to step through (there is no "indent wall"; `C-a`, backspace, etc. behave exactly as on flush text). Toggle with `M-x org-toggle-indent`, set the step (default 4) with `(set! *org-indent-per-level* 4)`, or disable with `(set! *org-indent* #f)` in `init.scm`. When the cursor is on a heading line, its stars are revealed so you can edit the level.

## TODOs, tags, priorities, planning & clocking

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-t</kbd> | `org-todo` | Cycle the TODO state |
| <kbd>C-c C-q</kbd> | `org-set-tags` | Set tags |
| <kbd>C-c ,</kbd> | `org-set-priority` | Set priority |
| <kbd>C-c C-s</kbd> / <kbd>C-c C-d</kbd> | `org-schedule` / `org-deadline` | Set a `SCHEDULED:` or `DEADLINE:` timestamp |
| <kbd>C-c .</kbd> | `org-time-stamp` | Insert an active timestamp |
| <kbd>C-c C-w</kbd> | `org-refile` | Refile the current subtree under another heading |
| <kbd>C-c C-x C-a</kbd> | `org-archive-subtree` | Archive the current subtree |
| <kbd>C-c C-x C-i</kbd> / <kbd>C-c C-x C-o</kbd> | `org-clock-in` / `org-clock-out` | Start / stop time clocking on a heading |
| <kbd>C-c C-x C-x</kbd> / <kbd>C-c C-x C-r</kbd> | `org-clock-cancel` / `org-clock-report` | Cancel active clock / insert clock report |
| <kbd>C-c C-x p</kbd> / <kbd>C-c C-x C-c</kbd> | `org-set-property` / `org-columns` | Set a drawer property / toggle column view |
| <kbd>C-c C-x f</kbd> | `org-footnote-new` | Insert or jump to a footnote |
| <kbd>C-c l</kbd> / <kbd>C-c C-l</kbd> | `org-store-link` / `org-insert-link` | Store link (global) / insert an Org link |
| <kbd>C-c C-c</kbd> | `org-ctrl-c-ctrl-c` | Context action (toggle checkbox, recalculate/align table, run block…) |

## Heading navigation

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-n</kbd> | `org-next-visible-heading` | Next heading *as displayed* — folded-away headings are skipped |
| <kbd>C-c C-p</kbd> | `org-previous-visible-heading` | Previous visible heading |

## Agenda & capture

<kbd>C-c a</kbd>, <kbd>C-c c</kbd>, and <kbd>C-c l</kbd> are bound globally so you can reach your agenda, capture, and link store from any buffer:

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c a</kbd> | `org-agenda` | Open the agenda across your org files |
| <kbd>C-c A</kbd> | `org-agenda-dispatch` | Open the agenda dispatcher (including custom commands via `org-set-agenda-custom-commands!`) |
| <kbd>C-c t</kbd> | `org-todo-list` | List all TODOs |
| <kbd>C-c \</kbd> | `org-tags-view` | Search headings by tag/property match |
| <kbd>C-c c</kbd> | `org-capture` | Capture a new note/task |

In the agenda buffer: <kbd>Enter</kbd> visits the entry, <kbd>g</kbd> refreshes, <kbd>n</kbd>/<kbd>p</kbd> move, <kbd>q</kbd> closes. Configure paths, templates, and custom keywords in `init.scm` with `org-set-agenda-files`, `org-set-capture-file`, `org-set-capture-templates!`, `org-set-custom-keywords!`, and `org-set-custom-keyword-colors!`.

## Tables & babel

Tables are interactive, like Emacs. Inside a table:

| Key | Action |
| --- | --- |
| <kbd>Tab</kbd> / <kbd>S-Tab</kbd> | Re-align and move to the next / previous cell (a new row is created past the last cell) |
| <kbd>Enter</kbd> | Re-align and move to the first cell of the next row (creating one) |
| <kbd>M-←</kbd> / <kbd>M-→</kbd> | Move the current column left / right |
| <kbd>M-↑</kbd> / <kbd>M-↓</kbd> | Move the current row up / down |
| <kbd>M-S-→</kbd> / <kbd>M-S-←</kbd> | Insert / delete a column |
| <kbd>M-S-↓</kbd> / <kbd>M-S-↑</kbd> | Insert / delete a row |
| <kbd>C-c C-c</kbd> | Recalculate `#+TBLFM:` table formulas and re-align the table |
| <kbd>C-c " g</kbd> | Chart the table (`org-plot/text`) |

Outside a table these keys keep their heading meanings (fold, promote/demote, move subtree). `C-c C-c` also executes the source block at point (including inline `src_lang{code}` blocks → `{{{results(…)}}}` and noweb `<<name>>` / `#+name:` expansion) and writes its output to a `#+RESULTS:` block below it. Blocks can be `sh`/`bash`/`shell`, `python`/`python3`, `ruby`, `js`/`javascript`/`node`, or `scheme`/`steel`. The Org AST parser drives tables, babel, and export, so they all see the same structure.

### Scheme blocks

A `scheme` (or `steel`) block runs inside the editor, like an `emacs-lisp` block in Emacs. Its defines stay defined, and it can call any editor function. The value of the last form is the result. A string is written as-is, and other values are printed. If the value is a [text chart](/docs/plotting), the chart is written, colors included:

```org
#+begin_src scheme
(plot-function sin -6.3 6.3 'width 40 'height 6 'shade (list 0 3.14))
#+end_src
```

Output a block prints with `display` isn't captured; only the value is.

### Charting a table

<kbd>C-c " g</kbd> (`org-plot/text`) charts the table at point as a [text chart](/docs/plotting) in a `#+RESULTS:` block below it, and running it again redraws the chart. Settings come from a `#+PLOT:` line above the table, in Emacs org-plot's syntax:

```org
#+PLOT: title:"Requests" ind:1 deps:(2 3) type:bars
| day | req | err |
|-----+-----+-----|
| mon |  10 |   1 |
| tue |  25 |   3 |
```

| Option | Meaning |
| --- | --- |
| `ind` | The x column, counting from 1 (default 1). If it holds numbers, they're the x values. Otherwise they label the bars, and line charts use the row number. |
| `deps` | The columns to plot (default: every other column that has a number) |
| `type` | `lines` (the default), `bars`, or `scatter`. Emacs's `with:points` also means scatter, and `with:boxes` / `with:histograms` mean bars. |
| `title`, `width`, `height` | Passed to the chart |

Column names come from the header row above the first `|---|` line. Bars draw one chart per column, and lines and scatter draw one series per column, with a legend.

Org repaints its colors on every edit, so it keeps the colors of charts written this session itself. After the file is reopened a chart shows uncolored until you run its block or `C-c " g` again.

## Export & previews

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-e h</kbd> | `org-export-html` | Export the buffer to HTML |
| <kbd>C-c C-e m</kbd> | `org-export-markdown` | Export the buffer to Markdown |
| <kbd>C-c C-e l</kbd> | `org-export-latex` | Export the buffer to LaTeX |
| <kbd>C-c C-e a</kbd> | `org-export-ascii` | Export the buffer to plain ASCII |
| <kbd>C-c C-x C-v</kbd> | `org-toggle-inline-images` | Toggle inline image display |
| <kbd>C-c C-x C-l</kbd> | `org-toggle-latex-preview` | Toggle LaTeX fragment previews |

## Org-roam (linked notes)

A Zettelkasten layer over your org files — the Macros port of Emacs **org-roam**. Each note is an `.org` file (or heading with an `:ID:` property) with a `#+title:` and optional `#+ROAM_ALIASES:` / `#+ROAM_REFS:`, and you link notes to each other by ID. Backlinks, dailies, unlinked references, persistent index caching (`org-roam-db-save` / `org-roam-db-load`), templated capture (`*org-roam-capture-templates*`), and a graph view come built in.

Notes live in `~/org-roam` by default. Point it somewhere else from `init.scm`:

```scheme
(org-roam-set-directory "~/notes")
```

### Nodes & dailies

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c n f</kbd> | `org-roam-node-find` | Find a node by title or alias — creates it if new (global) |
| <kbd>C-c n c</kbd> | `org-roam-capture` | Create a new node with capture templates, then open it (global) |
| <kbd>C-c n t</kbd> | `org-roam-tag-find` | Find nodes by tag (global) |
| <kbd>C-c n i</kbd> | `org-roam-node-insert` | Insert an `[[id:…]]` link to a node |
| <kbd>C-c n h</kbd> | `org-roam-node-from-heading` | Promote the heading at point into a subtree node |
| <kbd>C-c n r</kbd> | `org-roam-rename-node` | Rename a node and update its references |
| <kbd>C-c n u</kbd> | `org-roam-unlinked-references` | Find unlinked mentions of the current node |
| <kbd>C-c n s</kbd> | `org-roam-db-sync` | Re-scan the directory and rebuild the index (global) |
| <kbd>C-c n d t</kbd> / <kbd>C-c n d d</kbd> | `org-roam-dailies-goto-today` / `-goto-date` | Open today's or a chosen date's daily note (global) |
| <kbd>C-c n d f</kbd> / <kbd>C-c n d b</kbd> | `org-roam-dailies-goto-next-note` / `-previous-note` | Step to the next / previous daily note |

`C-c n f`, `C-c n c`, `C-c n t`, `C-c n s`, `C-c n g`, `C-c n d t`, and `C-c n d d` are bound globally as well as in org buffers; the remaining `C-c n …` commands are `org-mode` only.

### Links & backlinks

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-o</kbd> | `org-open-at-point` | Follow the link at point — `id:` (node), `file:`, or `http(s)://` (customize external opener with `org-set-open-command!`) |
| <kbd>C-c n l</kbd> | `org-roam-buffer-toggle` | Show notes that link **to** the current node in a side buffer |

In the `*org-roam-backlinks*` buffer: <kbd>Enter</kbd> visits the entry, <kbd>g</kbd> refreshes, <kbd>n</kbd>/<kbd>p</kbd> move, <kbd>q</kbd> closes.

### Graph

<kbd>C-c n g</kbd> (`org-roam-graph`) renders the note network with Graphviz and shows it inline as an image, so it needs the `dot` command (`graphviz`) on your `PATH`. In the graph buffer, <kbd>g</kbd> re-renders and <kbd>q</kbd> closes. Tune the render from `init.scm`:

```scheme
(org-roam-set-graph-width! 1600)    ; display width in px (default 1200)
(org-roam-set-graph-dpi! 200)       ; Graphviz DPI (default 150)
```

## Fontification & the overlay layer

Org's heading colors paint the shared overlay-face layer (the same layer used by [rainbow delimiters](/docs/rainbow-delimiters) and LSP semantic tokens). Rainbow deliberately skips `.org` buffers so the two don't fight over that layer.
