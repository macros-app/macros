;; requires:

;;; indent.scm — per-language indentation width defaults.
;;;
;;; Each structural indent level is `tab-width` columns (global default 4). A
;;; `tab-width:<language>` override sets the step for one language, so OCaml can
;;; be 2 while Rust stays 4 — matching each ecosystem's formatter, so live
;;; editing agrees with format-on-save instead of fighting it.
;;;
;;; These are DEFAULTS: your init.scm loads after this file, so
;;;   (set-option "tab-width:ocaml" 4)
;;; there wins. The <language> key is the editor's language id (the same name
;;; used in `lsp-language` / syntax highlighting: "ocaml", "ruby", "tsx", …).
;;;
;;; Only languages whose indentation is computed here (a tree-sitter indent
;;; query or the Lisp aligner) are listed — setting a width for a language that
;;; just copies the previous line's indent would have no effect.

;; --- 2-space ---------------------------------------------------------------
;; Lisps: body indented two columns past the special form. `macros-scheme` is
;; the editor's own config / extension Steel (init.scm, *.macros.scm), a
;; separate language id from plain `scheme`, so it needs its own entry.
(set-option "tab-width:scheme" 2)
(set-option "tab-width:macros-scheme" 2)
(set-option "tab-width:racket" 2)
(set-option "tab-width:clojure" 2)
(set-option "tab-width:clojurescript" 2)
(set-option "tab-width:elisp" 2)
(set-option "tab-width:emacs-lisp" 2)
(set-option "tab-width:lisp" 2)
(set-option "tab-width:commonlisp" 2)
(set-option "tab-width:common-lisp" 2)
(set-option "tab-width:fennel" 2)
(set-option "tab-width:janet" 2)
;; ML / functional: formatter-enforced 2 (ocamlformat, scalafmt, mix format).
(set-option "tab-width:ocaml" 2)
(set-option "tab-width:elixir" 2)
(set-option "tab-width:scala" 2)
(set-option "tab-width:haskell" 2)
;; Ruby: rubocop / standardrb.
(set-option "tab-width:ruby" 2)
;; Web / Prettier ecosystem defaults to 2.
(set-option "tab-width:javascript" 2)
(set-option "tab-width:typescript" 2)
(set-option "tab-width:tsx" 2)
(set-option "tab-width:json" 2)
(set-option "tab-width:css" 2)
(set-option "tab-width:html" 2)
;; Data / misc conventions.
(set-option "tab-width:yaml" 2)
(set-option "tab-width:lua" 2)
(set-option "tab-width:r" 2)          ; tidyverse style
(set-option "tab-width:bash" 2)       ; Google shell style
(set-option "tab-width:typst" 2)

;; --- 4-space ---------------------------------------------------------------
;; These match the global default, but are stated explicitly so each language's
;; convention is visible and independently editable.
(set-option "tab-width:rust" 4)       ; rustfmt
(set-option "tab-width:python" 4)     ; PEP 8
(set-option "tab-width:c" 4)
(set-option "tab-width:cpp" 4)
(set-option "tab-width:java" 4)
(set-option "tab-width:zig" 4)        ; zig fmt
(set-option "tab-width:powershell" 4) ; PSScriptAnalyzer / VS Code default
;; Go indents with TABS (gofmt). Auto-indent still inserts spaces here; a save
;; under gofmt normalizes them back to tabs. Width is the tab display size.
(set-option "tab-width:go" 4)

;; --- trailing-token indent rules -------------------------------------------
;; A token-level layer on top of the structural tree-sitter indent, for the
;; distinctions the syntax tree can't express (a dangling `->` vs a satisfied
;; one). `indent-after` = tokens that, when they END a line, open the next line
;; one step deeper; `align-after` = tokens that keep the next line at the current
;; column. Whitespace-separated, per language.
;;
;; OCaml: a match/function arm whose `->` dangles at end of line indents its body
;; (`| A ->` ⏎ → body one step in), while `let … in` and `match … with` keep the
;; body at the current column. (`with` aligns `match`/`try` arms with the keyword;
;; a record update `{ r with` ⏎ can't reach the fields' column pre-parse either
;; way, so it lands at the current column too — a save reformats it.)
(set-option "indent-after:ocaml" "->")
(set-option "align-after:ocaml" "in with")
;; Line rules, for blocks that end in a keyword. While such a file is being
;; typed top-down its outer blocks are still unclosed, the parse is one long
;; error, and the tree can't say how deep a line is — so these read the line
;; itself. `^word`: a line STARTING with word opens a block; `~word`: a line
;; CONTAINING it does. Neither fires on a line that also ends its block
;; (`… end`).
(set-option "indent-after:ruby"
            "else ensure begin ^def ^class ^module ^if ^unless ^while ^until ^for ^case ^elsif ^when ^rescue ~do")
(set-option "indent-after:lua" "then do else repeat ~function")
(set-option "indent-after:bash" "then do else")
(set-option "indent-after:go" "^case ^default")
(set-option "indent-after:cpp" "^public ^private ^protected")
(set-option "indent-after:elixir" "do else rescue catch after ->")
;; YAML: a key with nothing after its colon opens a nested block.
(set-option "indent-after:yaml" ":")
;; Haskell: layout keywords and a dangling `=` / `->` open an indented body.
(set-option "indent-after:haskell" "= do of where ->")
;; --- JSON ------------------------------------------------------------------
;; C-c C-f pretty-prints the buffer (json-mode's beautify key); `M-x
;; json-pretty-print` does just the region. Both keep key order, number
;; spelling and comments, and use `tab-width:json` above. To format on every
;; save, add to your init.scm:
;;   (lsp-language "json" 'extensions '("json")
;;                 'format-on-save "json-pretty-print-buffer")
;; A buffer whose JSON doesn't parse is left untouched (the save still happens).
(define-key "json" "ctrl-c ctrl-f" 'json-pretty-print-buffer)
