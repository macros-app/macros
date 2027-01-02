;; requires: core evil-motions evil-operators
;; Evil state keymaps, evil-define-key, leader key, evil-collection, counts, and jumps.

;; --- normal state -----------------------------------------------------------
;; motion
(define-keys "evil-normal"
  '(("h" backward-char)
    ("l" forward-char)
    ("j" next-line)
    ("k" previous-line)
    ("w" forward-word-start)
    ;; `b` is the exact mirror of `w` (class-aware), NOT Emacs `backward-word` —
    ;; that one skips punctuation as a separator, so it disagreed with `w` about
    ;; where a word starts and `b` could never land on a `).` run.
    ("b" backward-word-start)
    ;; W / B / E — whitespace-delimited WORD motions (vim's shifted trio).
    ("shift-w" forward-bigword-start)
    ("shift-b" backward-bigword-start)
    ("shift-e" forward-bigword-end)
    ("0" move-beginning-of-line)
    ;; macOS clears shift for non-letter keys and reports the produced char, so
    ;; bind the literal symbol ($, :, ?) — NOT shift-4 / shift-; / shift-/.
    ("$" move-end-of-line)
    ("e" evil-forward-word-end)            ; e — end of word
    ("^" evil-first-non-blank)             ; ^ — first non-blank
    ("g g" evil-goto-first-line)           ; gg — first line, first non-blank
    ("shift-g" evil-goto-last-line)        ; G  — last line, first non-blank
    ("{" evil-backward-paragraph)          ; { — previous paragraph boundary
    ("}" evil-forward-paragraph)           ; } — next paragraph boundary
    ("(" evil-backward-sentence)           ; ( — previous sentence start
    (")" evil-forward-sentence)            ; ) — next sentence start
    ("%" evil-matchit)                     ; % — matching bracket
    ("f" evil-find-char-forward)           ; f<char> — find char on line
    ("shift-f" evil-find-char-backward)    ; F<char> — find backward
    ("t" evil-till-char-forward)           ; t<char> — till char
    ("shift-t" evil-till-char-backward)    ; T<char>
    (";" evil-find-repeat)                 ; ; — repeat last f/t
    ("," evil-find-repeat-reverse)         ; , — repeat, reversed
    ("*" evil-search-word-forward)         ; * — search word under cursor
    ("#" evil-search-word-backward)        ; # — same, backward
    ;; enter insert
    ("i" evil-insert-state)
    ("shift-i" evil-insert-line)           ; I
    ("a" evil-append)
    ("shift-a" evil-append-line)           ; A
    ("o" evil-open-below)
    ("shift-o" evil-open-above)            ; O
    ;; edit
    ("x" evil-delete-char)                 ; x — delete char (into register)
    ("shift-x" evil-delete-char-backward)  ; X — delete char before cursor
    ("r" evil-replace-char)                ; r<char> — replace char under cursor
    ("s" evil-substitute-char)             ; s — substitute char
    ("shift-s" evil-change-line)           ; S — substitute line (= cc)
    ("~" evil-toggle-case)                 ; ~ — toggle case of char
    ("shift-j" evil-join-line)             ; J — join next line up
    ("g shift-j" evil-join-line-no-space)  ; gJ — join, no space
    ("g d" lsp-find-definition)            ; gd — go to definition (LSP)
    ("shift-k" lsp-hover)                  ; K  — doc at point (LSP)
    ("q" evil-kbd-macro-toggle)            ; q — record macro (toggle)
    ("@" "evil-macro-play %c")             ; @a — replay macro a (@@ last, @: ex)
    ;; "x — use register x for the next yank / delete / put ("_ black hole, "+ / "*
    ;; clipboard, "0 last yank, "1-"9 deletes, "- small delete, ". : / read-only).
    ("\"" "evil-use-register %c")))
(define-keys-in *evil-visual-maps* '(("\"" "evil-use-register %c")))
(define-keys "evil-normal"
  '(("shift-d" evil-delete-to-eol)      ; D  (= d$)
    ("shift-c" evil-change-to-eol)      ; C  (= c$)
    ("shift-y" evil-yank-line)          ; Y (= yy)
    ("p" evil-paste-after)              ; p  (line-wise → below)
    ("shift-p" evil-paste-before)       ; P  (line-wise → above)
    ;; marks: ma sets (mA = file mark), 'a jumps to its line, `a to the exact spot;
    ;; '' / `` return to before the last jump. gv reselects the last Visual area.
    ("m" "evil-set-mark %c")
    ("'" "evil-goto-mark-line %c")
    ("`" "evil-goto-mark %c")
    ("g v" evil-reselect-visual)
    ("&" "evil-ex \"s\"")               ; & — repeat the last :s on this line
    ("g &" "evil-ex \"%&&\"")           ; g& — …on every line, same flags
    ("shift-h" evil-window-top)         ; H / M / L — screen lines
    ("shift-m" evil-window-middle)
    ("shift-l" evil-window-bottom)
    ("u" undo)
    ("." evil-repeat)                   ; . — repeat the last change (3. = new count)
    ("ctrl-r" redo)                     ; C-r — redo (else it falls
    ; through to isearch-backward)
    ("v" evil-visual-state)
    ("shift-v" evil-visual-line-state)  ; V (line-wise visual)
    ("ctrl-v" evil-visual-block-state)  ; C-v (block-wise)
    (":" evil-ex-command)))             ; :  (e.g. :%s/a/b/g)
;; From Visual, `:` starts on the selected lines (`:'<,'>`).
(define-keys-in *evil-visual-maps* '((":" evil-ex-command)))
(define-keys "evil-normal"
  '(("escape" keyboard-quit)
    ;; search
    ("/" evil-search-forward)
    ("?" evil-search-backward)
    ("n" evil-search-next)
    ("shift-n" evil-search-previous))) ; N

;; Scrolling — vanilla evil's half-page scroll on C-d / C-u. (No SPC leader by
;; default: that's a Spacemacs/Doom addition, not part of Emacs's evil-mode.
;; Define your own in init.scm, e.g. (define-key "evil-normal" "space space"
;; "helm-M-x").)
(define-keys "evil-normal"
  '(("ctrl-d" evil-scroll-down)   ; half page down
    ("ctrl-u" evil-scroll-up)     ; half page up
    ("ctrl-f" scroll-up)          ; full page forward
    ("ctrl-b" scroll-down)        ; full page back
    ("z z" recenter)              ; zz — center cursor line
    ;; Folds (scheme/folding.scm; org/markdown use their own fold styles): za
    ;; toggle, zc close, zo open, zM fold everything, zR open everything, zj / zk
    ;; the next / previous fold header.
    ("z a" fold-toggle-at-point)
    ("z c" fold-close-at-point)
    ("z o" fold-open-at-point)
    ("z shift-m" fold-all)
    ("z shift-r" fold-show-all)
    ("z j" fold-next-header)
    ("z k" fold-previous-header)))

;; Structural motions (tree-sitter): ]m [m / ]f [f — next / previous function
;; start, ]M [M / ]F [F — function end; ]] [[ — next / previous class (section)
;; start, ][ [] — its end. ]d [d — next / previous diagnostic.
;; Each row is (key category forward? end?); the command names follow from the
;; row — `evil-{next,previous}-{category}-{start,end}` (+ `-visual`, defined
;; above) — and the operator motion is `evil-ts-motion` on the same arguments.
(define (evil-ts-motion-name category forward ends)
  (string-append "evil-" (if forward "next" "previous") "-" category
                 "-" (if ends "end" "start")))
(define (evil-scheme-bool b) (if b "#t" "#f"))
(for-each
 (lambda (b)
   (let* ((key (car b)) (category (cadr b)) (forward (caddr b)) (ends (list-ref b 3))
          (name (evil-ts-motion-name category forward ends)))
     (define-key "evil-normal" key name)
     (define-keys-in '("evil-visual" "evil-visual-line") (list (list key (string-append name "-visual"))))
     (define-key "evil-operator" key
                 (string-append "evil-ts-motion \"" category "\" "
                                (evil-scheme-bool forward) " " (evil-scheme-bool ends)))))
 (list
  (list "] m"       "function" #t #f)
  (list "[ m"       "function" #f #f)
  (list "] shift-m" "function" #t #t)
  (list "[ shift-m" "function" #f #t)
  (list "] f"       "function" #t #f)
  (list "[ f"       "function" #f #f)
  (list "] shift-f" "function" #t #t)
  (list "[ shift-f" "function" #f #t)
  (list "] ]"       "class" #t #f)
  (list "[ ["       "class" #f #f)
  (list "] ["       "class" #t #t)
  (list "[ ]"       "class" #f #t)))
(define-key "evil-normal" "] d" 'evil-next-diagnostic)
(define-key "evil-normal" "[ d" 'evil-previous-diagnostic)

;; C-a — increment the number at/after the cursor (decimal, hex, binary; a count
;; adds that much). Visual: C-a on each selected line, g C-a / g C-x
;; progressively. Vim's C-x (decrement) is off by default because C-x is the
;; Emacs prefix (C-x C-s, C-x b, …) that stays live in Normal state — turn it
;; on with (evil-enable-ctrl-x-decrement); `g -` decrements regardless.
(define-key "evil-normal" "ctrl-a" 'evil-increment)
(define-key "evil-normal" "g -" 'evil-decrement)
(define-keys-in '("evil-visual" "evil-visual-line")
  '(("ctrl-a" evil-visual-increment)
    ("g ctrl-a" evil-visual-increment-progressive)
    ("g ctrl-x" evil-visual-decrement-progressive)
    ("g -" evil-visual-decrement)))
(define (evil-enable-ctrl-x-decrement)
  (define-key "evil-normal" "ctrl-x" 'evil-decrement)
  (define-keys-in '("evil-visual" "evil-visual-line") '(("ctrl-x" evil-visual-decrement))))

;; (`>>` / `<<` and every other operator + motion pair live in the operator
;; grammar above: `>` / `<` are operators, doubled for the current line.)

;; --- Emacs chords vim owns in Normal state ----------------------------------
;; Unbound Ctrl chords fall through to the Emacs dispatch, which is what keeps
;; C-x C-s / M-x / C-g working under evil. But four of those Emacs defaults
;; EDIT the buffer, and in Normal state a vim user pressing them expects
;; something else entirely — `C-o` above all, which is vim's jump-back and Emacs's
;; `open-line`, so it silently inserted a newline. Shadow them:
;;   C-o / C-i (and TAB, the same key in a terminal) → the jump list: back
;;        to where G, /, n, %, '', gd, … started, and forward again
;;   C-k / C-y / C-t → undefined, like vim (beep instead of edit)
(define (evil-undefined)
  (message "Not a Normal-state command (Emacs binding shadowed by evil)"))
(define-key "evil-normal" "ctrl-o" 'evil-jump-backward) ; C-o — older jump position
(define-key "evil-normal" "ctrl-i" 'evil-jump-forward)  ; C-i — newer (TAB too, unless a mode binds it)
(define-key "evil-normal" "ctrl-k" 'evil-undefined)     ; was kill-line

;; --- windows: C-w … (Vim's window commands) -----------------------------------
;; h/j/k/l move by direction (also C-h/C-j/C-k/C-l after C-w), w/W cycle, p the
;; previous window, t/b top-left/bottom-right; s/v split, n new buffer, c/q
;; close, o only; = balance, +/- height, </> width, _/| maximize; H/J/K/L move
;; the window to the far side, x exchange, r/R rotate. Counts repeat (3 C-w +).
;; Emacs users get the same as M-x windmove-left/… and balance-windows (C-x +).
(for-each
 (lambda (b)
   (define-key "evil-normal" (string-append "ctrl-w " (car b)) (cdr b)))
 (list (cons "h" "windmove-left") (cons "j" "windmove-down")
       (cons "k" "windmove-up") (cons "l" "windmove-right")
       (cons "ctrl-h" "windmove-left") (cons "ctrl-j" "windmove-down")
       (cons "ctrl-k" "windmove-up") (cons "ctrl-l" "windmove-right")
       (cons "left" "windmove-left") (cons "down" "windmove-down")
       (cons "up" "windmove-up") (cons "right" "windmove-right")
       (cons "w" "other-window") (cons "ctrl-w" "other-window")
       (cons "shift-w" "previous-window-any-frame")
       (cons "p" "evil-window-mru") (cons "ctrl-p" "evil-window-mru")
       (cons "t" "evil-window-top-left") (cons "b" "evil-window-bottom-right")
       (cons "s" "split-window-below") (cons "shift-s" "split-window-below")
       (cons "ctrl-s" "split-window-below")
       (cons "v" "split-window-right") (cons "ctrl-v" "split-window-right")
       (cons "n" "evil-window-new") (cons "ctrl-n" "evil-window-new")
       (cons "c" "delete-window") (cons "q" "delete-window") (cons "ctrl-q" "delete-window")
       (cons "o" "delete-other-windows") (cons "ctrl-o" "delete-other-windows")
       (cons "=" "balance-windows")
       (cons "+" "enlarge-window") (cons "-" "shrink-window")
       (cons ">" "enlarge-window-horizontally") (cons "<" "shrink-window-horizontally")
       (cons "_" "evil-window-set-height") (cons "|" "evil-window-set-width")
       (cons "shift-h" "evil-window-move-far-left") (cons "shift-j" "evil-window-move-very-bottom")
       (cons "shift-k" "evil-window-move-very-top") (cons "shift-l" "evil-window-move-far-right")
       (cons "x" "evil-window-exchange") (cons "ctrl-x" "evil-window-exchange")
       (cons "r" "evil-window-rotate-downwards") (cons "ctrl-r" "evil-window-rotate-downwards")
       (cons "shift-r" "evil-window-rotate-upwards")))
(define-key "evil-normal" "ctrl-y" 'evil-undefined)     ; was yank
(define-key "evil-normal" "ctrl-t" 'evil-undefined)     ; was transpose-chars

;; --- insert state -----------------------------------------------------------
(define-key "evil-insert" "escape" 'evil-normal-state)
(define-key "evil-insert" "ctrl-r" "evil-insert-register %c") ; C-r x — insert register x

;; --- visual states (motions extend; the mark is active) ---------------------
;; One motion table shared by all three Visual maps, then what charwise and
;; linewise share, then each map's own keys. Charwise-only motions (e ( ) f t ;
;; , B %) are not bound in the line / block maps, and the case / shift / join /
;; fill / paragraph / mark / screen-line keys are not bound in the block map.
(define-keys-in *evil-visual-maps*
  '(("h" backward-char)
    ("j" next-line)
    ("k" previous-line)
    ("w" forward-word-start)
    ("b" backward-word-start)
    ("0" move-beginning-of-line)
    ("$" move-end-of-line)
    ("g g" beginning-of-buffer)
    ("shift-g" end-of-buffer)
    ("o" exchange-point-and-mark)       ; o — swap selection ends / block corners
    ("shift-w" forward-bigword-start)   ; W / E — WORD motions
    ("shift-e" forward-bigword-end)
    ("escape" evil-normal-state)))

;; Charwise + linewise Visual.
(define-keys-in '("evil-visual" "evil-visual-line")
  '(("{" evil-backward-paragraph-visual) ; { / } — extend by paragraph
    ("}" evil-forward-paragraph-visual)
    ("p" evil-visual-paste)              ; p — paste over selection
    ("u" evil-visual-downcase)           ; u — lowercase selection
    ("shift-u" evil-visual-upcase)       ; U — uppercase selection
    ("~" evil-visual-toggle-case)        ; ~ — toggle case
    ("g q" evil-visual-fill)             ; gq — format selected lines
    ("g w" evil-visual-fill)
    (">" evil-visual-indent)             ; > / < — shift selected lines
    ("<" evil-visual-outdent)
    ("shift-j" evil-visual-join)         ; J — join selected lines
    ("r" evil-visual-replace-char)       ; r<char> — replace every char
    ("ctrl-d" evil-scroll-down)          ; half-page, extending
    ("ctrl-u" evil-scroll-up)
    ("'" "evil-goto-mark-line %c")
    ("`" "evil-goto-mark %c")
    ("shift-h" evil-window-top-visual)
    ("shift-m" evil-window-middle-visual)
    ("shift-l" evil-window-bottom-visual)))

;; Charwise Visual (`v`).
(define-keys "evil-visual"
  '(("l" evil-visual-forward-char)
    ("e" evil-forward-word-end)          ; e — end of word (extends)
    ("(" evil-backward-sentence-visual)
    (")" evil-forward-sentence-visual)
    ("f" evil-find-char-forward-visual)  ; f/F/t/T — extend to char
    ("shift-f" evil-find-char-backward-visual)
    ("t" evil-till-char-forward-visual)
    ("shift-t" evil-till-char-backward-visual)
    (";" evil-find-repeat-visual)        ; ; , — repeat f/t (extends)
    ("," evil-find-repeat-reverse-visual)
    ("d" evil-visual-delete)
    ("x" evil-visual-delete)
    ("y" evil-visual-yank)
    ("c" evil-visual-change)             ; c/s — change selection
    ("s" evil-visual-change)
    ("shift-b" backward-bigword-start)
    ("%" evil-matchit-visual)            ; % — extend to matching bracket
    ("v" evil-normal-state)              ; v again exits
    ("shift-v" evil-visual-line-state)   ; switch to line-wise
    ("ctrl-v" evil-visual-block-state))) ; switch to block-wise

;; --- visual line state (`V`: whole-line selection; j/k extend by line) -------
;; The selection is rounded out to whole lines in the core, so the motions here
;; just move point; `d`/`y` act line-wise. `I`/`A` are vim's blockwise insert /
;; append: they drop a cursor at the start / end of every selected line, so the
;; text you type (then Escape) lands on all of them at once.
(define-keys "evil-visual-line"
  '(("l" forward-char)
    ("d" evil-visual-line-delete)
    ("x" evil-visual-line-delete)
    ("y" evil-visual-line-yank)
    ("c" evil-visual-line-change)        ; c/s — change selected lines
    ("s" evil-visual-line-change)
    ("shift-i" evil-visual-insert)       ; I — insert at each line start
    ("shift-a" evil-visual-append)       ; A — append at each line end
    ("v" evil-visual-state)              ; switch to charwise visual
    ("shift-v" evil-normal-state)        ; V again exits
    ("ctrl-v" evil-visual-block-state))) ; switch to block-wise

;; --- visual block state (`C-v`: rectangular column selection) ----------------
;; The selection is a rectangle between two corners; the renderer highlights only
;; the column strip (not whole lines). Motions move the cursor corner. `I`/`A`
;; insert/append down the block's left/right column on every row at once (vim's
;; block-insert); `d`/`x` delete the rectangle and `y` yanks it.
(define-keys "evil-visual-block"
  '(("l" forward-char)
    ("d" evil-block-delete)
    ("x" evil-block-delete)
    ("y" evil-block-yank)
    ("c" evil-block-change)              ; c — change the rectangle
    ("s" evil-block-change)
    ("r" evil-block-replace-char)        ; r<char> — replace the rectangle
    ("shift-i" evil-block-insert)        ; I — insert down the left column
    ("shift-a" evil-block-append)        ; A — append down the right column
    ("v" evil-visual-state)              ; switch to charwise visual
    ("shift-v" evil-visual-line-state)   ; switch to line-wise
    ("ctrl-v" evil-normal-state)))       ; C-v again exits

;; --- binding commands by identity (not by name string) ----------------------
;; A keymap stores a NAME string and evals "(name)" on the keypress. To let you
;; bind the *command itself* — `lsp-find-references`, not "lsp-find-references" —
;; Bind `cmd` under `chord` in keymap `km`. Delegates to `core.scm`'s `bind-key`,
;; which handles 'symbol, "string", and procedure targets uniformly.
(define (evil-bind-key km chord cmd)
  (bind-key km chord cmd))

;; --- per-major-mode evil bindings (Emacs `evil-define-key` / evil-leader) ----
;; Bindings in the keymap "evil-<state>:<major-mode>" shadow the global
;; "evil-<state>" keymap, but only in buffers of that major mode. The major mode
;; is the language name for code buffers ("rust", "go", "typescript", "steel",
;; "python", …) — the same name the highlighter uses.
;;
;;   (evil-define-key "normal" "rust" "space g g" 'lsp-find-definition)
;;
;; binds SPC g g to go-to-definition in Rust buffers only (pass a 'name symbol; a
;; bare command identifier or a "name" string also work). Elsewhere SPC g g keeps
;; whatever the global evil-normal keymap says.

;; Bind one key (procedure or name) in a major-mode-scoped evil keymap.
(define (evil-define-key state mode chord command)
  (evil-bind-key (string-append "evil-" state ":" mode) chord command))

;; Bind many (chord . command) pairs across several major modes for one state —
;; the analogue of Emacs's `(dolist (mode …) (evil-leader/set-key-for-mode …))`.
(define (evil-define-keys-for-modes state modes bindings)
  (for-each
   (lambda (mode)
     (for-each
      (lambda (b) (evil-define-key state mode (car b) (cdr b)))
      bindings))
   modes))

;; --- leader key -------------------------------------------------------------
;; Doom/Spacemacs-style leader (Emacs `evil-leader`). Plain evil has no leader;
;; this opt-in layer lets you bind chords *relative* to a leader key and swap
;; that key in one place. The leader is a normal config variable — `SPC` by
;; default; override it in init.scm with `evil-set-leader` BEFORE defining your
;; leader bindings, since each chord is expanded when it's bound (changing the
;; leader afterward does not move bindings already made):
;;
;;   (evil-set-leader "comma")                    ; or "space" (default), "space space", …
;;   (evil-set-leader-alt "ctrl-space")           ; or "alt-space" (default), "" for none
;;   (evil-leader-set "n n" 'next-buffer)         ; <leader> n n   (global, normal state)
;;   (evil-leader-set-for-modes '("rust" "go")    ; <leader> g g / g r in those modes only
;;     (list (cons "g g" 'lsp-find-definition)
;;           (cons "g r" 'lsp-rename)))
;;
;; Commands may be a 'name symbol (canonical), a "name" string, or a bare
;; procedure identifier (the latter lets editor tooling resolve the reference),
;; same as `evil-define-key`.
;;
;; Global leader chords work EVERYWHERE, not just in file buffers: each one is
;; also bound in the "evil-leader" keymap, which the editor consults in special
;; buffers (magit, dired, package dashboards — whose own keymaps otherwise hide
;; the global evil-normal map) and terminals. Where a plain key must type — a
;; terminal, Insert state — the ALT leader (Doom's `doom-leader-alt-key`, M-SPC
;; by default) opens the same chords: `M-SPC n o` in a pod shell works like
;; `SPC n o` in a file.
(define *evil-leader* "space")
(define *evil-leader-alt* "alt-space")

;; Set the leader to a chord string ("space", "comma", "space space", …).
(define (evil-set-leader key) (set! *evil-leader* key))

;; Set the alt leader (a Ctrl/Alt chord, so it can't collide with typing), or
;; "" to disable it. Like the leader, set it BEFORE your bindings.
(define (evil-set-leader-alt key) (set! *evil-leader-alt* key))

;; Prefix a chord with the current leader; "" yields the bare leader key.
(define (evil-leader-chord chord)
  (if (equal? chord "") *evil-leader* (string-append *evil-leader* " " chord)))

;; Every full sequence a leader chord is reachable by: the leader, plus the alt
;; leader when one is set.
(define (evil-leader-sequences chord)
  (let ((main (evil-leader-chord chord)))
    (if (equal? *evil-leader-alt* "")
        (list main)
        (list main
              (if (equal? chord "")
                  *evil-leader-alt*
                  (string-append *evil-leader-alt* " " chord))))))

;; Bind one leader chord in the global normal-state map (`evil-leader/set-key`)
;; and in the "evil-leader" map special buffers / terminals / Insert consult.
(define (evil-leader-set chord command)
  (for-each
   (lambda (seq)
     (evil-bind-key "evil-normal" seq command)
     (evil-bind-key "evil-leader" seq command))
   (evil-leader-sequences chord)))

;; Bind many (chord . command) leader pairs across major modes for normal state
;; (`evil-leader/set-key-for-mode` over a list of modes). Works for special
;; buffer modes too ("k8s-mode", "magit-status", …): their evil-normal:<mode>
;; overlay shadows the global leader there.
(define (evil-leader-set-for-modes modes bindings)
  (evil-define-keys-for-modes "normal" modes
    (apply append
           (map (lambda (b)
                  (map (lambda (seq) (cons seq (cdr b)))
                       (evil-leader-sequences (car b))))
                bindings))))

;; --- evil-collection: special read-only buffers -----------------------------
;; Macros' "special" buffers (magit, dired, dired-sidebar, grep, …) drive their own
;; keymaps, so the global evil keymaps don't apply there. Like Emacs's
;; `evil-collection`, this layer overlays vim-style keys onto those buffers.
;;
;; The editor consults an `evil-normal:<major>` keymap for a special buffer ONLY
;; when evil-mode is active, and BEFORE the buffer's own keymap. So whatever we
;; bind here is (a) inert under plain Emacs — the buffer's Emacs-default keys
;; show through untouched — and (b) able to shadow a default key under evil
;; (e.g. magit's `k`=discard becomes `k`=up; magit then re-exposes discard on
;; `x` in its own `evil-normal:magit-status` overlay). It's all just keymaps:
;; override any of this in init.scm with `(define-key "evil-normal:<mode>" …)`.

;; Read-only special modes that get vim motion. Extend in init.scm by
;; `(set! *evil-collection-modes* (cons "my-mode" *evil-collection-modes*))`.
;; (Editable special buffers like `git-commit-mode` are intentionally absent —
;; you type into them, so they use the normal insert/normal states.)
(define *evil-collection-modes*
  (list "magit-status" "magit-log-mode" "dired-mode" "dired-sidebar-mode"
        "ibuffer-mode" "grep-mode" "occur-mode" "compile-mode"
        "diagnostics-mode" "help-mode" "diff-mode" "ediff-mode"
        "vundo-mode" "shell-output-mode" "async-shell-mode"
        "skim-source-mode" "plot-mode" "welcome-mode" "multiplexer-mode"
        "org-roam-backlinks-mode" "org-roam-unlinked-mode"
        "org-roam-graph-mode" "org-agenda-mode" "org-columns-mode"))
(define (evil-set-collection-modes! modes) (set! *evil-collection-modes* modes))

;; Vim motion shared by every special buffer. Only `j`/`k` by default: single
;; `g` is `refresh` in several of these modes, so a `g g` top-motion would
;; shadow it — left out deliberately. `n`/`p` keep working from the base keymap.
;; Parameterized over the overlay prefix so the helix collection (helix.scm,
;; which requires this file) shares the exact same binding set.
(define (modal-collection-bind-mode prefix mode)
  (let ((km (string-append prefix mode)))
    (define-key km "j" 'next-line)
    (define-key km "k" 'previous-line)))
(define (evil-collection-bind-mode mode)
  (modal-collection-bind-mode "evil-normal:" mode))

;; Install the overlay across every mode in `*evil-collection-modes*`. Called
;; once below as part of loading the evil layer; safe to re-run after extending
;; the list.
(define (evil-collection-init)
  (for-each evil-collection-bind-mode *evil-collection-modes*))
(evil-collection-init)

;; Plain-text result buffers (compile / grep / occur output) are read-only text
;; you read and scroll like a file, so they earn the full read-only motion set on
;; top of the shared `j`/`k`: `h`/`l`, word motions, line ends, `G`, and half-page
;; `C-d`/`C-u` (the editor routes those ctrl chords through this overlay too).
;; `g g` is deliberately left off so a single `g` stays free for each mode's own
;; key (compile's recompile, grep's refresh); jump to the top with `C-u` or `k`.
;; Not folded into the shared `evil-collection-bind-mode` because the modal
;; buffers (magit/dired) already bind several of these keys (`b`, `l`, `$`, `^`).
(define (modal-collection-bind-readonly-motion prefix mode)
  (let ((km (string-append prefix mode)))
    (define-keys km
      '(("h" backward-char)
        ("l" forward-char)
        ("w" forward-word-start)
        ("b" backward-word-start)
        ("e" evil-forward-word-end)
        ("0" move-beginning-of-line)
        ("$" move-end-of-line)
        ("^" evil-first-non-blank)
        ("shift-g" evil-goto-last-line)
        ("ctrl-d" evil-scroll-down)
        ("ctrl-u" evil-scroll-up)))))
(define (evil-collection-bind-readonly-motion mode)
  (modal-collection-bind-readonly-motion "evil-normal:" mode))

(for-each evil-collection-bind-readonly-motion
          (list "compile-mode" "grep-mode" "occur-mode"
                "diff-mode" "help-mode" "shell-output-mode"
                "async-shell-mode" "skim-source-mode"))

;; Selecting text in a special buffer from the keyboard (evil or helix): `v` /
;; `V`, when the buffer leaves them unbound, start a charwise / linewise
;; selection, `y` copies it and `escape` ends it (the core owns those keys, see
;; special_select.rs). While it is live these motions extend it, ahead of the
;; buffer's own keys; anything unbound here still reaches the buffer.
(define-keys "special-select"
  '(("h" backward-char)
    ("j" next-line)
    ("k" previous-line)
    ("l" evil-visual-forward-char)
    ("w" forward-word-start)
    ("b" backward-word-start)
    ("e" evil-forward-word-end)
    ("shift-w" forward-bigword-start)
    ("shift-e" forward-bigword-end)
    ("0" move-beginning-of-line)
    ("$" move-end-of-line)
    ("^" evil-first-non-blank)
    ("g g" beginning-of-buffer)
    ("shift-g" end-of-buffer)
    ("ctrl-d" evil-scroll-down)
    ("ctrl-u" evil-scroll-up)
    ("o" exchange-point-and-mark)))

;; --- counts ------------------------------------------------------------------
;; These take their count as `(prefix-count)` and run once (`5G` = line 5,
;; `3yy` = three lines, `2fx` = second x). Everything else under a count simply
;; repeats (`3w`, `3dw`, …), squashed into one undo step by the core.
(for-each set-count-aware!
          '(evil-delete-line evil-yank-line evil-change-line
            evil-delete-char evil-delete-char-backward
            evil-join-line evil-goto-first-line evil-goto-last-line
            evil-replace-char indent-region outdent-region
            evil-find-char-forward evil-find-char-backward
            evil-till-char-forward evil-till-char-backward
            evil-find-char-forward-visual evil-find-char-backward-visual
            evil-till-char-forward-visual evil-till-char-backward-visual
            evil-find-repeat evil-find-repeat-reverse
            evil-find-repeat-visual evil-find-repeat-reverse-visual
            evil-forward-sentence evil-backward-sentence
            evil-forward-sentence-visual evil-backward-sentence-visual
            evil-repeat evil-macro-play evil-replace-with
            evil-window-top evil-window-bottom
            evil-window-top-visual evil-window-bottom-visual
            evil-increment evil-decrement evil-visual-increment evil-visual-decrement
            evil-visual-increment-progressive evil-visual-decrement-progressive
            evil-next-diagnostic evil-previous-diagnostic
            evil-next-function-start evil-previous-function-start
            evil-next-function-end evil-previous-function-end
            evil-next-class-start evil-previous-class-start
            evil-next-class-end evil-previous-class-end
            evil-next-function-start-visual evil-previous-function-start-visual
            evil-next-function-end-visual evil-previous-function-end-visual
            evil-next-class-start-visual evil-previous-class-start-visual
            evil-next-class-end-visual evil-previous-class-end-visual))

;; --- jumps ---------------------------------------------------------------------
;; Commands that are "jumps" in Vim's sense: run from a key, they record the
;; jump list (C-o / C-i) and the '' mark first. Extend with your own
;; `(set-jump-command! 'my-command)`.
(for-each set-jump-command!
          '(evil-goto-first-line evil-goto-last-line beginning-of-buffer end-of-buffer
            evil-search-forward evil-search-backward evil-search-next evil-search-previous
            evil-search-word-forward evil-search-word-backward
            evil-matchit evil-forward-paragraph evil-backward-paragraph
            evil-forward-sentence evil-backward-sentence
            evil-window-top evil-window-middle evil-window-bottom
            lsp-find-definition lsp-find-references lsp-find-implementation
            lsp-find-type-definition imenu
            evil-next-class-start evil-previous-class-start
            evil-next-diagnostic evil-previous-diagnostic))
