;; requires: core

;; evil-mode — Vim-style modal editing, built on Macros' keymaps. The Rust side
;; only decides *when* plain keys are commands (Normal/Visual) vs. text (Insert);
;; every binding below is Scheme and fully overridable. Emacs keybindings are
;; the default; opt in to modal editing with (evil-mode) in your config (and
;; (evil-disable) to turn it back off). This mirrors GNU Emacs's evil-mode:
;; plain Vim modal editing, no leader key. Add your own leader in init.scm if
;; you want a Doom/Spacemacs-style menu.

;; --- composite operators (commands enqueue in order when a fn is called) ----
;; a — insert after the char under the cursor, but never past the line end: on
;; an empty line `forward-char` would step over the break onto the next line.
(define (evil-append)
  (when (< (point) (line-end-pos (point))) (forward-char))
  (evil-insert-state))
(define (evil-append-line) (move-end-of-line) (evil-insert-state))
(define (evil-insert-line) (evil-first-non-blank) (evil-insert-state)) ; I — first non-blank
(define (evil-open-below)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin (move-end-of-line) (newline) (evil-insert-state))))
(define (evil-open-above)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin (move-beginning-of-line) (open-line) (evil-insert-state))))
;; The typed count for a count-aware command (see `set-count-aware!` below),
;; at least 1. `(prefix-count)` itself is 0 when no count was typed.
(define (evil-count) (max 1 (prefix-count)))

;; The last accessible line a linewise op can reach: respects narrowing
;; (`point-min`..`point-max`) and excludes the phantom empty line after a
;; trailing "\n" that Vim doesn't count.
(define (evil-last-line)
  (let ((lo (point-min)) (mx (point-max)))
    (if (and (> mx lo) (equal? (buffer-substring (- mx 1) mx) "\n"))
        (line-of-pos (- mx 1))
        (line-of-pos mx))))

;; The `n` whole lines from point's line down (clamped at the last line), as
;; (start end eof?): `end` is past the last line's newline, or — when that line
;; is the buffer's last and has no newline — the buffer end, with eof? #t.
(define (evil-lines-range n)
  (let* ((p (point))
         (ln2 (min (evil-last-line) (+ (line-of-pos p) (- n 1))))
         (s (line-start-pos p))
         (le (line-end-pos (pos-at-char-column ln2 0))))
    (if (< le (point-max))
        (list s (+ le 1) #f)
        (list s le #t))))

;; dd / 3dd — delete whole lines linewise (with their newlines) into the
;; register. On the buffer's last line (no newline after it) the newline BEFORE
;; the lines goes instead, so no phantom empty line is left behind; the
;; register still gets plain "line" text and linewise paste adds the break.
(define (evil-delete-line)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((r (evil-lines-range (evil-count))))
        (evil-delete-lines (car r) (cadr r)))))
;; Visual-mode delete/yank are character-wise (the selection's exact range).
(define (evil-visual-delete)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      (begin (kill-region) (evil-set-charwise) (evil-normal-state))))
(define (evil-visual-yank)
  ;; Vim parks the cursor at the START of the yanked text, not at the end where
  ;; the motion left it — `goto-char` before leaving visual state (the region is
  ;; read from the pre-command snapshot, so `region-beginning` is still live).
  (let ((rb (region-beginning)))
    (kill-ring-save) (evil-set-charwise)
    (when (>= rb 0) (goto-char rb)))
  (evil-normal-state))
;; Visual-LINE delete/yank are line-wise: the visual region already covers whole
;; lines (incl. the trailing newline), so a following `p`/`P` pastes the vim way.
;; On the buffer's last line (no newline after it) the region stops at the
;; buffer end; drop the newline BEFORE it too, like `dd` there, so no empty
;; line is left behind.
(define (evil-visual-line-eof-start)   ; region start when the region hits EOF, else #f
  (let ((rb (region-beginning)) (re (region-end)) (mx (point-max)))
    (and (>= rb 0) (= re mx) (> rb 0)
         (not (equal? (buffer-substring (- re 1) re) "\n"))
         rb)))
(define (evil-visual-line-delete)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      (begin
        (let ((eof (evil-visual-line-eof-start)))
          (kill-region) (evil-set-linewise)
          (when eof (delete-region (- eof 1) eof)))
        (evil-normal-state))))
(define (evil-visual-line-yank)
  (let ((rb (region-beginning)))
    (kill-ring-save) (evil-set-linewise)
    (when (>= rb 0) (goto-char rb)))
  (evil-normal-state))
;; Normal-mode yanks (copy → kill ring AND the system clipboard). `kill-ring-save`
;; syncs the OS clipboard, so these reach cmd-v in other apps. Cursor is restored
;; to where the yank started, vim-style. Each marks the yank line- or char-wise
;; so a following `p`/`P` pastes the vim way.
(define (evil-yank-line)
  ;; yy / 3yy — line-wise: grab whole lines *including* their trailing newline,
  ;; so `p` drops them on fresh lines below. The cursor stays put (Vim).
  (let* ((p (point)) (r (evil-lines-range (evil-count))))
    (set-region (car r) (cadr r)) (kill-ring-save) (evil-set-linewise)
    (goto-char p)))

;; --- more operators & motions (the rest of the common Vim verbs) -------------
;; NOTE on the snapshot model: a command script reads buffer state (point,
;; line-bounds, buffer-substring, …) from a snapshot taken BEFORE it runs; the
;; motion/edit commands it calls are queued and applied afterwards. So a helper
;; must compute every position from synchronous reads up front — it can't move
;; then read the new point. `goto-char` also COLLAPSES any selection (it's
;; move-to), so the helpers that use it are bound in normal state only; visual
;; motions go through the extend-aware command procs (backward-char, forward-word…).

;; ^ — first non-blank of the current line. Where `^` and `I` land (Vim leaves
;; the cursor on the first non-blank, not column 0).
(define (evil-skip-blanks-to from end)   ; first non-blank byte in [from end), else end
  (let loop ((i from))
    (if (and (< i end)
             (let ((c (buffer-substring i (+ i 1)))) (or (equal? c " ") (equal? c "\t"))))
        (loop (+ i 1))
        i)))
(define (evil-first-non-blank)
  (let* ((b (line-bounds)) (s (car b)) (e (cadr b)))
    (goto-char (evil-skip-blanks-to s e))))

;; gg / G — first / last accessible line, on its first non-blank. Respects
;; narrowing (`point-min`..`point-max`).
;; `5G` / `5gg` — line 5 (1-based), clamped to the accessible line range.
(define (evil-goto-line-count n)
  (let* ((lo (point-min)) (mx (point-max))
         (first (line-of-pos lo))
         (ln (min (evil-last-line) (max first (- n 1))))
         (s (max lo (pos-at-char-column ln 0)))
         (e (min mx (line-end-pos s))))
    (goto-char (evil-skip-blanks-to s e))))
(define (evil-goto-first-line)
  (if (> (prefix-count) 0) (evil-goto-line-count (prefix-count)) (evil-goto-first-line-0)))
(define (evil-goto-last-line)
  (if (> (prefix-count) 0) (evil-goto-line-count (prefix-count)) (evil-goto-last-line-0)))
(define (evil-goto-first-line-0)
  (let* ((lo (point-min)) (mx (point-max))
         (end (min mx (line-end-pos lo))))
    (goto-char (evil-skip-blanks-to lo end))))
(define (evil-goto-last-line-0)
  (let* ((lo (point-min)) (mx (point-max))
         ;; ignore one trailing newline so a file/narrowed region ending in "\n"
         ;; doesn't land on a phantom empty line below the text.
         (end (if (and (> mx lo) (equal? (buffer-substring (- mx 1) mx) "\n")) (- mx 1) mx))
         (start (max lo (line-start-pos end))))
    (goto-char (evil-skip-blanks-to start end))))

;; e — end of word: land ON the last char of the current/next word. Backed by
;; the class-aware `forward-word-end` primitive (Vim `e`), NOT the old
;; forward-char + Emacs `forward-word` + backward-char dance: Emacs's motion
;; treats punctuation as a separator, so that form walked straight past a `);`
;; run instead of stopping on it, and `e` disagreed with `w` about where words
;; are. Kept as a wrapper so the visual maps can bind the same name.
(define (evil-forward-word-end) (forward-word-end))

;; x — delete the char under the cursor INTO the register (Vim `x` = `dl`), so a
;; following `p` can put it back. Char-wise; a no-op on an empty line.
(define (evil-delete-char)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      ;; 3x deletes up to 3 chars, never past the line end.
      (let* ((b (line-bounds)) (eol (min (point-max) (cadr b))) (p (point))
             (e (let loop ((i p) (n (evil-count)))
                  (if (or (<= n 0) (>= i eol)) i (loop (grapheme-forward i) (- n 1))))))
        (when (< p e)
          (kill-region-between p e) (evil-set-charwise)))))

;; X — delete the char before the cursor INTO the register (Vim `X` = `dh`).
;; Char-wise; never crosses past the start of the current line (or narrowing).
(define (evil-delete-char-backward)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((b (line-bounds)) (bol (max (point-min) (car b))) (p (point))
             (s (let loop ((i p) (n (evil-count)))
                  (if (or (<= n 0) (<= i bol)) i (loop (grapheme-backward i) (- n 1))))))
        (when (< s p)
          (kill-region-between s p) (evil-set-charwise)))))

;; D / d$ — delete to end of line.  C / c$ — change to end of line.
(define (evil-delete-to-eol)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin (set-mark) (move-end-of-line) (kill-region) (evil-set-charwise))))
(define (evil-change-to-eol)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin (set-mark) (move-end-of-line) (kill-region) (evil-insert-state))))

;; cc / S / 3cc — change whole lines: clear their text (keeping one line) and
;; insert on it.
(define (evil-change-line)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((r (evil-lines-range (evil-count))) (s (car r))
             (e (if (list-ref r 2) (cadr r) (- (cadr r) 1))))
        (when (< s e) (kill-region-between s e) (evil-set-linewise))
        (goto-char s)
        (evil-insert-state))))

;; s — substitute the char under the cursor (delete it, then insert).
(define (evil-substitute-char)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin (evil-delete-char) (evil-insert-state))))

;; dw / db, cw / cb — word operators. `dw` runs to the next word start (Vim `w`,
;; trailing space included); `cw` stops at the word end (Vim treats `cw` as `ce`).
;; Where a `w` operator stops: the next word start, but clamped to the line end
;; when that start is on a later line (Vim: `dw` on a line's last word deletes
;; to the end of the line; it never joins the next one).
(define (evil-word-op-end p)
  (let ((nx (word-forward-start p)) (le (line-end-pos p)))
    (if (and (> nx le) (< p le)) le nx)))
(define (evil-delete-word)
  (let ((p (point)))
    (kill-region-between p (evil-word-op-end p)) (evil-set-charwise)))
;; cw — Vim treats it as `ce`, but from INSIDE a word it stops at that word's
;; end (on its last char, `ce` would jump to the next word). So: kill to the end
;; of the char run under point (word, punctuation, or blanks).
(define (evil-change-word)
  (let ((p (point)) (r (evil-object-word #t)))
    (when (and r (< p (cdr r)))
      (kill-region-between p (cdr r)) (evil-set-charwise))
    (evil-insert-state)))

;; ~ — toggle the case of the char under the cursor; the replace leaves the
;; cursor on the next char, matching Vim's advance. Only cased letters change.
(define (evil-toggle-case)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((b (line-bounds)) (eol (cadr b)) (p (point)))
        (when (< p eol)
          ;; One grapheme, not one byte: `(+ p 1)` inside a multibyte letter (é)
          ;; read as "" and nothing changed. An uncased char just advances, as Vim.
          (let* ((q (grapheme-forward p))
                 (c (buffer-substring p q)) (up (string-upcase c)) (dn (string-downcase c)))
            (if (not (equal? up dn))
                (replace-region p q (if (equal? c up) dn up))
                (when (< q eol) (goto-char q))))))))

;; J — join the next line onto this one, collapsing its leading indentation to a
;; single space (Vim `J`). Kept self-contained here (evil.scm doesn't require
;; editing.scm).
;; With a count, `3J` joins 3 lines (2 joins). Like Vim, no space is added when
;; the next line is empty (after its indent), starts with `)`, or the line
;; already ends in a blank. Edits run bottom-up so earlier offsets stay valid.
(define (evil-join-sep e i mx)
  (let ((next (if (< i mx) (buffer-substring i (+ i 1)) "\n")))
    (if (or (equal? next "\n") (equal? next ")")
            (and (> e (line-start-pos e)) (evil-blank-pos? (- e 1))))
        ""
        " ")))
(define (evil-join-line)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((mx (point-max))
             (joins (max 1 (- (evil-count) 1)))
             ;; each join, top-down: (eol first-non-blank-of-next-line separator)
             (spots (let loop ((pos (point)) (k joins) (acc '()))
                      (let ((e (line-end-pos pos)))
                        ;; Require a next line after `e`: a trailing newline at EOF
                        ;; (`(+ e 1) == mx`) has nothing below it to join.
                        (if (or (<= k 0) (>= (+ e 1) mx))
                            (reverse acc)
                            (let ((i (let skip ((i (+ e 1)))
                                       (if (and (< i mx) (evil-blank-pos? i)) (skip (+ i 1)) i))))
                              (loop (+ e 1) (- k 1)
                                    (cons (list e i (evil-join-sep e i mx)) acc))))))))
        (when (not (null? spots))
          (for-each (lambda (sp) (replace-region (car sp) (cadr sp) (list-ref sp 2)))
                    (reverse spots))
          ;; Vim leaves the cursor at the last join point: its eol, shifted left by
          ;; what the earlier joins removed.
          (let loop ((ss spots) (removed 0))
            (let ((sp (car ss)))
              (if (null? (cdr ss))
                  (goto-char (- (car sp) removed))
                  (loop (cdr ss)
                        (+ removed (- (- (cadr sp) (car sp))
                                    (string-length (list-ref sp 2))))))))))))

;; gq / gw — Vim's format operator: re-wrap text at *fill-column* (80 by
;; default), continuing indentation and comment leaders. The wrap engine
;; (fill-text) and paragraph-bounds live in core.scm — loaded before this file,
;; and by the tests too. The evil layer binds concrete chords, so the common
;; forms are bound below: gqq / gqgq (current line), gqip / gqap (paragraph at
;; point), gq on a visual selection; gww is gqq with the cursor kept in place.
;; Snapshot model: read the range, wrap it, issue ONE replace-region.
(define (evil-fill-range s e keep-point)
  (when (< s e)
    (let ((new (fill-text (buffer-substring s e) (effective-fill-column))))
      (replace-region s e new)
      ;; gq leaves the cursor at the start of the formatted text; gw clamps the
      ;; old point into the new text (Vim restores it exactly).
      (goto-char (if keep-point (min (point) (+ s (utf8-length new))) s)))))
(define (evil-fill-line)      (let ((b (line-bounds))) (evil-fill-range (car b) (cadr b) #f)))
(define (evil-fill-paragraph)
  (let ((b (paragraph-bounds (point))))
    (when b (evil-fill-range (car b) (cadr b) #f))))
;; Visual gq: format the selected lines (the selection is rounded out to whole
;; lines; region-end is exclusive, so end-1 finds the last selected line).
(define (evil-visual-fill)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((rb (region-beginning)) (re (region-end)))
        (when (and (>= rb 0) (< rb re))
          (evil-fill-range (line-start-pos rb) (line-end-pos (max rb (- re 1))) #f))))
  (evil-normal-state))

;; --- paragraph motions ({ / }) ------------------------------------------------
;; Boundary positions live in core.scm (shared with Emacs M-{ / M-}). The
;; visual variants extend via `select-to` (goto-char would collapse).
(define (evil-forward-paragraph)         (goto-char  (paragraph-forward-pos (point))))
(define (evil-backward-paragraph)        (goto-char  (paragraph-backward-pos (point))))
(define (evil-forward-paragraph-visual)  (select-to  (paragraph-forward-pos (point))))
(define (evil-backward-paragraph-visual) (select-to  (paragraph-backward-pos (point))))

;; --- gJ ------------------------------------------------------------------------
;; gJ — join the next line up with NO space inserted (vim gJ): remove just the
;; newline, keeping the next line's indentation.
(define (evil-join-line-no-space)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((b (line-bounds)) (e (cadr b)))
        (when (< (+ e 1) (point-max)) (delete-region e (+ e 1))))))

;; --- visual p — paste over the selection ---------------------------------------
;; Replace the selection with the register: delete WITHOUT touching the kill
;; ring (delete-region, not kill-region), then paste before the collapsed
;; cursor. (Vim also yanks the replaced text; that nuance is skipped.)
(define (evil-visual-paste)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((rb (region-beginning)) (re (region-end)))
        (when (and (>= rb 0) (< rb re))
          (delete-region rb re)
          (evil-paste-before))))
  (evil-normal-state))

;; --- q / @ — keyboard macros in registers -----------------------------------
;; Vim-style recording on the kbd-macro engine (C-x ( / C-x ) / C-x e): `qa`
;; records into register a (`qA` appends), `q` again stops, `@a` replays it
;; (`3@a` three times), `@@` replays the last one, `@:` the last ex command.
;; The toggle's name contains "kbd-macro" so the recorder skips it (exprs
;; mentioning kbd-macro are never recorded into the macro itself). The
;; recording flag is READ FROM THE EDITOR, not tracked here, so `q` stays right
;; when the Emacs chords (C-x ( / C-x )) are used instead.
(define (evil-kbd-macro-toggle)
  (if (kbd-macro-recording?) (end-kbd-macro) (read-char "q-" 'evil-macro-record)))

;; --- f / F / t / T char find (+ ; and , repeat) ---------------------------------
;; Built on the core `read-char` primitive: pressing `f` arms a one-keystroke
;; capture; the next key arrives in the dispatch callback as a string. The
;; motion is line-local, vim-style. `;` repeats the last find, `,` reverses it;
;; the visual variants extend the selection instead of moving.
(define *evil-find-char* #f)     ; last sought char, for ; and ,
(define *evil-find-till* #f)     ; t/T (stop short) vs f/F (land on it)
(define *evil-find-forward* #t)
(define *evil-find-count* 1)     ; `2fx` — the count, captured when armed

;; Byte offset the find lands on, scanning the line of `pos`, or #f. `till`
;; stops one grapheme before (after, when backward) the match. Steps by
;; GRAPHEMES, not bytes: buffer-substring floors a mid-codepoint offset to the
;; char's start, so a byte-stepping backward scan could "match" a multibyte
;; `ch` at a mid-codepoint offset and hand goto-char an unaligned position.
(define (evil-find-target-at pos ch till forward)
  (let* ((ls (line-start-pos pos)) (le (line-end-pos pos)) (w (utf8-length ch)))
    (if forward
        (let loop ((i (grapheme-forward pos)))
          (cond ((or (<= i pos) (>= i le)) #f)
                ((equal? (buffer-substring i (+ i w)) ch)
                 (if till (grapheme-backward i) i))
                (else (loop (grapheme-forward i)))))
        (let loop ((i (grapheme-backward pos)))
          (cond ((or (>= i pos) (< i ls)) #f)
                ((equal? (buffer-substring i (+ i w)) ch)
                 (if till (+ i w) i))
                ((<= i ls) #f)
                (else (loop (grapheme-backward i))))))))

;; The `n`th match from `pos`, or #f when there are fewer (Vim then doesn't
;; move). A repeated `t` would re-find the char it's parked before, so each
;; further step searches from one grapheme on.
(define (evil-find-nth pos ch till forward n)
  (let loop ((p pos) (k n))
    (let ((tgt (evil-find-target-at p ch till forward)))
      (cond ((not tgt) #f)
            ((<= k 1) tgt)
            (else (loop (if till (if forward (grapheme-forward tgt) (grapheme-backward tgt)) tgt)
                        (- k 1)))))))
(define (evil-find-go tgt extend)
  (when tgt (if extend (select-to tgt) (goto-char tgt))))
(define (evil-find-dispatch ch)         ; armed from normal state
  (set! *evil-find-char* ch)
  (evil-find-go (evil-find-nth (point) ch *evil-find-till* *evil-find-forward* *evil-find-count*) #f))
(define (evil-find-dispatch-visual ch)  ; armed from visual states — extends
  (set! *evil-find-char* ch)
  (evil-find-go (evil-find-nth (point) ch *evil-find-till* *evil-find-forward* *evil-find-count*) #t))
(define (evil-find-arm till forward callback prompt)
  (set! *evil-find-till* till)
  (set! *evil-find-forward* forward)
  (set! *evil-find-count* (evil-count))
  (read-char prompt callback))
(define (evil-find-char-forward)         (evil-find-arm #f #t 'evil-find-dispatch "f-"))
(define (evil-find-char-backward)        (evil-find-arm #f #f 'evil-find-dispatch "F-"))
(define (evil-till-char-forward)         (evil-find-arm #t #t 'evil-find-dispatch "t-"))
(define (evil-till-char-backward)        (evil-find-arm #t #f 'evil-find-dispatch "T-"))
(define (evil-find-char-forward-visual)  (evil-find-arm #f #t 'evil-find-dispatch-visual "f-"))
(define (evil-find-char-backward-visual) (evil-find-arm #f #f 'evil-find-dispatch-visual "F-"))
(define (evil-till-char-forward-visual)  (evil-find-arm #t #t 'evil-find-dispatch-visual "t-"))
(define (evil-till-char-backward-visual) (evil-find-arm #t #f 'evil-find-dispatch-visual "T-"))
;; ; and , — repeat in the stored / opposite direction. `,` does not flip the
;; stored direction (vim: two `,` in a row go the same way, not back and forth).
(define (evil-find-repeat-dir forward extend)
  (when *evil-find-char*
    ;; After `tx` point is parked just before the `x`, so searching from point
    ;; re-finds that same `x` and never moves: a repeated till starts one
    ;; grapheme further on (Vim's `;` after `t` goes to before the NEXT `x`).
    (let* ((p (point))
           (from (if *evil-find-till*
                     (if forward (grapheme-forward p) (grapheme-backward p))
                     p)))
      (evil-find-go (evil-find-nth from *evil-find-char* *evil-find-till* forward (evil-count))
                    extend))))
(define (evil-find-repeat)                (evil-find-repeat-dir *evil-find-forward* #f))
(define (evil-find-repeat-reverse)        (evil-find-repeat-dir (not *evil-find-forward*) #f))
(define (evil-find-repeat-visual)         (evil-find-repeat-dir *evil-find-forward* #t))
(define (evil-find-repeat-reverse-visual) (evil-find-repeat-dir (not *evil-find-forward*) #t))

;; --- * / # — search the word under the cursor -----------------------------------
;; Builds a whole-word regex from the word at (or after) point, stores it as
;; the active search via `set-search-query` (so n/N repeat it), and jumps.
(define (evil-word-char? ch)
  (or (char=? ch #\_) (char-alphabetic? ch) (char-numeric? ch)))
(define (evil-blank-char? ch)
  (or (char=? ch #\space) (char=? ch #\tab)))
(define (evil-char-class ch)
  (cond ((evil-blank-char? ch) 'blank)
        ((evil-word-char? ch) 'word)
        (else 'punct)))

;; Partition `text` (starting at byte `ls`) into contiguous `(start end class)`
;; byte runs, walking full Unicode chars via `char-bytes` so multibyte words
;; (café, naïve, αβγ) stay intact and UTF-8 bytes are never split.
(define (evil--line-runs ls text)
  (let loop ((cs (string->list text)) (i ls) (cur-start #f) (cur-cls #f) (acc '()))
    (if (null? cs)
        (reverse (if cur-start (cons (list cur-start i cur-cls) acc) acc))
        (let* ((ch (car cs))
               (w (char-bytes ch))
               (cls (evil-char-class ch)))
          (cond ((not cur-start) (loop (cdr cs) (+ i w) i cls acc))
                ((eq? cls cur-cls) (loop (cdr cs) (+ i w) cur-start cur-cls acc))
                (else (loop (cdr cs) (+ i w) i cls
                            (cons (list cur-start i cur-cls) acc))))))))

(define (evil-word-char-pos? i)   ; char starting at byte i is a word char
  (let ((c (buffer-substring i (grapheme-forward i))))
    (and (> (string-length c) 0)
         (evil-word-char? (car (string->list c))))))
(define (evil-word-at-point)      ; (start . end) of the word at/after point, or #f
  (let* ((b (line-bounds)) (ls (car b)) (le (cadr b)) (p (point))
         (runs (evil--line-runs ls (buffer-substring ls le))))
    (let loop ((rs runs))
      (cond ((null? rs) #f)
            ((and (eq? (caddr (car rs)) 'word) (> (cadr (car rs)) p))
             (cons (car (car rs)) (cadr (car rs))))
            (else (loop (cdr rs)))))))
(define (evil-search-word forward)
  (let ((w (evil-word-at-point)))
    (when w
      (set-search-query
       (string-append "\\b" (regexp-quote (buffer-substring (car w) (cdr w))) "\\b")
       forward)
      ;; `#` searches back from the word's START, or mid-word it would just
      ;; find the word under the cursor.
      (when (not forward) (goto-char (car w)))
      (evil-search-next))))
(define (evil-search-word-forward)  (evil-search-word #t))
(define (evil-search-word-backward) (evil-search-word #f))

;; --- % — matching bracket --------------------------------------------------------
;; Jump between a bracket and its match, nesting-aware. The bracket is the char
;; under the cursor, or the first one to the right on the current line (vim).
;; A plain char scan: strings and comments are not understood.
(define (evil-matchit)        (let ((tg (evil-matchit-target))) (when tg (goto-char tg))))
(define (evil-matchit-visual) (let ((tg (evil-matchit-target))) (when tg (select-to tg))))
(define (evil-matchit-target)
  (let* ((b (line-bounds)) (le (cadr b)) (mx (point-max))
         (brackets (list "(" ")" "[" "]" "{" "}"))
         (start (let loop ((i (point)))
                  (cond ((>= i le) #f)
                        ((member (buffer-substring i (+ i 1)) brackets) i)
                        (else (loop (+ i 1)))))))
    (when start
      ;; One buffer read + a local char walk (byte offsets tracked through
      ;; multibyte chars via char-bytes) — not one buffer-substring FFI call
      ;; per byte, which is what a naive scan costs on a large file.
      (let* ((c (buffer-substring start (+ start 1)))
             (pair (cond ((or (equal? c "(") (equal? c ")")) (cons "(" ")"))
                         ((or (equal? c "[") (equal? c "]")) (cons "[" "]"))
                         (else (cons "{" "}"))))
             (open (car pair)) (close (cdr pair))
             (tgt (if (equal? c open)
                      ;; forward to the matching close
                      (let loop ((chars (cdr (string->list (buffer-substring start mx))))
                                 (i (+ start 1)) (d 1))
                        (if (null? chars)
                            #f
                            (let ((cs (list->string (list (car chars))))
                                  (w (char-bytes (car chars))))
                              (cond ((equal? cs open) (loop (cdr chars) (+ i w) (+ d 1)))
                                    ((equal? cs close)
                                     (if (= d 1) i (loop (cdr chars) (+ i w) (- d 1))))
                                    (else (loop (cdr chars) (+ i w) d))))))
                      ;; backward to the matching open (reversed walk, offsets
                      ;; descending: each char occupies [i-w, i))
                      (let loop ((chars (reverse (string->list (buffer-substring (point-min) start))))
                                 (i start) (d 1))
                        (if (null? chars)
                            #f
                            (let* ((cs (list->string (list (car chars))))
                                   (w (char-bytes (car chars)))
                                   (j (- i w)))
                              (cond ((equal? cs close) (loop (cdr chars) j (+ d 1)))
                                    ((equal? cs open)
                                     (if (= d 1) j (loop (cdr chars) j (- d 1))))
                                    (else (loop (cdr chars) j d)))))))))
        tgt))))

;; The linewise delete shared by `dd`, `dj`, `dip`, … over [s, e): on the
;; buffer's last line (no newline after it) the newline BEFORE the lines goes
;; too, so no phantom empty line is left; the cursor lands on the first
;; non-blank of the line that slides into place.
(define (evil-delete-lines s e)
  (let ((eof (and (= e (point-max))
                  (or (= e s) (not (equal? (buffer-substring (- e 1) e) "\n"))))))
    (kill-region-between s e)
    (evil-set-linewise)
    (if (and eof (> s 0))
        (let ((ls (line-start-pos (- s 1))))
          (delete-region (- s 1) s)
          (goto-char (evil-skip-blanks-to ls (- s 1))))
        (if (and (= e (point-max)) (> s 0))
            (goto-char (evil-skip-blanks-to (line-start-pos (- s 1)) (- s 1)))
            (goto-char (+ s (- (evil-skip-blanks-to e (line-end-pos e)) e)))))))


;; Blank / word-char byte predicates (word = [A-Za-z0-9_], vim's default-ish
;; iskeyword). A mid-codepoint byte reads as "" — treated as neither.
(define (evil-blank-pos? i)
  (let ((c (buffer-substring i (+ i 1)))) (or (equal? c " ") (equal? c "\t"))))

;; iw/aw — the run of word chars (or of non-blank punctuation) under point;
;; `a` adds trailing blanks, or leading ones when there are none trailing.
(define (evil-object-word inner)
  (let* ((b (line-bounds)) (ls (car b)) (le (cadr b)) (p (point)))
    (and (< p le)
         (let ((runs (evil--line-runs ls (buffer-substring ls le))))
           (let loop ((rs runs) (prev #f))
             (cond
               ((null? rs) #f)
               ((and (<= (car (car rs)) p) (< p (cadr (car rs))))
                (let* ((cur (car rs)) (s (car cur)) (e (cadr cur))
                       (nxt (if (pair? (cdr rs)) (cadr rs) #f)))
                  (cond (inner (cons s e))
                        ((and nxt (eq? (caddr nxt) 'blank)) (cons s (cadr nxt)))
                        ((and prev (eq? (caddr prev) 'blank)) (cons (car prev) e))
                        (else (cons s e)))))
               (else (loop (cdr rs) (car rs)))))))))

