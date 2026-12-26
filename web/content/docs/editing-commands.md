---
title: Editing commands
description: Region and kill-ring editing, rectangles, registers, sexp and defun motion, whitespace and line utilities, search and replace, occur, sorting, dabbrev, and case commands.
---

# Editing commands

Beyond raw motion, Macros provides the core Emacs editing commands — region-aware where Emacs is, and each command's edits coalesce into a single undo group so they undo as a unit.

## The region and the kill ring

Set the mark with <kbd>C-Space</kbd>, then move point; the text between mark and point is the **region**. Commands that say "region" act on it (or fall back sensibly when there's no active region).

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-Space</kbd> | `set-mark` | Start a selection |
| <kbd>C-w</kbd> | `kill-region` | Cut the region to the kill ring |
| <kbd>M-w</kbd> | `kill-ring-save` | Copy the region |
| <kbd>C-y</kbd> | `yank` | Paste the latest kill |
| <kbd>M-y</kbd> | `yank-pop` | Cycle through earlier kills (after a yank) |
| <kbd>C-x C-x</kbd> | `exchange-point-and-mark` | Swap point and mark |
| <kbd>C-x C-h</kbd> / <kbd>cmd-a</kbd> | `mark-whole-buffer` | Select all |

### The mark ring

Every <kbd>C-Space</kbd> also pushes the mark onto the buffer's **mark ring** (the last 16 marks), so you can jump back to places you've been. <kbd>M-&lt;</kbd>, <kbd>M-&gt;</kbd> and finishing an isearch push the mark too, without starting a selection.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-u C-Space</kbd> | `pop-to-mark-command` | Jump to the mark, then to each older one |
| <kbd>C-x C-Space</kbd> | `pop-global-mark` | Jump to the last mark set in another buffer |

After <kbd>C-u C-Space</kbd>, each further plain <kbd>C-Space</kbd> pops again, so <kbd>C-u C-Space C-Space C-Space</kbd> walks three marks back. The ring rotates: past the oldest mark you come back to the newest. Marks move with the text when you edit around them.

The **global mark ring** keeps one entry per buffer change: setting a mark in a different buffer from the last one adds an entry. <kbd>C-x C-Space</kbd> switches to that buffer and position, and repeating it walks further back across buffers.

The kill ring and the system clipboard are kept in sync by the clipboard commands (<kbd>cmd-c</kbd>/<kbd>x</kbd>/<kbd>v</kbd> on macOS; <kbd>C-S-c</kbd>/<kbd>C-S-v</kbd> on Windows and Linux; and <kbd>C-Insert</kbd> copy / <kbd>S-Insert</kbd> paste / <kbd>S-Delete</kbd> cut on all platforms), so copying in Macros and pasting in another app just works.

The same keys paste into a **minibuffer** prompt: <kbd>cmd-v</kbd> inserts the clipboard, and <kbd>C-y</kbd> inserts the latest kill (taking in anything copied elsewhere first). A prompt is one line, so a trailing newline is dropped and only the first line of a multi-line paste goes in. In a password prompt both read the clipboard directly and never put the secret on the kill ring; see [Passwords & secrets](/docs/secrets#what-you-see).

## Killing & transposing

| Key | Command |
| --- | --- |
| <kbd>C-k</kbd> | `kill-line` |
| <kbd>C-S-Backspace</kbd> | `kill-whole-line` — the whole line and its newline, wherever point is |
| <kbd>M-d</kbd> / <kbd>M-Backspace</kbd> | `kill-word` / `backward-kill-word` |
| <kbd>M-z</kbd> | `zap-to-char` |
| <kbd>C-t</kbd> / <kbd>M-t</kbd> | `transpose-chars` / `transpose-words` |
| <kbd>C-x C-t</kbd> | `transpose-lines` |
| <kbd>M-^</kbd> | `join-line` |
| <kbd>C-o</kbd> | `open-line` |
| <kbd>M-m</kbd> | `back-to-indentation` |
| <kbd>M-{</kbd> / <kbd>M-}</kbd> / <kbd>M-h</kbd> | `backward-paragraph` / `forward-paragraph` / `mark-paragraph` |
| <kbd>M-q</kbd> | `fill-paragraph` (also `M-x fill-region`, `M-x set-fill-column`) |
| <kbd>C-M-\\</kbd> | `reindent-region` |
| <kbd>M-g g</kbd> | `goto-line-cmd` |

## Rectangles

A **rectangle** is the block of text between mark and point taken as two corners: every line from the mark's line to point's, and the columns between the mark's column and point's. Set the mark (<kbd>C-Space</kbd>), move to the opposite corner, then run a command. Columns are *display* columns, as in Emacs: a tab counts up to its next tab stop (the `tab-width` option) and a wide CJK or emoji character counts two. When an edge cuts through a tab or wide character, that character is split into spaces.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x r k</kbd> | `kill-rectangle` | Delete the rectangle, saving it as the last killed rectangle |
| <kbd>C-x r M-w</kbd> | `copy-rectangle-as-kill` | Save the rectangle without deleting it |
| <kbd>C-x r d</kbd> | `delete-rectangle` | Delete the rectangle without saving it |
| <kbd>C-x r y</kbd> | `yank-rectangle` | Insert the last killed rectangle with its top-left corner at point |
| <kbd>C-x r o</kbd> | `open-rectangle` | Insert blank space filling the rectangle, pushing text right |
| <kbd>C-x r c</kbd> | `clear-rectangle` | Replace the rectangle with spaces |
| <kbd>C-x r t</kbd> | `string-rectangle` | Replace each line of the rectangle with a string from the minibuffer |
| <kbd>C-x r N</kbd> | `rectangle-number-lines` | Number the lines from 1 at the rectangle's left edge |
| <kbd>C-x SPC</kbd> | `rectangle-mark-mode` | Show the region as a column block |

A killed rectangle is a list of lines, and short lines are padded with spaces so every line has the rectangle's width. It also goes on the clipboard as newline-joined text. <kbd>C-x r y</kbd> pads short lines out to point's column and adds lines at the end of the buffer if it needs them. A rectangle of width zero still works: <kbd>C-x r t</kbd> then inserts the string on every line, and <kbd>C-x r N</kbd> numbers them. As in Emacs, <kbd>C-x r o</kbd> and <kbd>C-x r c</kbd> leave alone any line that ends before the rectangle's left edge. Each command undoes as one step.

**Rectangle mark mode.** <kbd>C-x SPC</kbd> sets the mark if none is active and highlights the region as a column block (the same highlight as evil's <kbd>C-v</kbd> block selection). While it's on, <kbd>C-w</kbd> kills the rectangle, <kbd>M-w</kbd> copies it and <kbd>C-t</kbd> runs `string-rectangle`. <kbd>C-g</kbd> or a second <kbd>C-x SPC</kbd> turns it off.

## Registers

A **register** is a slot named by one character that holds text, a number, a rectangle, a position or a window layout (Emacs `register.el`). Each command prompts for the character. These are separate from evil's <kbd>"a</kbd> registers. They last for the session and are not saved across restarts.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x r s</kbd> / <kbd>C-x r x</kbd> | `copy-to-register` | Copy the region into a register (with <kbd>C-u</kbd>, delete it too) |
| <kbd>C-x r i</kbd> / <kbd>C-x r g</kbd> | `insert-register` | Insert a register's text, number or rectangle. Point stays before it (after it with <kbd>C-u</kbd>) |
| <kbd>C-x r r</kbd> | `copy-rectangle-to-register` | Copy the region's rectangle into a register (with <kbd>C-u</kbd>, delete it too) |
| <kbd>C-x r SPC</kbd> / <kbd>C-x r C-SPC</kbd> | `point-to-register` | Remember point |
| <kbd>C-x r j</kbd> | `jump-to-register` | Jump to a remembered position, or restore a window layout |
| <kbd>C-x r n</kbd> | `number-to-register` | Store a number: the prefix argument, otherwise the number at point (and move past it), otherwise 0 |
| <kbd>C-x r +</kbd> | `increment-register` | Add the prefix argument (default 1) to a number register. For a text register, append the region to it |
| <kbd>C-x r w</kbd> | `window-configuration-to-register` | Remember the window split layout |
| <kbd>M-x</kbd> `view-register` | | Describe one register in the echo area |
| <kbd>M-x</kbd> `list-registers` | | List every register in a `*Register List*` buffer (<kbd>q</kbd> closes it) |

A position register follows its text as you edit, even while another buffer is current, because it holds a marker bound to its buffer. If that buffer has been killed, <kbd>C-x r j</kbd> visits its file again at the stored position. A register used for counting goes like this: <kbd>C-u 1 C-x r n a</kbd> to start at 1, <kbd>C-x r i a</kbd> to insert the number, <kbd>C-x r + a</kbd> to step it.

Scheme can use these directly: `(get-register "a")` and `(set-register "a" (cons "text" "hi"))` read and write registers, `(rectangle-bounds)` gives the region's rectangle as `(top bottom left right)`, `(rectangle-extract top bottom left right)` returns its lines and `(insert-rectangle lines)` inserts lines at point.

## Sexps and defuns

Emacs's balanced-expression motion works in every buffer, not just Lisp. Lisp buffers read as Lisp (`;` comments, `'` quote prefixes, `#\(` char literals). Every other language reads as bracket-balanced code: a sexp is a `(…)`, `[…]` or `{…}` group, an identifier or number, or a string literal, and operators and other punctuation are skipped. Strings and comments come from the buffer's tree-sitter tree, so a bracket inside `"…"` or `// …` never unbalances anything. Without a tree, `"…"`, `'c'`, `//` and `/* */` are recognised.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-M-f</kbd> / <kbd>C-M-b</kbd> | `forward-sexp` / `backward-sexp` | Move over a sexp |
| <kbd>C-M-n</kbd> / <kbd>C-M-p</kbd> | `forward-list` / `backward-list` | Move over the next / previous bracketed group, skipping atoms |
| <kbd>C-M-u</kbd> | `backward-up-list` | Move out to the start of the enclosing group |
| <kbd>C-M-d</kbd> | `down-list` | Move into the next group |
| <kbd>C-M-k</kbd> | `kill-sexp` | Kill the sexp after point |
| <kbd>C-M-t</kbd> | `transpose-sexps` | Swap the sexps before and after point |
| <kbd>C-M-SPC</kbd> / <kbd>C-M-@</kbd> | `mark-sexp` | Mark the next sexp; repeat to extend the region by another |
| <kbd>C-M-a</kbd> / <kbd>C-M-e</kbd> | `beginning-of-defun` / `end-of-defun` | To the start of this (or the previous) defun / the end of this (or the next) one |
| <kbd>C-M-h</kbd> | `mark-defun` | Mark the defun around point |

`up-list` (out past the closing bracket) is on <kbd>M-x</kbd>.

A **defun** is a top-level form in Lisp. In other languages it is a named function or method node from the tree-sitter tree. Lambdas and closures don't count, so <kbd>C-M-a</kbd> finds the enclosing named function. In a buffer with no tree, a defun is a top-level `{…}` block, starting at the line that opens it. To add node kinds for a language, extend the list in your `init.scm`:

```scheme
(set! *defun-node-kinds* (cons "rule_definition" *defun-node-kinds*))
```

The paredit edits (slurp, barf, wrap, raise, splice) remain Lisp-only. See [Structural editing](/docs/scripting#structural-editing).

## Whitespace, lines and alignment

| Key | Command | Action |
| --- | --- | --- |
| <kbd>M-SPC</kbd> | `just-one-space` | Collapse the spaces around point to one |
| <kbd>M-\\</kbd> | `delete-horizontal-space` | Delete all spaces and tabs around point |
| <kbd>C-x C-o</kbd> | `delete-blank-lines` | Collapse blank lines around point |
| <kbd>C-x TAB</kbd> | `indent-rigidly` | Shift the region's lines (or the current line) left or right |
| <kbd>M-x</kbd> | `delete-trailing-whitespace` | Strip trailing blanks in the region, or in the whole buffer along with blank lines at its end |
| <kbd>M-x</kbd> | `align-regexp` | Line up the first match of a regexp on each line of the region (or paragraph) |
| <kbd>M-x</kbd> | `keep-lines` / `flush-lines` | Keep / delete the lines matching a regexp |
| <kbd>M-x</kbd> | `delete-duplicate-lines` | Delete every repeat of an earlier line, keeping the first |

After <kbd>C-x TAB</kbd>, <kbd>←</kbd> / <kbd>→</kbd> move the lines one column left or right, and <kbd>S-←</kbd> / <kbd>S-→</kbd> move them four. Any other key stops. With a prefix count it shifts by that many columns at once (<kbd>C-u 8 C-x TAB</kbd>). Blank lines are left alone.

`keep-lines` and `flush-lines` act on the region, or without a region from point (or the line after point if point is past column 0) to the end of the buffer. As with search, an all-lower-case regexp ignores case. `delete-duplicate-lines` acts on the region, or on the whole buffer. `align-regexp` adds spaces before each match so all the matches start one column past the longest text before them. For example, aligning `=` turns `a = 1` / `bbb = 2` into `a   = 1` / `bbb = 2`.

## Counting and position

| Key | Command | Action |
| --- | --- | --- |
| <kbd>M-=</kbd> | `count-words-region` | Lines, words and characters in the region (the buffer without one) |
| <kbd>M-x</kbd> | `count-words` | The same for the whole buffer |
| <kbd>C-x =</kbd> | `what-cursor-position` | The character after point (decimal, octal, hex, `U+`), point, percentage, and column |

## Dynamic abbreviations

<kbd>M-/</kbd> (`dabbrev-expand`) completes the word before point from words already in your buffers. Candidates come from this buffer first, nearest match before point first and then after it, and then from the other open file buffers (their saved text). Press <kbd>M-/</kbd> again straight away to replace the expansion with the next candidate. After the last one, the text you typed comes back.

## Inserting characters

<kbd>C-x 8 RET</kbd> (`insert-char`) inserts any character. Type a hex code point (`e9`, `U+1F600`, `#x2014`) and press <kbd>RET</kbd>, or search a built-in list of common characters by name: dashes, quotes, arrows, math symbols, Greek letters, currency signs. The build has no full Unicode name table, so names outside that list need their code point.

## Search

Incremental search, Emacs-style:

| Key | Command |
| --- | --- |
| <kbd>C-s</kbd> / <kbd>C-r</kbd> | `isearch-forward` / `isearch-backward` — a literal string |
| <kbd>C-M-s</kbd> / <kbd>C-M-r</kbd> | `isearch-forward-regexp` / `isearch-backward-regexp` — a regexp |
| <kbd>M-s .</kbd> | `isearch-forward-symbol-at-point` — the symbol under point, whole symbols only |

Type to extend the match; <kbd>C-s</kbd> / <kbd>C-r</kbd> again to jump to the next/previous hit; <kbd>RET</kbd> to stop on the match (the mark is left where you started, so <kbd>C-u C-Space</kbd> takes you back); <kbd>C-g</kbd> to cancel and return to where you started. <kbd>M-r</kbd> while searching toggles between a literal and a regexp search. <kbd>C-s C-s</kbd> on an empty search reuses the previous string.

Regexps use Rust [regex](https://docs.rs/regex/latest/regex/#syntax) syntax and are case-sensitive; start one with `(?i)` to ignore case. A symbol search treats letters, digits and `_` as symbol characters, plus `-`, `?`, `!` and friends in Lisp buffers, so `M-s .` on `foo` skips `foobar` and `foo-bar`.

## Replace

| Key | Command |
| --- | --- |
| <kbd>M-%</kbd> | `query-replace` — ask at each match of a literal string |
| <kbd>C-M-%</kbd> | `query-replace-regexp` — same, for a regexp |
| <kbd>M-x</kbd> `replace-string` / `replace-regexp` | replace every match without asking |
| <kbd>C-c p r</kbd> / <kbd>C-c p %</kbd> | `projectile-replace` / `projectile-replace-regexp` — across the project |

All of them run from point to the end of the buffer, or inside the active region (an evil Visual selection counts). An empty search string reuses the previous pair. An all-lower-case search matches any case, and a lower-case replacement then follows the match's case (`FOO` → `BAR`, `Foo` → `Bar`). In the regexp versions `\1`…`\9` insert capture groups, `\&` the whole match, `\n` / `\t` a newline / tab.

At each match of a query session:

| Key | Action |
| --- | --- |
| <kbd>y</kbd> / <kbd>SPC</kbd> | replace and go on |
| <kbd>n</kbd> / <kbd>DEL</kbd> | skip |
| <kbd>!</kbd> | replace all remaining |
| <kbd>.</kbd> | replace this one and stop |
| <kbd>,</kbd> | replace, but stay to look at the result |
| <kbd>u</kbd> / <kbd>U</kbd> | undo the last / every replacement |
| <kbd>^</kbd> | back to the previous match |
| <kbd>E</kbd> | edit the replacement string |
| <kbd>q</kbd> / <kbd>RET</kbd> | stop (any other key stops too) |
| <kbd>?</kbd> | help |

The whole session is a single undo step. The keys work the same under evil and helix (<kbd>M-%</kbd> falls through the modal keymaps).

The project versions find the files with ripgrep (gitignore-aware), then run a query session through each file in turn: <kbd>!</kbd> finishes the current file, <kbd>Y</kbd> replaces everything in all remaining files, <kbd>N</kbd> skips to the next file. At the end you're asked whether to save the files that changed. With evil, bind them on your leader, e.g. `(evil-leader-set "n R" 'projectile-replace)`.

## Occur

<kbd>C-c o</kbd> (`occur`) prompts for a regexp (an all-lower-case one ignores case) and opens an `*occur*` window listing every matching line with its line number, matches highlighted. <kbd>n</kbd> / <kbd>p</kbd> move between hits; <kbd>Enter</kbd>, <kbd>o</kbd> or a click jumps to the match in the source; <kbd>q</kbd> closes.

### Editing results (occur-edit / wgrep)

In `*occur*` and in the project grep buffer (<kbd>C-c p G</kbd>), press <kbd>e</kbd> or <kbd>C-c C-p</kbd> (<kbd>i</kbd> under evil/helix) to make the results editable. Only the text after each `file:line:` prefix can change — the prefixes are read-only. Then:

- <kbd>C-c C-c</kbd> (or <kbd>C-x C-s</kbd>) applies every changed line. Sources open in a buffer are edited in that buffer and left modified for you to review and save; files that aren't open are patched directly on disk. A line that changed since the search is skipped and reported.
- <kbd>C-c C-k</kbd> throws the edits away.

## Narrowing

Narrowing restricts a buffer to part of its text, so you can work on one function or one Org subtree without the rest in the way.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x n n</kbd> | `narrow-to-region` | Narrow to the region |
| <kbd>C-x n d</kbd> | `narrow-to-defun` | Narrow to the function, method or type around point (found with tree-sitter; in Lisps, the top-level form) |
| <kbd>C-x n s</kbd> | `org-narrow-to-subtree` | In Org, narrow to the subtree at point |
| <kbd>C-x n w</kbd> | `widen` | Show the whole buffer again |

While a buffer is narrowed, the mode line shows `Narrow` after the mode names, and:

- Only the accessible part is shown. Line numbers count from its first line.
- Motion stops at its edges, including <kbd>M-&lt;</kbd> / <kbd>M-&gt;</kbd> (`beginning-of-buffer` / `end-of-buffer`).
- Isearch, `/` search, query-replace and occur only find matches inside it.
- Edits can't reach outside it. Deleting past either edge is refused with "Beginning of buffer" or "End of buffer". Text typed at the end extends the narrowing, and the edges move with your edits, including undo.
- Saving still writes the whole file. A formatter that rewrites the whole buffer keeps the narrowing around the same text.

From Scheme, `(narrow-to-region start end)` narrows to explicit byte offsets. `(point-min)` and `(point-max)` return the accessible range, `(buffer-narrowed?)` reports whether the buffer is narrowed, and `(buffer-size)` is always the whole buffer's length. As in Emacs, offsets stay absolute while narrowed. To rewrite a whole buffer, replace `0` to `(buffer-size)`, not `(point-max)`.

In a grid buffer, <kbd>C-x n n</kbd> and <kbd>C-x n w</kbd> keep their grid meaning (`grid-narrow-to-selection` / `grid-widen`; see [Grid](/docs/grid)).

## Comment toggling

<kbd>M-;</kbd> (`comment-dwim`) toggles a line comment on the current line (or inserts the comment leader on a blank line). The comment prefix checks a buffer-local `comment-string` first, then falls back to the built-in per-language table (`# ` for Python/Bash/YAML/TOML/Ruby/R/PowerShell, `-- ` for Lua/SQL/Haskell, `;; ` for Scheme/Racket/Clojure/Steel, `% ` for LaTeX, `(* *)` for OCaml, `<!-- -->` for HTML/Markdown, `/* */` for CSS, etc.), and defaults to `// `.

## Sorting & case

- `sort-lines` (<kbd>M-x</kbd>) — sorts lines in the region, or the whole buffer when there is no active region.
- `upcase-region` / `downcase-region` / `capitalize-region` (<kbd>M-x</kbd>) — change case of the active region (no-op without a region).
- <kbd>M-u</kbd> / <kbd>M-l</kbd> / <kbd>M-c</kbd> (`upcase-word` / `downcase-word` / `capitalize-word`) — change case of the word at point (or the active region).

## Live spell checking (`spell-mode` & `spell-prog-mode`)

`M-x spell-mode` is a buffer-local minor mode (`spell` in the mode line) that underlines misspelled words with a wavy `spell-error` face (and grammar issues with `grammar-error` on macOS). `M-x spell-prog-mode` (`spell:prog` in the mode line) restricts spell checking to syntax comments via Tree-sitter — masking code identifiers, inline `` `backtick` `` spans, and URLs so only prose inside comments is checked.

By default, `spell-mode` auto-enables for prose files (`.org`, `.md`, `.markdown`, `.txt`, `.text`, `.rst`, `.adoc`, `.asciidoc`, plus `org-mode` and `markdown-mode`), and `spell-prog-mode` auto-enables for code files with a Tree-sitter grammar. On macOS it uses native `NSSpellChecker` automatically; elsewhere (or if you prefer) it pipes to `aspell -a --encoding=utf-8` (retarget to `hunspell` or `enchant` via `(spell-set-program "hunspell" '("-a"))`).

| Key (evil / helix) | Command | Action |
| --- | --- | --- |
| <kbd>M-x</kbd> | `spell-mode` | Toggle live full-buffer spell checking in this buffer |
| <kbd>M-x</kbd> | `spell-prog-mode` | Toggle live comment-only spell checking (via Tree-sitter) in this buffer |
| <kbd>] s</kbd> / <kbd>[ s</kbd> | `spell-next-error` / `spell-prev-error` | Jump to the next / previous misspelling |
| <kbd>z =</kbd> | `spell-correct-word` | Pick a suggestion in Helm (<kbd>M-a</kbd> to add to dictionary or ignore this session) |
| <kbd>z g</kbd> | `spell-learn-word-at-point` | Add the word at point to your personal dictionary |
| <kbd>M-x</kbd> | `spell-ignore-word-at-point` | Ignore the word for this session |

Configure in `init.scm` with `(spell-set-delay 400)` (debounce in ms), `(spell-auto-enable '(".org" ".md" ".txt"))` (or `'()` to disable prose auto-enable), and `(spell-auto-prog #f)` to disable automatic comment checking in code files.

## Typing

| Key | Command | Action |
| --- | --- | --- |
| <kbd>Insert</kbd> | `overwrite-mode` | Toggle typing over the text after point |
| <kbd>C-q</kbd> | `quoted-insert` | Insert the next key literally |

In **overwrite mode** each typed character replaces the one after point, but never the end of the line: past it, typing inserts again. It's per buffer, and the mode line shows `Ovwrt` while it's on. <kbd>C-q</kbd> still inserts.

**Quoted insert** inserts whatever key comes next instead of running it: <kbd>C-q C-l</kbd> inserts a form feed (`^L`), <kbd>C-q TAB</kbd> a real tab whatever the indent settings, <kbd>C-q C-j</kbd> a newline, <kbd>C-q RET</kbd> a carriage return (`^M`). Octal digits give a character code: <kbd>C-q 0 1 4</kbd> is also a form feed. Three digits insert at once; a shorter code ends at the next key, which is dropped if it's <kbd>RET</kbd> and runs normally otherwise (<kbd>C-q 7 a</kbd> inserts a bell, then `a`). <kbd>C-u 3 C-q x</kbd> inserts `xxx`.

## Text size

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x C-+</kbd> / <kbd>C-x C-=</kbd> | `text-scale-increase` | Larger text in this buffer |
| <kbd>C-x C--</kbd> | `text-scale-decrease` | Smaller text in this buffer |
| <kbd>C-x C-0</kbd> | `text-scale-reset` | Back to the default size |
| <kbd>cmd-=</kbd> / <kbd>cmd-+</kbd> / <kbd>cmd--</kbd> / <kbd>cmd-0</kbd> (macOS)<br><kbd>C-=</kbd> / <kbd>C-+</kbd> / <kbd>C--</kbd> / <kbd>C-0</kbd> (Windows & Linux) | `global-text-scale-increase` / `-decrease` / `-reset` | Step the global editor font size by ±1 px (updates Settings → Appearance) |

After any <kbd>C-x C-+</kbd> / <kbd>C-x C--</kbd> / <kbd>C-x C-0</kbd>, the plain keys <kbd>+</kbd> (or <kbd>=</kbd>), <kbd>-</kbd> and <kbd>0</kbd> keep adjusting until you press anything else, as in Emacs. Each buffer-local step is a factor of 1.2, and <kbd>C-u</kbd> *N* takes *N* steps. The buffer scale belongs to the buffer, so every window showing it changes together. The global zoom (also <kbd>C-x C-M-+</kbd> / <kbd>C-x C-M-=</kbd> / <kbd>C-x C-M--</kbd> / <kbd>C-x C-M-0</kbd>) steps `font-size` linearly by 1 px (scaling `line-height` proportionally) and stays synced with **Settings → Appearance**. In a [grid](/docs/grid) buffer <kbd>cmd-=</kbd> and <kbd>C-=</kbd> zoom the grid instead.

## Repeating a command

<kbd>C-x z</kbd> (`repeat`) runs the last command again, with the same prefix argument; keep pressing <kbd>z</kbd> to repeat it more. Typed text counts as a command, and so does a command run from <kbd>M-x</kbd>. <kbd>C-u</kbd> *N* <kbd>C-x z</kbd> repeats it with *N* as its argument instead.

## The other window

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-M-v</kbd> | `scroll-other-window` | Scroll the next window down a page |
| <kbd>C-M-S-v</kbd> | `scroll-other-window-down` | Scroll it back up |

Point stays in the window you're in, so you can page through a reference beside the code you're editing.

## Undo & redo

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-/</kbd> / <kbd>C-_</kbd> / <kbd>C-x C-u</kbd> | `undo` | Undo the last change |
| <kbd>C-?</kbd> | `redo` | Redo (re-applies the most recently created branch) |

Undo is **branching** (Emacs `undo-tree`): undoing and then making a new edit starts a branch rather than discarding the redone edits, so no work is ever lost. <kbd>M-x</kbd> `vundo` opens a read-only view of the undo tree (<kbd>g</kbd> refreshes, <kbd>q</kbd> closes); navigate the history itself with <kbd>C-/</kbd> and <kbd>C-?</kbd>.

## Expanding the selection

Grow the region outward along tree-sitter syntax boundaries — word, then expression, statement, block (Emacs `expand-region`). It works in any buffer with a tree-sitter grammar, no language server needed.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-=</kbd> (macOS) / <kbd>C-M-=</kbd> (all OSes) | `er/expand` | Widen the selection to the enclosing node |
| <kbd>C--</kbd> (macOS) / <kbd>C-M--</kbd> (all OSes) | `er/contract` | Step back to the previous, narrower selection |

In evil visual state, <kbd>+</kbd> and <kbd>-</kbd> do the same; in helix normal state, <kbd>M-o</kbd> and <kbd>M-i</kbd> do.

## Multiple cursors

Edit in many places at once (Emacs `mc.el`). Add secondary cursors, then typed text, <kbd>Enter</kbd>, and <kbd>Backspace</kbd> are replicated at every cursor.

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-n</kbd> | `mc-add-cursor-below` | Add a cursor on the next line |
| <kbd>C-c C-p</kbd> | `mc-add-cursor-above` | Add a cursor on the previous line |
| <kbd>C-c C-d</kbd> | `mc-mark-next-like-this` | Add a cursor at the next occurrence of the word at point |
| <kbd>C-g</kbd> | `keyboard-quit` (or <kbd>M-x</kbd> `mc-clear`) | Collapse back to a single cursor |

Plain motions move only the primary cursor — add the cursors first, then type or delete.

## Jumping to a character

Jump anywhere on screen in a couple of keystrokes (Emacs `avy` / `ace-jump`).

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c j</kbd> | `avy-goto-char` | Type a character; every visible occurrence is tagged with a hint letter — press the letter to jump |

In evil normal state this is <kbd>g s</kbd>; in helix normal state it is <kbd>g w</kbd>. <kbd>C-g</kbd> cancels the jump.

## Files and buffers

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x C-w</kbd> | `write-file` | Save the buffer under a new path (with file-name completion, like <kbd>C-x C-f</kbd>). The buffer then visits that file and takes its name. Asks before overwriting an existing file. Give a directory to keep the file name. |
| <kbd>C-x i</kbd> | `insert-file` | Insert a file's contents at point. Point stays before the inserted text. |
| <kbd>C-x C-q</kbd> | `read-only-mode` | Toggle whether the buffer can be changed. The mode line shows `%%` while it's read-only (`%*` if it has unsaved changes). Files you can't write open read-only. |
| — | `rename-buffer` | Give the current buffer a new name. |
| — | `find-file-at-point` (`ffap`) | Open the file or URL at point. A relative path is relative to the buffer's directory. `path:LINE` (or `path:LINE:COL`, as compilers print it) lands on that line, and a URL opens in your browser. With nothing recognizable at point it prompts like <kbd>C-x C-f</kbd>. |

The <kbd>C-x 4</kbd> prefix does the same things in another window, splitting the frame if there's only one window:

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-x 4 f</kbd> / <kbd>C-x 4 C-f</kbd> | `find-file-other-window` | Visit a file in the other window and select it |
| <kbd>C-x 4 b</kbd> | `switch-to-buffer-other-window` | Show a buffer in the other window and select it |
| <kbd>C-x 4 C-o</kbd> | `display-buffer` | Show a buffer in the other window, but stay where you are |
| <kbd>C-x 4 0</kbd> | `kill-buffer-and-window` | Kill the current buffer and close its window |

Saving keeps a backup of each file's original contents, and can hold Emacs-style lock files. See [Backups and lock files](/docs/configuration#backups-and-lock-files).

In Scheme, each of these commands takes its argument directly instead of prompting: `(rename-buffer "notes")`, `(insert-file "~/header.txt")`, `(find-file-other-window path)`, `(display-buffer "*Messages*")`. `(write-file path)` saves the buffer as `path`, and `(write-file path text)` still writes `text` to a file as before. That two-argument form is also available as `write-file-text`.

## The buffer list

<kbd>C-x C-b</kbd> (`ibuffer`) opens a buffer manager (Emacs `ibuffer`) listing every open buffer. <kbd>Enter</kbd> switches to the buffer on the line, <kbd>d</kbd> or <kbd>x</kbd> kills it, <kbd>f</kbd> toggles remote-focused mode for a multiplexer host, <kbd>g</kbd> refreshes. (To pick a buffer through Helm instead, use <kbd>C-x b</kbd>.)
