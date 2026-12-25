---
title: Tutorial
description: Interactive, in-editor tutorials for Emacs, Vim (evil), and Helix modes — learn by doing.
---

# Tutorial

The fastest way to learn Macros is the **interactive tutorial**. Macros ships three dedicated tutorials — one each for **Emacs**, **Vim (evil)**, and **Helix** editing modes. Open the one matching your active mode with:

| Key | Command | Opens |
| --- | --- | --- |
| <kbd>C-h t</kbd> | `help-with-tutorial` | The tutorial for your currently active editing mode |
| <kbd>M-x</kbd> | `help-with-emacs-tutorial` | `*TUTORIAL*` (switches to Emacs bindings) |
| <kbd>M-x</kbd> | `help-with-vim-tutorial` | `*VIM-TUTORIAL*` (enables `evil-mode`) |
| <kbd>M-x</kbd> | `help-with-helix-tutorial` | `*HELIX-TUTORIAL*` (enables `helix-mode`) |

You can also open the tutorial from **Help › Macros Tutorial** in the menu bar, or click `[emacs]`, `[vim]`, or `[helix]` on the `*welcome*` buffer.

## How it works

Each tutorial opens a normal, **editable** buffer — you read the text and practice the commands right there, on your own copy. Lines beginning with `>>` tell you a command to try at that spot. Because it's a real buffer, nothing is simulated: when the tutorial says to delete a word, select a block, or split a window, you actually do it.

Every key taught in all three tutorials is a binding that genuinely exists in Macros (see [Keybindings](/docs/keybindings), [Modal editing (evil)](/docs/modal-editing), and [Modal editing (helix)](/docs/helix)).

## Notation it uses

- <kbd>C-&lt;chr&gt;</kbd> — hold **Control** and press the character.
- <kbd>M-&lt;chr&gt;</kbd> — hold **Meta** (Alt/Option) and press the character, or press <kbd>Esc</kbd> then the character.

## What it covers

- Basic cursor motion and scrolling (Emacs keys, Vim `hjkl` / operators / text objects, or Helix selection-first motions and multiple cursors).
- Deleting, killing/yanking, and undo/redo.
- Selections, marks, and regions.
- Files and buffers — opening, saving, switching.
- Windows — splitting and moving between panes.
- Getting more help.

When you're done, explore further with <kbd>M-x</kbd>, <kbd>C-h f</kbd>, and <kbd>C-h a</kbd> — see [Getting help](/docs/getting-help).
