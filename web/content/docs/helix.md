---
title: Modal editing (helix)
description: Selection-first modal editing — motions select, verbs act, and every edit can run across many selections at once, the way Helix works.
---

# Modal editing (helix)

Macros ships a **Helix-style** modal layer alongside [evil](/docs/modal-editing). Where Vim is *verb-then-motion* (`d w` — delete a word), Helix is **selection-first**: a motion *selects* (the noun), then a verb acts on whatever is selected. `w` selects the word, `d` deletes it. And there can be **many selections at once** — every motion and verb applies to all of them.

Like evil, it's built entirely on the editor's keymaps — the Rust side only decides *when* plain keys are commands (Normal state) versus text (Insert state); every binding is Scheme and fully overridable. It is **not on by default**; Macros uses standard Emacs bindings unless you opt in.

Enable it from your `init.scm` (see [Configuration](/docs/configuration)):

```scheme
(helix-mode)     ; opt in to Helix-style modal editing
(helix-disable)  ; turn it back off
```

> Helix and [evil](/docs/modal-editing) are two different modal flavors — turn on one or the other, not both.

## States

- **Normal** — keys are commands, and motions leave a visible selection. This is where you start.
- **Insert** — keys insert text. Enter with <kbd>i</kbd> / <kbd>a</kbd> / <kbd>o</kbd> (and capitals); leave with <kbd>Esc</kbd>.

<kbd>Esc</kbd> returns from Insert to Normal (keeping extra cursors without shifting left), or leaves select/extend mode while keeping your selections intact. Use <kbd>;</kbd> to collapse selections to bare cursors at their heads, and <kbd>,</kbd> to drop secondary cursors and keep only the primary selection.

## Motions (these select)

A motion moves the head of every selection. Word and line motions leave a selection behind; plain character moves collapse to a bare cursor.

| Key | Selects / moves |
| --- | --- |
| <kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd> | left / down / up / right |
| <kbd>w</kbd> / <kbd>e</kbd> / <kbd>b</kbd> (and <kbd>W</kbd> / <kbd>E</kbd> / <kbd>B</kbd>) | next word / end of word / previous word (and WORDs) |
| <kbd>f</kbd> <kbd>F</kbd> <kbd>t</kbd> <kbd>T</kbd> + char | find / till character on the line |
| <kbd>0</kbd> / <kbd>$</kbd> | start / end of line |
| <kbd>x</kbd> / <kbd>X</kbd> | select line (repeat to grow downward) / extend to full line bounds |
| <kbd>%</kbd> | select whole buffer |
| <kbd>g g</kbd> / <kbd>g e</kbd> | top / bottom of the file |
| <kbd>g h</kbd> / <kbd>g s</kbd> / <kbd>g l</kbd> | start / first non-blank / end of line |
| <kbd>g w</kbd> | jump to any visible character (`avy-goto-char`) |
| <kbd>g d</kbd> / <kbd>g r</kbd> / <kbd>K</kbd> / <kbd>C-o</kbd> | LSP definition / references / hover / jump back (`xref-pop-marker`) |
| <kbd>] s</kbd> / <kbd>[ s</kbd>, <kbd>z =</kbd> / <kbd>z g</kbd> | next / previous misspelling, correct / learn word (`spell-mode`) |

## Selections

The core idea: build the selection you want, then act on it. These manage the selection set itself.

| Key | Action |
| --- | --- |
| <kbd>v</kbd> | toggle **select (extend)** — motions then grow each selection instead of replacing it |
| <kbd>C</kbd> | add a cursor on the line below |
| <kbd>M-o</kbd> / <kbd>M-i</kbd> | expand / contract selection along syntax nodes (`er/expand` / `er/contract`) |
| <kbd>M-;</kbd> | flip anchor and head of each selection |
| <kbd>;</kbd> | collapse every selection to a bare cursor at its head |
| <kbd>,</kbd> | keep only the primary selection (drop the rest) |
| <kbd>Esc</kbd> | leave select/extend mode (keeping current selections intact) |

With several selections active, every motion and every edit below runs on all of them at once. The renderer paints the primary selection and the secondaries distinctly.

## Acting on the selection

The verb acts on whatever is selected. Right after a plain move — when a selection is just a bare cursor — these act on the single character under it, so they still do something useful.

| Key | Action |
| --- | --- |
| <kbd>d</kbd> | delete the selection(s) |
| <kbd>c</kbd> | change — delete, then enter Insert |
| <kbd>y</kbd> | yank the selection(s) to the system clipboard |
| <kbd>p</kbd> / <kbd>P</kbd> | paste after / before every selection (selecting the pasted text) |
| <kbd>r</kbd> | replace each selected character (`r` then a char) |
| <kbd>&gt;</kbd> / <kbd>&lt;</kbd> | indent / outdent selected lines |
| <kbd>J</kbd> / <kbd>g q</kbd> | join lines / reflow paragraph |
| <kbd>~</kbd> / <kbd>`</kbd> / <kbd>M-`</kbd> | toggle case / lowercase / uppercase selection |
| <kbd>u</kbd> / <kbd>U</kbd> | undo / redo |

Yanks join multiple selections with newlines and copy to the system clipboard, so <kbd>y</kbd> then <kbd>cmd-v</kbd> (or <kbd>S-Insert</kbd> / <kbd>C-S-v</kbd> on Windows and Linux) in another app works.

## Entering insert state

| Key | Action |
| --- | --- |
| <kbd>i</kbd> / <kbd>a</kbd> | insert at the start / end of each selection |
| <kbd>I</kbd> / <kbd>A</kbd> | insert at first non-blank / append at end of line |
| <kbd>o</kbd> / <kbd>O</kbd> | open a line below / above |

With multiple cursors, text you type replicates to every one of them.

## Search and Ex

| Key | Action |
| --- | --- |
| <kbd>/</kbd> | search forward |
| <kbd>n</kbd> / <kbd>N</kbd> | next / previous match |
| <kbd>:</kbd> | Ex command — e.g. `:%s/old/new/g` |

## Scrolling

| Key | Action |
| --- | --- |
| <kbd>C-d</kbd> / <kbd>C-u</kbd> | half-page down / up |
| <kbd>C-f</kbd> / <kbd>C-b</kbd> | full-page down / up |
| <kbd>z z</kbd> | recenter window on cursor |

## Special buffers

Read-only buffers (Magit, grep, compile, occur, …) get a vim/helix-style motion overlay under helix-mode, mirroring [evil's](/docs/modal-editing) collection layer: <kbd>j</kbd> / <kbd>k</kbd> everywhere, plus the full read-only motion set in plain-text result buffers.

To copy text out of one, press <kbd>v</kbd> (or <kbd>V</kbd> for whole lines) where the buffer doesn't bind that key itself, extend the selection with the motions (<kbd>h</kbd> <kbd>j</kbd> <kbd>k</kbd> <kbd>l</kbd>, <kbd>w</kbd> <kbd>b</kbd> <kbd>e</kbd>, <kbd>0</kbd> <kbd>$</kbd>, <kbd>g g</kbd> <kbd>G</kbd>), then <kbd>y</kbd> to copy it or <kbd>Esc</kbd> to cancel. A mouse drag selects too.

## Try it

Run the in-editor Helix tutorial with <kbd>M-x</kbd> `help-with-helix-tutorial`, press <kbd>C-h t</kbd> while `helix-mode` is active, or click the `[helix]` link on the `*welcome*` screen.

## Customizing

Helix bindings live in the `"helix-normal"` and `"helix-insert"` maps. Rebind exactly like any other key:

```scheme
(define-key "helix-normal" "shift-q" 'kill-buffer)
```

Because it's all Scheme, you can add your own motions, verbs, and multi-selection commands. See [Scripting with Scheme](/docs/scripting).
