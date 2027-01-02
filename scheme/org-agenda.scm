;; requires: core folding bookmarks narrow org-core org-babel
;; Org-mode clocking, refile/archive, agenda, capture templates, tags, links, and column view.

;; ===========================================================================
;; Layer 7d — clocking (CLOCK lines in a LOGBOOK drawer) + clock table
;; ===========================================================================
;; Minutes since the epoch for an Org stamp "[YYYY-MM-DD … HH:MM]" (no time → 0).
(define (org--stamp-minutes stamp)
  (let ((days (org--date-str->days stamp))
        (tc (regexp-captures "([0-9]{2}):([0-9]{2})" stamp)))
    (if (not days) #f
        (+ (* days 1440)
           (if (null? tc) 0 (+ (* 60 (string->number (nth tc 1))) (string->number (nth tc 2))))))))
(define (org--fmt-duration mins)
  (string-append (number->string (quotient mins 60)) ":" (pad2 (modulo mins 60))))
(define (org--now-stamp) (current-time "%Y-%m-%d %a %H:%M"))

;; Last content line of H's own section (before its first child / next heading).
(define (org--entry-content-end H)
  (let ((lines (org--lines)) (n (org--total-lines)))
    (let loop ((i (+ H 1)))
      (cond ((>= i n) (- n 1))
            ((org--heading-level (nth lines i)) (- i 1))
            (else (loop (+ i 1)))))))

;; (start . end) line indices of the :NAME: … :END: drawer in H's section, or #f.
(define (org--named-drawer-bounds H name)
  (let ((lines (org--lines)) (e (org--entry-content-end H))
        (pat (string-append "^[ \t]*:" name ":[ \t]*$")))
    (let loop ((i (+ H 1)))
      (cond ((> i e) #f)
            ((>= (string-match pat (nth lines i)) 0)
             (let end ((j (+ i 1)))
               (cond ((> j e) #f)
                     ((>= (string-match "^[ \t]*:END:[ \t]*$" (nth lines j)) 0) (cons i j))
                     (else (end (+ j 1))))))
            (else (loop (+ i 1)))))))

;; Prepend a LOGBOOK entry to H (creating the drawer below any PROPERTIES/planning).
(define (org--logbook-add H entry)
  (let ((b (org--named-drawer-bounds H "LOGBOOK")))
    (if b
        (org--insert-lines-after (car b) (list (string-append "  " entry)))
        (let* ((pb (org--property-drawer-bounds H))
               (after (if pb (cdr pb) (org--planning-end H))))
          (org--insert-lines-after after (list "  :LOGBOOK:" (string-append "  " entry) "  :END:"))))))

;; The line index of an open clock (CLOCK: [start] with no end) anywhere, or #f.
(define (org--open-clock-line)
  (let ((lines (org--lines)) (n (org--total-lines)))
    (let loop ((i 0))
      (cond ((>= i n) #f)
            ((>= (string-match "^[ \t]*CLOCK:[ \t]*\\[[^]]*\\][ \t]*$" (nth lines i)) 0) i)
            (else (loop (+ i 1)))))))

;; C-c C-x C-i — start a clock on the heading at point.
(define-command (org-clock-in)
  (let ((H (org--heading-line-at-point)))
    (if (not H) (message "Not on a heading")
        (if (org--open-clock-line) (message "A clock is already running")
            (begin (org--logbook-add H (string-append "CLOCK: [" (org--now-stamp) "]"))
                   (message "Clock started"))))))

;; C-c C-x C-o — stop the running clock, recording the elapsed time.
(define-command (org-clock-out)
  (let ((i (org--open-clock-line)))
    (if (not i) (message "No running clock")
        (let* ((line (org--line-text i))
               (start (nth (regexp-captures "\\[([^]]*)\\]" line) 1))
               (now (org--now-stamp))
               (mins (max 0 (- (org--stamp-minutes (string-append "[" now "]"))
                               (org--stamp-minutes (string-append "[" start "]"))))))
          (org--replace-line i (string-append "  CLOCK: [" start "]--[" now "] =>  "
                                              (org--fmt-duration mins)))
          (message (string-append "Clocked " (org--fmt-duration mins)))))))

(define (org--delete-lines a b)
  (let* ((n (org--total-lines))
         (sb (org--line-start a))
         (be (+ (org--line-start b) (utf8-length (org--line-text b)))))
    (cond ((< (+ b 1) n) (replace-region sb (+ be 1) ""))
          ((> a 0) (replace-region (- sb 1) be ""))
          (else (replace-region sb be "")))))

;; C-c C-x C-x — discard the running clock.
(define-command (org-clock-cancel)
  (let ((i (org--open-clock-line)))
    (if (not i) (message "No running clock")
        (begin (org--delete-lines i i) (message "Clock canceled")))))

;; --- clock table ------------------------------------------------------------
(define (org--parse-clock-mins line)
  (let ((c (regexp-captures "=>[ \t]*([0-9]+):([0-9]{2})" line)))
    (if (null? c) #f (+ (* 60 (string->number (nth c 1))) (string->number (nth c 2))))))
(define (org--acc-add acc key m)
  (if (alist-ref acc key)
      (map (lambda (e) (if (equal? (car e) key) (cons (car e) (+ (cdr e) m)) e)) acc)
      (append acc (list (cons key m)))))

;; (total . ((title . minutes) …)) of all clocked time, attributed to the nearest
;; enclosing heading.
(define (org--clock-table-rows)
  (let loop ((ls (org--lines)) (cur "(before first heading)") (acc '()) (total 0))
    (if (null? ls)
        (cons total acc)
        (let* ((line (car ls)) (lvl (org--heading-level line)))
          (if lvl
              (loop (cdr ls) (nth (org--parse-headline line) 3) acc total)
              (let ((m (org--parse-clock-mins line)))
                (if m (loop (cdr ls) cur (org--acc-add acc cur m) (+ total m))
                    (loop (cdr ls) cur acc total))))))))

(define (org--clocktable-lines)
  (let* ((data (org--clock-table-rows)) (total (car data)) (rows (cdr data)))
    (org--format-table
     (append
      (list "| Headline | Time |" "|-+-|"
            (string-append "| *Total time* | *" (org--fmt-duration total) "* |"))
      (map (lambda (e) (string-append "| " (car e) " | " (org--fmt-duration (cdr e)) " |")) rows)))))

;; Bounds of a #+BEGIN: clocktable … #+END: block enclosing line L, or #f.
(define (org--clocktable-bounds L)
  (let ((lines (org--lines)) (n (org--total-lines)))
    (let up ((i (min L (- n 1))))
      (cond ((< i 0) #f)
            ((>= (string-match "^[ \t]*#\\+BEGIN:[ \t]+clocktable" (nth lines i)) 0)
             (let dn ((j (+ i 1)))
               (cond ((>= j n) #f)
                     ((>= (string-match "^[ \t]*#\\+END:" (nth lines j)) 0) (cons i j))
                     (else (dn (+ j 1))))))
            ((and (< i L) (>= (string-match "^[ \t]*#\\+END:" (nth lines i)) 0)) #f)
            (else (up (- i 1)))))))

;; C-c C-x C-r — insert or refresh a clock report (dynamic clocktable block).
(define-command (org-clock-report)
  (let* ((L (buffer-line)) (b (org--clocktable-bounds L))
         (block (append (list "#+BEGIN: clocktable :maxlevel 3")
                        (org--clocktable-lines) (list "#+END:"))))
    (if b (org--replace-line-range (car b) (cdr b) block)
        (org--insert-lines-after L block))
    (message "Clock report updated")))


;; ===========================================================================
;; Layer 7e — refile + archive
;; ===========================================================================

;; (root-level . subtree-lines) for the subtree rooted at heading H.
(define (org--subtree-text H)
  (let* ((lines (org--lines)) (headings (org--headings))
         (ctotal (org--content-line-count lines))
         (lvl (nth (org--find-heading headings H) 1))
         (E (org--subtree-end H lvl headings ctotal)))
    (cons lvl (org--slice lines H E))))

;; Shift the depth of every heading line in `lines` by `delta` (clamped ≥ 1 star).
(define (org--shift-levels lines delta)
  (map (lambda (l)
         (let ((lvl (org--heading-level l)))
           (cond ((not lvl) l)
                 ((> delta 0) (string-append (string-repeat "*" delta) l))
                 ((< delta 0) (substring l (min (- 0 delta) (- lvl 1)) (string-length l)))
                 (else l))))
       lines))

(define (org--delete-subtree H)
  (let* ((lines (org--lines)) (headings (org--headings))
         (ctotal (org--content-line-count lines))
         (lvl (nth (org--find-heading headings H) 1))
         (E (org--subtree-end H lvl headings ctotal)))
    (org--delete-lines H E)))

;; Insert `block` as the last child of the heading at `tline` (level `tlvl`) in
;; the on-disk file `path`. #t once written. Reads strictly: a file that exists
;; but can't be read as text raises rather than being rewritten from "".
(define (org--insert-into-file path tline tlvl block)
  (let* ((lines (split-many (read-file-strict path) "\n")) (n (length lines))
         (E (org--subtree-end-in lines tline tlvl))
         (before (org--slice lines 0 E))
         (after (org--slice lines (+ E 1) (- n 1))))
    (write-file path (join-lines (append before block after)))))

;; Reorder within the current buffer: move the subtree at H under heading tline.
(define (org--inbuffer-refile H tline tlvl)
  (let* ((lines (org--lines)) (total (length lines))
         (ctotal (org--content-line-count lines)) (headings (org--headings))
         (slvl (nth (org--find-heading headings H) 1))
         (E (org--subtree-end H slvl headings ctotal))
         (block (org--shift-levels (org--slice lines H E) (- (+ tlvl 1) slvl)))
         (Et (org--subtree-end tline tlvl headings ctotal))
         (without (append (org--slice lines 0 (- H 1)) (org--slice lines (+ E 1) (- total 1))))
         (blocklen (+ (- E H) 1))
         ;; The target's end sits after the moved block (a later heading, or an
         ;; ANCESTOR whose subtree contains it): removing the block shifts it up.
         (insert-idx (if (>= Et E) (- (+ Et 1) blocklen) (+ Et 1)))
         (newlines (append (org--slice without 0 (- insert-idx 1)) block
                           (org--slice without insert-idx (- (length without) 1)))))
    (org--replace-all (join-lines newlines))))

;; Candidate "Title  (file)" → (path line level), rebuilt on each refile.
(define *org-refile-map* '())
(define *org--refile-source* -1)
(define (org--refile-file-targets path)
  ;; Live lines for the current file: an unsaved edit above the target would
  ;; otherwise point the refile at the wrong heading.
  (let ((lines (org--file-lines path)) (bn (basename path)))
    (let loop ((ls lines) (i 0) (acc '()))
      (if (null? ls) (reverse acc)
          (let ((lvl (org--heading-level (car ls))))
            (if lvl
                (let ((cand (string-append (nth (org--parse-headline (car ls)) 3)
                                           "  (" bn ")")))
                  (set! *org-refile-map* (cons (cons cand (list path i lvl)) *org-refile-map*))
                  (loop (cdr ls) (+ i 1) (cons cand acc)))
                (loop (cdr ls) (+ i 1) acc)))))))
(define (org--collect-refile-candidates)
  (set! *org-refile-map* '())
  (let loop ((files (org--agenda-file-list)) (acc '()))
    (if (null? files) acc (loop (cdr files) (append acc (org--refile-file-targets (car files)))))))

;; C-c C-w — refile the subtree at point under a chosen heading.
(define-command (org-refile)
  (let ((H (org--heading-line-at-point)))
    (if (not H) (message "Not on a heading")
        (begin (set! *org--refile-source* H)
               (completing-read "Refile to: " (org--collect-refile-candidates)
                                'org--refile-finish)))))
(define (org--refile-finish cand)
  (let ((tgt (alist-ref *org-refile-map* cand)))
    (if (not tgt) (message "No such refile target")
        (let* ((H *org--refile-source*)
               (tpath (nth tgt 0)) (tline (nth tgt 1)) (tlvl (nth tgt 2)))
          (cond
            ;; Same file however it's spelled (`~`, relative, symlinked).
            ((same-file? tpath (org--current-file-path))
             (let ((E (org--subtree-end H (nth (org--find-heading (org--headings) H) 1)
                                        (org--headings) (length (org--lines)))))
               (if (and (>= tline H) (<= tline E))
                   (message "Can't refile a subtree under itself")
                   (begin (org--inbuffer-refile H tline tlvl)
                          (message (string-append "Refiled to " (basename tpath)))))))
            ;; Writing to disk under a buffer that visits the file would be lost
            ;; (or clobber it) when that buffer is saved.
            ((find-buffer-visiting tpath)
             (message (string-append (basename tpath)
                                     " is open in a buffer: save and kill it, then refile")))
            (else
             (let* ((st (org--subtree-text H))
                    (block (org--shift-levels (cdr st) (- (+ tlvl 1) (car st)))))
               ;; Only drop the subtree once it is safely in the target file.
               (if (org--insert-into-file tpath tline tlvl block)
                   (begin (org--delete-subtree H)
                          (message (string-append "Refiled to " (basename tpath))))
                   (message (string-append "Refile failed: could not write " tpath))))))))))

;; Add the property line `prop` (":KEY: value") to the heading that heads
;; `block` (a subtree's lines): into its :PROPERTIES: drawer when it has one,
;; else in a new drawer. Either way the drawer sits after all contiguous
;; planning lines — SCHEDULED/DEADLINE/CLOSED must stay directly under the
;; heading to count.
(define (org--block-add-property block prop)
  (let* ((head (car block))
         (split (let loop ((ls (cdr block)) (acc '()))
                  (if (and (pair? ls) (org--planning-line? (car ls)))
                      (loop (cdr ls) (cons (car ls) acc))
                      (cons (reverse acc) ls))))
         (plan (car split))
         (body (cdr split)))
    (if (and (pair? body) (>= (string-match "^[ \t]*:PROPERTIES:[ \t]*$" (car body)) 0))
        (let loop ((ls (cdr body)) (acc (list (car body))))
          (cond ((null? ls) (append (list head) plan (reverse acc) (list (string-append "  " prop))))
                ((>= (string-match "^[ \t]*:END:[ \t]*$" (car ls)) 0)
                 (append (list head) plan (reverse acc) (list (string-append "  " prop)) ls))
                (else (loop (cdr ls) (cons (car ls) acc)))))
        (append (list head) plan (list "  :PROPERTIES:" (string-append "  " prop) "  :END:") body))))

;; C-c C-x C-a — archive the subtree to <file>_archive.
(define (org--archive-file-path) (string-append (org--current-file-path) "_archive"))
(define-command (org-archive-subtree)
  (let ((H (org--heading-line-at-point)))
    (cond
      ((not H) (message "Not on a heading"))
      ;; Writing to disk under a buffer that visits the archive would be lost
      ;; (or clobber it) when that buffer is saved — as for refile.
      ((find-buffer-visiting (org--archive-file-path))
       (message (string-append (basename (org--archive-file-path))
                               " is open in a buffer: save and kill it, then archive")))
      (else
        (let* ((block (cdr (org--subtree-text H)))
               (with-time (org--block-add-property
                           block (string-append ":ARCHIVE_TIME: [" (org--now-stamp) "]")))
               (apath (org--archive-file-path))
               (existing (read-file-strict apath))
               (sep (if (or (equal? existing "") (ends-with? existing "\n")) "" "\n")))
          ;; Only drop the subtree once it is safely in the archive file.
          (if (write-file apath (string-append existing sep (join-lines with-time) "\n"))
              (begin
                (org--delete-subtree H)
                (message (string-append "Archived to " (basename apath))))
              (message (string-append "Archive failed: could not write " apath))))))))


;; ===========================================================================
;; Layer 7f — capture templates
;; ===========================================================================
;; Each template is (KEY DESCRIPTION TARGET TEMPLATE-STRING) where TARGET is
;;   (list "file" PATH)               → append to the file, or
;;   (list "file+headline" PATH HEAD) → append under heading HEAD in PATH.
;; The template string may contain %? (point / prompt), %t %T (active date /
;; datetime), %u %U (inactive date / datetime). Example, from init.scm:
;;   (set! *org-capture-templates*
;;     (list (list "t" "Todo" (list "file" "~/org/inbox.org") "* TODO %?\n  %U")
;;           (list "n" "Note" (list "file+headline" "~/org/notes.org" "Notes")
;;                 "* %?\n  %U")))
;; (*org-capture-templates* itself is defined back in Layer 4 so org-capture can
;; see it.)
(define (org--capture-template-by-key key)
  (let loop ((es *org-capture-templates*))
    (cond ((null? es) #f) ((equal? (nth (car es) 0) key) (car es)) (else (loop (cdr es))))))

;; Non-interactive placeholder expansion (everything but %?).
(define (org--expand-template s)
  (let* ((today (org--days->date-str (org--today-days)))
         (s (replace-regexp-in-string "%T" (string-append "<" (org--now-stamp) ">") s))
         (s (replace-regexp-in-string "%t" (string-append "<" today ">") s))
         (s (replace-regexp-in-string "%U" (string-append "[" (org--now-stamp) "]") s))
         (s (replace-regexp-in-string "%u" (string-append "[" today "]") s)))
    s))
;; `$` in a replace-regexp-in-string replacement is a group reference; double it
;; so user text (a captured "$5 lunch") is inserted literally.
(define (org--expand-template-final s input)
  (replace-regexp-in-string "%\\?" (replacement-literal input) s))

(define (org--capture-pick)
  (completing-read "Template: "
    (map (lambda (e) (string-append (nth e 0) " — " (nth e 1))) *org-capture-templates*)
    'org--capture-chosen))
(define (org--capture-chosen cand)
  (let* ((key (car (split-many cand " ")))
         (tmpl (org--capture-template-by-key key)))
    (if (not tmpl) (message "No such template")
        (let ((expanded (org--expand-template (nth tmpl 3))))
          (if (>= (string-match "%\\?" (nth tmpl 3)) 0)
              (read-string "Capture: "
                           (lambda (input)
                             (org--capture-commit tmpl (org--expand-template-final expanded input))))
              (org--capture-commit tmpl (org--expand-template-final expanded "")))))))

(define (org--capture-under-headline headline text lines)
  ;; File the captured `text` under HEADLINE in a file whose content is LINES
  ;; (already split; org--capture-commit also uses them for the last-stored
  ;; offset). Inserted after the headline's subtree end, as a child of it.
  ;; Returns (new-text . index of the FIRST inserted line in it), or #f when
  ;; the headline is missing (the caller then appends instead).
  (let* ((n (length lines))
         (hidx (let loop ((i 0))
                 (cond ((>= i n) #f)
                       ((let ((l (nth lines i)))
                          (and (org--heading-level l)
                               (equal? (nth (org--parse-headline l) 3) headline))) i)
                       (else (loop (+ i 1)))))))
    (if (not hidx)
        #f
        (let* ((hlvl (org--heading-level (nth lines hidx)))
               (E (org--subtree-end-in lines hidx hlvl))
               (before (org--slice lines 0 E))
               (after (org--slice lines (+ E 1) (- n 1))))
          ;; before is lines[0..E] INCLUSIVE, so the captured text starts one
          ;; line BELOW the subtree's last line — at E+1, not at the
          ;; headline's own index.
          (cons (join-lines (append before (org--as-child-lines text hlvl) after))
                (+ E 1))))))

;; The lines of captured `text` re-leveled so its top heading becomes a child of
;; a level-`plvl` heading (a "* %?" template filed under "** Inbox" lands as
;; "*** …", as in Emacs). Text without headings is left as is.
(define (org--as-child-lines text plvl)
  (let* ((lines (split-many text "\n"))
         (top (let loop ((ls lines) (m #f))
                (if (null? ls) m
                    (let ((l (org--heading-level (car ls))))
                      (loop (cdr ls) (if (and l (or (not m) (< l m))) l m)))))))
    (if top (org--shift-levels lines (- (+ plvl 1) top)) lines)))

(define (org--capture-commit tmpl text)
  (let* ((target (nth tmpl 2))
         (path (org--resolve-path (nth target 1)))
         (entry (string-trim text))
         (append-it
          (lambda (existing)
            (org--bookmark-last-stored path existing (org--append-sep existing) entry)
            (org--capture-appended existing text))))
    (org--edit-file path
      (if (equal? (car target) "file+headline")
          (lambda (existing)
            (let* ((lines (if (equal? existing "") '() (split-many existing "\n")))
                   (filed (org--capture-under-headline (nth target 2) text lines)))
              (message "Captured")
              (if filed
                  ;; The captured text was inserted after the headline's
                  ;; subtree: its first line is the line at index (cdr filed)
                  ;; in the new text (org--rows-byte-prefix gives that line's
                  ;; byte offset, counting the unmodified lines before it).
                  (begin
                    (bookmark-store "org-capture-last-stored" path
                                    (org--rows-byte-prefix lines (cdr filed)) (cdr filed) 0
                                    (bookmark-clip entry) "")
                    (car filed))
                  (append-it existing))))
          (lambda (existing)
            (message "Captured")
            (append-it existing))))))


;; ===========================================================================
;; Layer 4 — agenda + capture
;; ===========================================================================
;; The set of files (or directories) the agenda scans. If unset, every .org
;; file under the current project (or buffer directory). `*org--agenda-root*`
;; remembers the directory that opened `*Org Agenda*` so refreshing with `g`
;; (`org-agenda-redo`) inside `*Org Agenda*` does not lose the root.
(define *org-agenda-files* '())
(define *org--agenda-root* "")
(define (org-set-agenda-files lst) (set! *org-agenda-files* lst))
(define (org--expand-agenda-entry entry)
  (if (file-directory? entry)
      (filter (lambda (p) (ends-with? p ".org")) (walk-files entry))
      (list entry)))
(define (org--agenda-file-list)
  (if (not (null? *org-agenda-files*))
      (let loop ((xs *org-agenda-files*) (acc '()))
        (if (null? xs) acc
            (loop (cdr xs) (append acc (org--expand-agenda-entry (car xs))))))
      (let* ((cur-dir (if (equal? (current-buffer) "*Org Agenda*")
                          ""
                          (buffer-directory)))
             (dir (if (not (equal? cur-dir "")) cur-dir *org--agenda-root*))
             (root (if (equal? dir "") "" (or (project-root dir) dir))))
        (if (equal? root "")
            '()
            (begin
              (set! *org--agenda-root* root)
              (filter (lambda (p) (ends-with? p ".org")) (walk-files root)))))))

;; Every (date . kind) on a planning line, for SCHEDULED then DEADLINE — one
;; line may carry both (`DEADLINE: <…> SCHEDULED: <…>`), and the agenda lists
;; each date.
(define (org--planning-infos line)
  (let loop ((kinds (list "SCHEDULED" "DEADLINE")) (acc '()))
    (if (null? kinds)
        (reverse acc)
        (let ((c (regexp-captures (string-append (car kinds) ":[ \t]*[<\\[]([0-9]{4}-[0-9]{2}-[0-9]{2})")
                                  line)))
          (loop (cdr kinds) (if (null? c) acc (cons (cons (nth c 1) (car kinds)) acc)))))))

;; The lines of the agenda file `path`: the live buffer when it is the one being
;; edited (unsaved changes count, and line numbers match what RET / refile will
;; act on), else the file on disk.
(define (org--file-lines path)
  (if (and (org--active?) (same-file? path (org--current-file-path)))
      (org--lines)
      (split-many (read-file path) "\n")))

;; ":a:b:" / "a:b" → ("a" "b").
(define (org--split-tag-string s)
  (remove-equal "" (split-many s ":")))
;; a ∪ b, preserving a's order then b's new tags.
(define (org--union a b) (append a (filter (lambda (x) (not (member x a))) b)))

;; Scan one file → entries (path line date kind todo title tags) for headlines
;; that carry a TODO keyword and/or a planning date — one entry per planning
;; date. With `all?`, every headline yields exactly one entry (the tags view
;; matches plain tagged notes too). `tags` includes tags inherited from ancestor
;; headings (Emacs `org-use-tag-inheritance`). A `stack` of
;; (level . inherited-tags) tracks the heading ancestry as we descend.
(define (org--scan-file path . all)
  (let ((all? (and (not (null? all)) (car all))))
    (let loop ((ls (org--file-lines path)) (i 0) (stack '()) (acc '()))
      (if (null? ls)
          (reverse acc)
          (let ((line (car ls)))
            (if (org--heading-level line)
                (let* ((h (org--parse-headline line))
                       (lvl (string-length (nth h 0)))
                       (kw (nth h 1))
                       (title (nth h 3))
                       (own (org--split-tag-string (nth h 4)))
                       (stack2 (filter (lambda (e) (< (car e) lvl)) stack))
                       (tags (org--union (if (null? stack2) '() (cdr (car stack2))) own))
                       (plans (if (null? (cdr ls)) '() (org--planning-infos (nth ls 1))))
                       (plans (cond ((and all? (not (null? plans))) (list (car plans)))
                                    ((or all? (and kw (null? plans))) (list (cons "" "")))
                                    (else plans)))
                       (new (map (lambda (p) (list path i (car p) (cdr p) (or kw "") title tags))
                                 plans)))
                  (loop (cdr ls) (+ i 1) (cons (cons lvl tags) stack2)
                        (append (reverse new) acc)))
                (loop (cdr ls) (+ i 1) stack acc)))))))

(define (org--all-entries . all)
  (let loop ((files (org--agenda-file-list)) (acc '()))
    (if (null? files) acc
        (loop (cdr files) (append acc (org--scan-file (car files) (and (not (null? all)) (car all))))))))

;; Sort by date (undated entries last), lexically — ISO dates order correctly.
(define (org--entry-key e) (let ((d (nth e 2))) (if (equal? d "") "9999-99-99" d)))
(define (org--sort-entries es) (sort-by org--entry-key string<? es))

;; line-in-agenda-buffer → (path . src-line), for RET.
(define *org-agenda-targets* '())
(define (org--render-agenda entries)
  (set! *org-agenda-targets* '())
  (let loop ((es entries) (i 0) (lines '()) (faces '()))
    (if (null? es)
        (render-buffer "*Org Agenda*" "org-agenda-mode" (join-lines (reverse lines)) (reverse faces))
        (let* ((e (car es))
               (date (nth e 2)) (kind (nth e 3)) (todo (nth e 4)) (title (nth e 5))
               (tags (if (> (length e) 6) (nth e 6) '()))
               (text (string-append
                       (if (equal? date "") "             " (string-append date "  "))
                       (if (equal? kind "") "" (string-append (substring kind 0 (min 4 (string-length kind))) ": "))
                       (if (equal? todo "") "" (string-append todo " "))
                       title
                       (if (null? tags) "" (string-append "  :" (string-join tags ":") ":"))
                       "   " (basename (nth e 0)))))
          (set! *org-agenda-targets* (cons (cons i (cons (nth e 0) (nth e 1))) *org-agenda-targets*))
          (loop (cdr es) (+ i 1) (cons text lines)
                (cons (list i (if (org--done-keyword? todo) "org-done" "org-todo")) faces))))))

;; The view the *Org Agenda* buffer shows, as a thunk → entries, so `g`
;; recomputes THAT view (the TODO list, a tags match) rather than always
;; falling back to the full agenda.
(define *org--agenda-view* #f)
(define (org--agenda-show thunk)
  (set! *org--agenda-view* thunk)
  (org--render-agenda (thunk)))
;; g in *Org Agenda* — rebuild the current view from the files.
(define-command (org-agenda-redo)
  (if *org--agenda-view* (org--agenda-show *org--agenda-view*) (org-agenda)))

;; C-c a — agenda: every dated/TODO headline across the agenda files.
(define-command (org-agenda)
  (org--agenda-show (lambda () (org--sort-entries (org--all-entries)))))
;; C-c t — just the open TODO items.
(define-command (org-todo-list)
  (org--agenda-show
   (lambda ()
     (org--sort-entries (filter (lambda (e) (and (not (equal? (nth e 4) ""))
                                                 (not (org--done-keyword? (nth e 4)))))
                                (org--all-entries))))))

(define (org-agenda-visit)
  (let ((t (alist-ref *org-agenda-targets* (buffer-line))))
    ;; open-file is async: jump once the file's buffer is current.
    (when t (find-file-goto-line (car t) (cdr t)))))

;; C-c c — capture a TODO headline, appended to the capture file on disk.
(define *org-capture-target* #f)
(define (org-set-capture-file path) (set! *org-capture-target* path))
(define (org--capture-file)
  (or *org-capture-target*
      (let ((files (org--agenda-file-list)))
        (if (null? files) (path-join (buffer-directory) "inbox.org") (car files)))))
;; Capture templates (see Layer 7f for the engine). Defined here so org-capture,
;; below, can test it; populate from init.scm.
(define *org-capture-templates* '())
(define (org-set-capture-templates! templates)
  (set! *org-capture-templates* templates))
;; C-c c — capture. With no templates configured this is the simple "* TODO"
;; prompt; configure *org-capture-templates* (see Layer 7f) for the full flow.
(define-command (org-capture)
  (if (null? *org-capture-templates*)
      (read-string "Capture (TODO headline): " 'org--capture-finish)
      (org--capture-pick)))
(define (org--capture-finish text)
  (when (not (equal? (string-trim text) ""))
    (let ((path (org--capture-file))
          (entry (string-append "* TODO " (string-trim text))))
      (org--edit-file path
        (lambda (existing)
          (org--bookmark-last-stored path existing (org--append-sep existing) entry)
          (message (string-append "Captured to " (basename path)))
          (org--capture-appended existing entry))))))

;; Rewrite the Org file `path` with `edit`, a function from its text to the new
;; text. When a buffer visits `path` the change goes into that buffer (undoable,
;; left for the user to save): written to disk underneath it, the next save of
;; the buffer would silently drop it. Otherwise the file is rewritten
;; atomically. `edit` can run more than once — again on fresh text if the
;; buffer changes before the result lands — so its side effects (bookmark,
;; message) must be safe to repeat.
(define *org--file-edits* '())
(define (org--edit-file path edit)
  (set! *org--file-edits* (cons (cons path edit) (alist-remove *org--file-edits* path)))
  (edit-file-text path "org--file-edit-run"))
(define (org--file-edit-run path text)
  (let ((edit (alist-ref *org--file-edits* path)))
    (when edit (set-file-text path (edit text)))))

;; The newline that joins appended text to `existing`: none when it is empty or
;; already ends in one.
(define (org--append-sep existing)
  (if (or (equal? existing "") (ends-with? existing "\n")) "" "\n"))
(define (org--capture-appended existing text)
  (string-append existing (org--append-sep existing) text "\n"))

;; org-capture-last-stored: like Emacs's `org-capture` bookmarking the last
;; stored item — a bookmark named "org-capture-last-stored" lands on the
;; headline just inserted, so C-x r b jumps straight back to it.
(define (org--bookmark-last-stored path existing sep text)
  ;; The new text was appended after `existing` + `sep`; its line index is the
  ;; number of newlines BEFORE it (split-many of a file ending in \n yields a
  ;; trailing "", so len-1 is the newline count — and `sep` is part of the
  ;; prefix when `existing` doesn't already end in a newline).
  (bookmark-store "org-capture-last-stored" path
                  (+ (utf8-length existing) (utf8-length sep))
                  (- (length (split-many (string-append existing sep) "\n")) 1) 0
                  (bookmark-clip (string-trim text)) ""))


;; ===========================================================================
;; Layer 7g — tag search + custom agenda views
;; ===========================================================================
;; Match a tag expression against a tag list. "a+b" = AND, "a|b" = OR, and a
;; "-" before a term negates it — as a separator too, like Emacs: "work-done"
;; is work AND NOT done. Combine with care: "|" splits first.
(define (org--tag-match expr tags)
  (cond
    ((>= (string-match "\\|" expr) 0)
     (let any ((as (split-many expr "|")))
       (cond ((null? as) #f) ((org--tag-match (string-trim (car as)) tags) #t) (else (any (cdr as))))))
    (else
     ;; Tag names never contain "-", so "a-b" → "a+-b" splits into ("a" "-b").
     (let all ((ts (remove-equal "" (map string-trim
                                         (split-many (replace-regexp-in-string "-" "+-" expr) "+")))))
       (cond ((null? ts) #t)
             (else (let* ((t (car ts)) (neg (>= (string-match "^-" t) 0))
                          (name (if neg (substring t 1 (string-length t)) t))
                          (present (and (member name tags) #t)))
                     (if (if neg (not present) present) (all (cdr ts)) #f))))))))

;; C-c \ — show every entry whose (inherited) tags match an expression.
(define-command (org-tags-view) (read-string "Match tags (work+urgent, a|b, -done): " 'org--tags-view-finish))
(define (org--tags-view-finish expr)
  (org--agenda-show
   (lambda ()
     (org--sort-entries
      (filter (lambda (e) (and (> (length e) 6) (org--tag-match (string-trim expr) (nth e 6))))
              (org--all-entries #t))))))

;; Custom agenda commands: each is (KEY DESCRIPTION TYPE ARG), TYPE one of
;; "agenda", "todo" (ARG = keyword), "tags" (ARG = tag expression). e.g.
;;   (set! *org-agenda-custom-commands*
;;     (list (list "w" "Waiting" "todo" "WAITING")
;;           (list "u" "Urgent"  "tags" "urgent")))
(define *org-agenda-custom-commands* '())
(define (org-set-agenda-custom-commands! cmds)
  (set! *org-agenda-custom-commands* cmds))
(define-command (org-agenda-dispatch)
  (if (null? *org-agenda-custom-commands*)
      (org-agenda)
      (completing-read "Agenda command: "
        (map (lambda (c) (string-append (nth c 0) " — " (nth c 1))) *org-agenda-custom-commands*)
        'org--agenda-dispatch-run)))
(define (org--agenda-dispatch-run cand)
  (let* ((key (car (split-many cand " ")))
         (c (let loop ((cs *org-agenda-custom-commands*))
              (cond ((null? cs) #f) ((equal? (nth (car cs) 0) key) (car cs)) (else (loop (cdr cs)))))))
    (if (not c) (message "No such command")
        (let ((type (nth c 2)) (arg (if (> (length c) 3) (nth c 3) "")))
          (cond ((equal? type "tags") (org--tags-view-finish arg))
                ((equal? type "todo")
                 (org--agenda-show
                  (lambda ()
                    (org--sort-entries (filter (lambda (e) (equal? (nth e 4) arg)) (org--all-entries))))))
                (else (org-agenda)))))))


;; ===========================================================================
;; Layer 7h — link store/insert + footnotes
;; ===========================================================================
;; A ring of (TARGET . DESCRIPTION) links, pushed by org-store-link.
(define *org-stored-links* '())
;; C-c l — store a link to the current location (an id: link if the heading has
;; an :ID:, else a file: link).
(define-command (org-store-link)
  (let* ((H (org--heading-line-at-point))
         (link (if H
                   (let* ((title (nth (org--parse-headline (org--line-text H)) 3))
                          (id (org--entry-get-local H "ID")))
                     (if id (cons (string-append "id:" id) title)
                         (cons (string-append "file:" (org--current-file-path)) title)))
                   (cons (string-append "file:" (org--current-file-path)) (current-buffer)))))
    (set! *org-stored-links* (cons link *org-stored-links*))
    (message (string-append "Stored link: " (car link)))))

;; C-c C-l — insert a link, choosing from the stored ring or typing a target.
(define-command (org-insert-link)
  (if (null? *org-stored-links*)
      (read-string "Link target: " 'org--insert-link-target)
      (completing-read "Link: " (map car *org-stored-links*) 'org--insert-link-chosen)))
(define (org--insert-link-target target)
  (when (not (equal? (string-trim target) ""))
    (insert (string-append "[[" (string-trim target) "]]"))))
(define (org--insert-link-chosen target)
  (let ((p (let loop ((ls *org-stored-links*))
             (cond ((null? ls) #f) ((equal? (car (car ls)) target) (car ls)) (else (loop (cdr ls)))))))
    (if p (insert (string-append "[[" (car p) "][" (cdr p) "]]"))
        (insert (string-append "[[" target "]]")))))

;; The largest numeric footnote label in the buffer (0 if none).
(define (org--max-fn-number)
  (let loop ((s (buffer-string)) (mx 0))
    (let ((m (string-match "\\[fn:([0-9]+)\\]" s)))
      (if (< m 0) mx
          (let* ((c (regexp-captures "\\[fn:([0-9]+)\\]" s))
                 (consumed (+ m (utf8-length (car c)))))
            (loop (byte-drop s consumed) (max mx (string->number (nth c 1)))))))))
;; C-c C-x f — insert a numbered footnote reference and a definition stub at EOF.
;; The reference goes in FIRST: an edit moves the cursor to its end, so inserting
;; the definition first would carry the reference to the end of the file too.
;; Point finishes after the new definition's label, ready to type it (Emacs).
(define-command (org-footnote-new)
  (let* ((label (string-append "fn:" (number->string (+ 1 (org--max-fn-number)))))
         (ref (string-append "[" label "]")))
    (insert ref)
    (insert-at (+ (point-max) (utf8-length ref)) (string-append "\n" ref " "))
    (message (string-append "Footnote [" label "] — definition added at end of file"))))


;; ===========================================================================
;; Layer 7k — column view (read-only, driven by #+COLUMNS:)
;; ===========================================================================
(define *org-columns-default* "%40ITEM %TODO %PRIORITY %TAGS")
(define (org--columns-spec)
  (let loop ((ls (org--lines)))
    (cond ((null? ls) *org-columns-default*)
          (else (let ((c (regexp-captures "^[ \t]*#\\+COLUMNS:[ \t]*(.*)$" (car ls))))
                  (if (null? c) (loop (cdr ls)) (nth c 1)))))))
;; "%[width]NAME" tokens → list of (width . name).
(define (org--parse-columns spec)
  (let loop ((toks (remove-equal "" (split-many spec " "))) (acc '()))
    (if (null? toks) (reverse acc)
        (let ((c (regexp-captures "^%([0-9]*)([A-Za-z_]+)" (car toks))))
          (if (null? c) (loop (cdr toks) acc)
              (loop (cdr toks)
                    (cons (cons (if (equal? (nth c 1) "") 0 (string->number (nth c 1))) (nth c 2)) acc)))))))

;; Total clocked minutes in heading H's own section.
(define (org--heading-clocksum H)
  (let ((lines (org--lines)) (e (org--entry-content-end H)))
    (let loop ((i (+ H 1)) (sum 0))
      (if (> i e) sum
          (let ((m (org--parse-clock-mins (org--line-text-in lines i))))
            (loop (+ i 1) (if m (+ sum m) sum)))))))

(define (org--column-value H name)
  (let ((h (org--parse-headline (org--line-text H))))
    (cond
      ((equal? name "ITEM") (nth h 3))
      ((equal? name "TODO") (or (nth h 1) ""))
      ((equal? name "PRIORITY") (nth h 2))
      ((equal? name "TAGS") (nth h 4))
      ((equal? name "CLOCKSUM") (org--fmt-duration (org--heading-clocksum H)))
      (else (or (org-entry-get-inherited H name) "")))))

;; M-x org-columns — tabulate every heading's column values in a side buffer.
(define-command (org-columns)
  (let* ((names (map cdr (org--parse-columns (org--columns-spec))))
         (header (string-append "| " (string-join names " | ") " |"))
         (rows (map (lambda (h)
                      (let ((H (car h)) (lvl (nth h 1)))
                        (string-append "| "
                          (string-join
                           (map (lambda (nm)
                                  (let ((v (org--column-value H nm)))
                                    (if (equal? nm "ITEM") (string-append (string-repeat " " (* 2 (- lvl 1))) v) v)))
                                names)
                           " | ")
                          " |")))
                    (org--headings))))
    (render-buffer "*Org Columns*" "org-columns-mode"
                   (join-lines (org--format-table (append (list header "|-|") rows))) '())
    (message "Org columns")))

