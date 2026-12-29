;; requires: core

;; licenses.scm — `M-x licenses` opens a read-only *licenses* buffer with
;; Macros' license and third-party acknowledgments (mirrors the repo NOTICE).
;; The full text of every bundled Rust crate license lives in
;; THIRD-PARTY-LICENSES.md, which is far too large to embed here.

(define *licenses-text*
  "Macros — License & Acknowledgments
====================================

Macros is free software, licensed under the MIT License. Copyright (c) 2026
Kyle Gwinnup. See the LICENSE file distributed with Macros for the full text.


Magit, Org mode, and Helm
-------------------------
Macros includes features named after, and modeled on, the GNU Emacs packages
Magit, Org mode, and Helm. These are original reimplementations
written in Scheme on Macros' own primitives — no source code from those
packages is copied or included, and Macros is not affiliated with or endorsed
by them. They are named only to credit the work that inspired them, and are
covered by Macros' own MIT License.


Lucide icons
------------
Macros bundles UI SVG icons from Lucide (https://lucide.dev,
https://github.com/lucide-icons/lucide), licensed under the ISC License.
Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2026 as part
of Feather (MIT License). All other copyright (c) for Lucide are held by
Lucide Contributors 2026 (ISC License).


Lilex font
----------
Macros bundles the Lilex typeface (Copyright 2019 The Lilex Project Authors),
licensed under the SIL Open Font License, Version 1.1.


Symbols Nerd Font Mono
----------------------
Macros bundles Symbols Nerd Font Mono (Nerd Fonts v3.5.1, unmodified) as a
built-in symbol fallback font. Nerd Fonts (Copyright (c) 2014 Ryan L McIntyre,
https://github.com/ryanoasis/nerd-fonts) is licensed under the MIT License and
aggregates upstream icon sets under permissive licenses:
- MIT: Powerline Symbols, Powerline Extra, Octicons, Devicons, Seti-UI,
  Font Awesome Extension, Hack extraglyphs, IEC Power Symbols
- Apache-2.0: Material Design Icons
- SIL OFL 1.1: Weather Icons, Pomicons
- CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/): Microsoft Codicons
  (https://github.com/microsoft/vscode-codicons), Font Awesome Free
  (https://github.com/FortAwesome/Font-Awesome)
- Unlicense: Font Logos (https://github.com/lukas-w/font-logos; depicted
  brand/OS logos remain trademarks of their respective owners)
See SymbolsNerdFont-LICENSE.txt distributed with Macros for full license texts.


Third-party Rust crates
-----------------------
Macros links many Rust crates — the tree-sitter grammars, the GPUI renderer,
the Steel interpreter, and their dependencies.
Each crate's full license text is reproduced in THIRD-PARTY-LICENSES.md,
distributed with the Macros source.


Press q to close this buffer.")

;; M-x licenses — show the notice in a read-only buffer (help-mode gives q / n / p).
(define (licenses)
  (render-buffer "*licenses*" "help-mode" *licenses-text* '()))
(register-command 'licenses)
