;; requires: core feeds-parse
;; Feeds search/show buffers, HTTP fetching, commands, and keymaps.

;; ── search buffer ───────────────────────────────────────────────────────────
(define ef--search-help
  "  enter show · b browser · y copy link · r/u read/unread · +/- tag · s/c filter · g refresh · G fetch · ? menu · q quit")

;; " — fetching 2/5" while an update runs, else "".
(define (ef--progress)
  (if (ef--st 'fetching)
      (string-append " — fetching "
                     (number->string (- (ef--st 'fetch-total) (length (ef--st 'queue))))
                     "/" (number->string (ef--st 'fetch-total)))
      ""))

(define (ef--tags-suffix tags)
  (let ((shown (filter (lambda (t) (not (equal? t "unread"))) tags)))
    (if (null? shown) "" (string-append "(" (ef--join shown ",") ")"))))

;; Render the search buffer.
;;
;; `recompute?` — #t re-runs the filter (open / `g` / `s` / after a fetch);
;; #f redraws the EXISTING view (elfeed's semantics: marking an entry read
;; dims its line but does not evict it until the next explicit refresh, even
;; when the filter says +unread).
;;
;; `where` — cursor placement: 'top (first entry), 'keep (stay on the same
;; line), or an integer line number.
;;
;; Overlays paint the date (comment), feed (function) and tag (keyword)
;; columns with BUILT-IN faces so a runtime theme switch can't wipe them;
;; read entries dim whole-line, unread entries render BOLD: `feeds-unread`
;; is a colorless face carrying only the bold attribute (`set-face-bold` —
;; added to the editor core alongside this package; with no color entry the
;; paint path falls back to the theme's default text color). Re-seeded on
;; every render because a runtime `load-theme` wipes all face attributes.
(define (ef--ensure-faces) (set-face-bold "feeds-unread" #t))

(define (ef--search-render recompute? where)
  (let* ((prev-line (buffer-line))
         (ids (if recompute?
                  (ef--visible-ids)
                  (filter (lambda (id) (hash-try-get (ef--st 'db) id)) (ef--st 'view))))
         (db (ef--st 'db))
         (total (length (ef--st 'ids)))
         (header (string-append "Feeds — " (number->string (length ids)) "/"
                                (number->string total) " entries — filter: "
                                (ef--filter) (ef--progress)))
         (already? (equal? (current-buffer) "*feeds-search*")))
    (ef--st! 'view ids)
    (let loop ((rest ids) (idx 3)
               (abs (+ (ef--bytelen header) 1 (ef--bytelen ef--search-help) 1 1))
               (texts (list "" ef--search-help header))
               (faces (list (list 0 "keyword") (list 1 "comment")))
               (ospans '()))
      (if (null? rest)
          (begin
            (ef--ensure-faces)
            ((if already? render-buffer-quiet render-buffer)
             "*feeds-search*" "feeds-search-mode"
             (ef--join (reverse texts) "\n") (reverse faces))
            (clear-overlays)
            (for-each (lambda (sp) (overlay-set-face (nth sp 0) (nth sp 1) (nth sp 2)))
                      (reverse ospans))
            (goto-line (cond ((and (equal? where 'keep) already? (>= prev-line 3)) prev-line)
                             ((number? where) where)
                             (else 3))))
          (let* ((e (hash-try-get db (car rest)))
                 (tags (hash-try-get e 'tags))
                 (unread? (member "unread" tags))
                 (datef (ef--date-string (hash-try-get e 'date)))
                 (feedf (ef--fit (hash-try-get e 'feed-title) *feeds-feed-width*))
                 (titlef (ef--truncate (hash-try-get e 'title) *feeds-title-width*))
                 (tagsf (ef--tags-suffix tags))
                 (line (string-append datef "  " feedf "  " titlef
                                      (if (equal? tagsf "") "" "  ") tagsf))
                 (faces (cons (list idx (if unread? "feeds-unread" "comment")) faces))
                 (feed-start (+ abs 12))                        ; date is ASCII: 10+2 bytes
                 (feed-end (+ feed-start (ef--bytelen feedf)))
                 (ospans (cons (list abs (+ abs 10) "comment")
                               (cons (list feed-start feed-end "function") ospans)))
                 (ospans (if (equal? tagsf "")
                             ospans
                             (let ((tstart (+ feed-end 2 (ef--bytelen titlef) 2)))
                               (cons (list tstart (+ tstart (ef--bytelen tagsf)) "keyword")
                                     ospans)))))
            (loop (cdr rest) (+ idx 1) (+ abs (ef--bytelen line) 1)
                  (cons line texts) faces ospans))))))

;; The entry on the cursor's line, or #f.
(define (ef--entry-at-point)
  (let* ((line (buffer-line))
         (idx (- line (ef--st 'view-offset)))
         (view (ef--st 'view)))
    (if (and (>= idx 0) (< idx (length view)))
        (nth view idx)
        #f)))

;; ── show buffer ─────────────────────────────────────────────────────────────
;; A light HTML→text pass for entry content: block tags become line breaks,
;; list items get bullets, everything else is stripped, entities decoded, and
;; paragraphs wrapped. (For full pages, `b` opens the real browser.)
(define (ef--html->lines html)
  (let* ((s (ef--strip-cdata html))
         (s (replace-regexp-in-string "(?is)<(script|style)[^>]*>.*?</(script|style)>" " " s))
         (s (replace-regexp-in-string "(?i)<br\\s*/?>" "\n" s))
         (s (replace-regexp-in-string "(?i)<li[^>]*>" "\n• " s))
         (s (replace-regexp-in-string "(?i)</(p|div|li|ul|ol|h1|h2|h3|h4|h5|h6|blockquote|tr|pre|table|figure)>" "\n\n" s))
         (s (replace-regexp-in-string "(?i)<(p|h1|h2|h3|h4|h5|h6|blockquote|pre)[^>]*>" "\n\n" s))
         (s (replace-regexp-in-string "(?s)<[^>]*>" " " s))
         (s (ef--entities s))
         (s (replace-regexp-in-string "\r" "" s)))
    ;; wrap each paragraph line; squeeze blank runs
    (let loop ((ls (ef--split-char s #\newline)) (prev-blank #t) (out '()))
      (if (null? ls)
          (reverse out)
          (let ((t (ef--trim (replace-regexp-in-string "[ \t]+" " " (car ls)))))
            (cond
              ((equal? t "")
               (if prev-blank (loop (cdr ls) #t out) (loop (cdr ls) #t (cons "" out))))
              (else
               (let w ((ws (ef--wrap t *feeds-show-width*)) (out out))
                 (if (null? ws)
                     (loop (cdr ls) #f out)
                     (w (cdr ws) (cons (car ws) out)))))))))))

(define ef--show-help
  "  n/p next/prev · b browser · y copy link · u unread · +/- tag · ? menu · q back")

;; Show `id` and mark it read.
(define (ef--show id)
  (when (hash-try-get (ef--st 'db) id)
    (ef--st! 'current id)
    (ef--retag id "unread" 'remove)
    (ef--show-render id 0)))

;; Draw *feeds-entry* for `id` with the cursor on `line` — no read-state
;; change, so retagging from inside the entry can redraw the meta line.
(define (ef--show-render id line)
  (let ((e (hash-try-get (ef--st 'db) id)))
    (when e
      (let* ((meta (string-append (hash-try-get e 'feed-title) " — "
                                  (ef--date-string (hash-try-get e 'date))
                                  (let ((ts (ef--tags-suffix (hash-try-get e 'tags))))
                                    (if (equal? ts "") "" (string-append "  " ts)))))
             (head (list (hash-try-get e 'title)
                         meta
                         (hash-try-get e 'link)
                         ef--show-help
                         ""))
             (body (ef--html->lines (hash-try-get e 'content)))
             (faces (list (list 0 "keyword") (list 1 "function")
                          (list 2 "string") (list 3 "comment"))))
        ((if (equal? (current-buffer) "*feeds-entry*") render-buffer-quiet render-buffer)
         "*feeds-entry*" "feeds-show-mode"
         (ef--join (append head body) "\n") faces)
        (clear-overlays)
        (goto-line line)))))

;; ── fetching ────────────────────────────────────────────────────────────────
;; Parse the "feeds" option string — whitespace-separated `url` or
;; `url|tag,tag` tokens — to a list of (url . tag-strings).
(define (ef--parse-feeds-option s)
  (map (lambda (tok)
         (let ((parts (ef--split-char tok #\|)))
           (cons (car parts)
                 (if (null? (cdr parts))
                     '()
                     (filter (lambda (t) (not (equal? t "")))
                             (ef--split-char (car (cdr parts)) #\,))))))
       (filter (lambda (t) (not (equal? t "")))
               (ef--split-char (replace-regexp-in-string "\\s+" " " s) #\space))))

;; The configured feeds, normalized to (url . tag-strings): the "feeds"
;; option when set (the init.scm channel), else the *feeds-list* global.
(define (ef--feeds)
  (let ((opt (get-option "feeds")))
    (if (and (string? opt) (not (equal? (ef--trim opt) "")))
        (ef--parse-feeds-option opt)
        (map (lambda (f)
               (if (list? f)
                   (cons (car f)
                         (map (lambda (t) (if (symbol? t) (symbol->string t) t)) (cdr f)))
                   (cons f '())))
             *feeds-list*))))

(define (ef--fetch-next)
  (let ((q (ef--st 'queue)))
    (if (null? q)
        (begin
          (ef--st! 'fetching #f)
          (ef--db-save)
          (when (equal? (current-buffer) "*feeds-search*")
            (ef--search-render #t 'keep))
          (message (string-append "feeds: update done — "
                                  (number->string (ef--st 'new-count)) " new"
                                  (let ((errs (ef--st 'err-count)))
                                    (if (> errs 0)
                                        (string-append ", " (number->string errs) " failed")
                                        "")))))
        (let ((feed (car q)))
          (ef--st! 'queue (cdr q))
          (ef--st! 'fetching feed)
          (when (equal? (current-buffer) "*feeds-search*")
            (ef--search-render #f 'keep))           ; progress in the header
          (message (string-append "feeds: fetching " (car feed) " …"))
          (http-request "GET" (car feed)
                        (list "User-Agent" *feeds-user-agent*
                              "Accept" "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.8")
                        ""
                        'feeds--on-response)))))

;; `http-request` delivers "<status>\n<body>" in one string; split at the
;; first newline only (the body has plenty of its own).
(define (ef--split-status payload)
  (let loop ((cs (string->list payload)) (acc '()))
    (cond ((null? cs) (cons (list->string (reverse acc)) ""))
          ((char=? (car cs) #\newline)
           (cons (list->string (reverse acc)) (list->string (cdr cs))))
          (else (loop (cdr cs) (cons (car cs) acc))))))

(define (feeds--on-response payload)
  (let ((feed (ef--st 'fetching)))
    (when feed                               ; a stray/late callback is dropped
      (let* ((sp (ef--split-status payload))
             (status (or (string->number (ef--trim (car sp))) 0))
             (body (cdr sp)))
        (if (or (< status 200) (>= status 300))
            (begin
              (ef--st! 'err-count (+ (ef--st 'err-count) 1))
              (message (string-append "feeds: " (car feed) " → HTTP "
                                      (number->string status))))
            (let* ((parsed (ef--parse-feed body))
                   (added (ef--db-merge (car feed) (car parsed) (cdr feed) (cdr parsed))))
              (ef--st! 'new-count (+ (ef--st 'new-count) added)))))
      (ef--fetch-next))))

;; ── commands ────────────────────────────────────────────────────────────────
(define (feeds)
  (ef--db-load)
  (unless (member (current-buffer) '("*feeds-search*" "*feeds-entry*"))
    (ef--st! 'origin (current-buffer)))
  (ef--search-render #t 'top)
  (when (null? (ef--st 'ids))
    (message (if (null? (ef--feeds))
                 "feeds: no feeds configured — set the \"feeds\" option"
                 "feeds: database empty — press G to fetch"))))

(define (feeds-update)
  (ef--db-load)
  (cond
    ((ef--st 'fetching) (message "feeds: an update is already running"))
    ((null? (ef--feeds)) (message "feeds: no feeds configured — set the \"feeds\" option"))
    (else
     (ef--st! 'queue (ef--feeds))
     (ef--st! 'fetch-total (length (ef--feeds)))
     (ef--st! 'new-count 0)
     (ef--st! 'err-count 0)
     (ef--fetch-next))))

(define (feeds-search-show)
  (let ((id (ef--entry-at-point)))
    (if id (ef--show id) (message "feeds: no entry on this line"))))

(define (ef--link id)
  (let ((e (and id (hash-try-get (ef--st 'db) id))))
    (if e (hash-try-get e 'link) "")))

(define (ef--browse id)
  (let ((link (ef--link id)))
    (if (equal? link "")
        (message "feeds: entry has no link")
        (begin (open-url link) (message (string-append "feeds: opened " link))))))

(define (ef--yank id)
  (let ((link (ef--link id)))
    (if (equal? link "")
        (message "feeds: entry has no link")
        (begin (clipboard-set link) (message (string-append "feeds: copied " link))))))

(define (feeds-search-browse)
  (let ((id (ef--entry-at-point)))
    (if (not id)
        (message "feeds: no entry on this line")
        (begin
          (ef--retag id "unread" 'remove)
          (ef--search-render #f 'keep)
          (ef--browse id)))))

(define (feeds-search-yank)
  (let ((id (ef--entry-at-point)))
    (if id (ef--yank id) (message "feeds: no entry on this line"))))

(define (ef--search-retag tag op advance?)
  (let ((id (ef--entry-at-point)))
    (if (not id)
        (message "feeds: no entry on this line")
        (let ((line (buffer-line)))
          (ef--retag id tag op)
          (ef--search-render #f 'keep)
          (when advance? (goto-line (+ line 1)))))))

(define (feeds-search-untag-unread) (ef--search-retag "unread" 'remove #t))
(define (feeds-search-tag-unread)   (ef--search-retag "unread" 'add #t))

(define (feeds-search-tag-all)
  (if (ef--entry-at-point)
      (read-string "Add tag: "
                   (lambda (input)
                     (let ((tag (ef--trim input)))
                       (when (not (equal? tag "")) (ef--search-retag tag 'add #f)))))
      (message "feeds: no entry on this line")))

(define (feeds-search-untag-all)
  (if (ef--entry-at-point)
      (read-string "Remove tag: "
                   (lambda (input)
                     (let ((tag (ef--trim input)))
                       (when (not (equal? tag "")) (ef--search-retag tag 'remove #f)))))
      (message "feeds: no entry on this line")))

(define (feeds-search-set-filter)
  (read-string "Filter: "
                (lambda (input)
                  (ef--st! 'filter (ef--trim input))
                  (ef--search-render #t 'top))
                (ef--filter)))

(define (feeds-search-clear-filter)
  (ef--st! 'filter #f)
  (ef--search-render #t 'top)
  (message (string-append "feeds: filter reset to " (ef--filter))))

;; Mark every entry in the current view read — one db save, after a confirm.
(define (feeds-search-mark-all-read)
  (let ((ids (filter (lambda (id)
                       (let ((e (hash-try-get (ef--st 'db) id)))
                         (and e (member "unread" (hash-try-get e 'tags)))))
                     (ef--st 'view))))
    (if (null? ids)
        (message "feeds: nothing unread in this view")
        (begin
          (ef--st! 'confirm
                   (lambda ()
                     (for-each
                      (lambda (id)
                        (let ((e (hash-try-get (ef--st 'db) id)))
                          (ef--st! 'db (hash-insert (ef--st 'db) id
                                                    (hash-insert e 'tags
                                                                 (filter (lambda (t) (not (equal? t "unread")))
                                                                         (hash-try-get e 'tags)))))))
                      ids)
                     (ef--db-save)
                     (ef--search-render #f 'keep)
                     (message (string-append "feeds: marked " (number->string (length ids)) " read"))))
          (y-or-n-p (string-append "Mark " (number->string (length ids)) " entries read? ")
                    'feeds--confirm-yes)))))

(define (feeds--confirm-yes ans)
  (let ((t (ef--st 'confirm)))
    (ef--st! 'confirm #f)
    (when (and t (equal? ans "yes")) (t))))

(define (feeds-search-refresh) (ef--search-render #t 'keep))

;; Back to where `feeds` was opened from, if that buffer is still around.
(define (feeds-search-quit)
  (let ((o (ef--st 'origin)))
    (switch-to-buffer (if (and o (member o (buffer-names))) o "*scratch*"))))

(define (feeds-menu)
  (transient "Feeds"
             (list (list "Entry"
                         (list "o" "Show"            'feeds-search-show)
                         (list "b" "Open in browser" 'feeds-search-browse)
                         (list "y" "Copy link"       'feeds-search-yank))
                   (list "Mark"
                         (list "r" "Read"            'feeds-search-untag-unread)
                         (list "u" "Unread"          'feeds-search-tag-unread)
                         (list "A" "All in view read" 'feeds-search-mark-all-read)
                         (list "+" "Add tag…"        'feeds-search-tag-all)
                         (list "-" "Remove tag…"     'feeds-search-untag-all))
                   (list "View"
                         (list "s" "Edit filter…"    'feeds-search-set-filter)
                         (list "c" "Reset filter"    'feeds-search-clear-filter)
                         (list "g" "Refresh"         'feeds-search-refresh)
                         (list "G" "Fetch all feeds" 'feeds-update)
                         (list "q" "Quit"            'feeds-search-quit)))))

;; show-buffer commands
;; Back to the search buffer, cursor parked on the entry we were reading (the
;; view is NOT recomputed, so the just-read entry is still on its line even
;; under a +unread filter — press `g` to sweep it away).
(define (feeds-show-quit)
  (let* ((cur (ef--st 'current))
         (view (ef--st 'view))
         (line (let loop ((xs view) (i 0))
                 (cond ((null? xs) 'top)
                       ((equal? (car xs) cur) (+ i (ef--st 'view-offset)))
                       (else (loop (cdr xs) (+ i 1)))))))
    (ef--st! 'current #f)
    (ef--search-render #f line)))

(define (feeds-show-browse) (ef--browse (ef--st 'current)))
(define (feeds-show-yank)   (ef--yank (ef--st 'current)))

;; Retag the entry being read and redraw it in place (meta line shows tags).
(define (ef--show-retag tag op)
  (let ((id (ef--st 'current)))
    (when id
      (ef--retag id tag op)
      (ef--show-render id (buffer-line)))))

(define (feeds-show-tag-unread)
  (ef--show-retag "unread" 'add)
  (message "feeds: marked unread"))

(define (ef--show-read-tag prompt op)
  (read-string prompt
               (lambda (input)
                 (let ((tag (ef--trim input)))
                   (when (not (equal? tag "")) (ef--show-retag tag op))))))

(define (feeds-show-tag)   (ef--show-read-tag "Add tag: " 'add))
(define (feeds-show-untag) (ef--show-read-tag "Remove tag: " 'remove))

(define (feeds-show-menu)
  (transient "Feeds entry"
             (list (list "Entry"
                         (list "n" "Next"            'feeds-show-next)
                         (list "p" "Previous"        'feeds-show-prev)
                         (list "b" "Open in browser" 'feeds-show-browse)
                         (list "y" "Copy link"       'feeds-show-yank))
                   (list "Mark"
                         (list "u" "Unread"          'feeds-show-tag-unread)
                         (list "+" "Add tag…"        'feeds-show-tag)
                         (list "-" "Remove tag…"     'feeds-show-untag)
                         (list "q" "Back to list"    'feeds-show-quit)))))

(define (ef--show-step dir)
  (let* ((view (ef--st 'view))
         (cur (ef--st 'current)))
    (let loop ((xs view) (i 0))
      (cond
        ((null? xs) (message "feeds: entry not in view"))
        ((equal? (car xs) cur)
         (let ((j (+ i dir)))
           (if (and (>= j 0) (< j (length view)))
               (ef--show (nth view j))
               (message "feeds: no more entries"))))
        (else (loop (cdr xs) (+ i 1)))))))

(define (feeds-show-next) (ef--show-step 1))
(define (feeds-show-prev) (ef--show-step -1))

;; ── keymaps + registration ──────────────────────────────────────────────────
(define-key "feeds-search-mode" "enter"   'feeds-search-show)
(define-key "feeds-search-mode" "mouse-1" 'feeds-search-show)
(define-key "feeds-search-mode" "b"       'feeds-search-browse)
(define-key "feeds-search-mode" "r"       'feeds-search-untag-unread)
(define-key "feeds-search-mode" "u"       'feeds-search-tag-unread)
(define-key "feeds-search-mode" "+"       'feeds-search-tag-all)
(define-key "feeds-search-mode" "-"       'feeds-search-untag-all)
(define-key "feeds-search-mode" "shift-a" 'feeds-search-mark-all-read)
(define-key "feeds-search-mode" "y"       'feeds-search-yank)
(define-key "feeds-search-mode" "s"       'feeds-search-set-filter)
(define-key "feeds-search-mode" "c"       'feeds-search-clear-filter)
(define-key "feeds-search-mode" "g"       'feeds-search-refresh)
(define-key "feeds-search-mode" "shift-g" 'feeds-update)
(define-key "feeds-search-mode" "n"       'next-line)
(define-key "feeds-search-mode" "p"       'previous-line)
(define-key "feeds-search-mode" "?"       'feeds-menu)
(define-key "feeds-search-mode" "q"       'feeds-search-quit)

(define-key "feeds-show-mode" "q"       'feeds-show-quit)
(define-key "feeds-show-mode" "b"       'feeds-show-browse)
(define-key "feeds-show-mode" "y"       'feeds-show-yank)
(define-key "feeds-show-mode" "u"       'feeds-show-tag-unread)
(define-key "feeds-show-mode" "+"       'feeds-show-tag)
(define-key "feeds-show-mode" "-"       'feeds-show-untag)
(define-key "feeds-show-mode" "n"       'feeds-show-next)
(define-key "feeds-show-mode" "p"       'feeds-show-prev)
(define-key "feeds-show-mode" "?"       'feeds-show-menu)

;; Motion + scrolling: a "special" read-only buffer bypasses the global evil
;; keymaps, so movement must be bound per-mode (Emacs defaults here, modal
;; overlays below — the exact web-reader arrangement).
(for-each
 (lambda (mode)
   (define-key mode "down"   'next-line)
   (define-key mode "up"     'previous-line)
   (define-key mode "left"   'backward-char)
   (define-key mode "right"  'forward-char)
   (define-key mode "ctrl-n" 'next-line)
   (define-key mode "ctrl-p" 'previous-line)
   (define-key mode "ctrl-v" 'evil-scroll-down)
   ;; The editor spells Meta "alt-" — "meta-v" never matched a keystroke.
   (define-key mode "alt-v"  'evil-scroll-up)
   (define-key mode "ctrl-d" 'evil-scroll-down)
   (define-key mode "ctrl-u" 'evil-scroll-up)
   (define-key mode "space"  'evil-scroll-down)
   (define-key mode "home"   'beginning-of-buffer)
   (define-key mode "end"    'end-of-buffer)
   (define-key mode "alt-<"  'beginning-of-buffer)
   (define-key mode "alt->"  'end-of-buffer))
 (list "feeds-search-mode" "feeds-show-mode"))

;; Modal (evil + helix) overlays: vim motion plus the mode's own keys. In the
;; SEARCH buffer `G` fetches (matching the help line and elfeed muscle memory)
;; rather than jumping to the bottom — `end`/`ctrl-d` still get you there —
;; with magit-style `g r` refresh and `R` as a fetch alias.
(for-each
 (lambda (prefix)
   (let ((km (string-append prefix "feeds-search-mode")))
     (define-key km "j"       'next-line)
     (define-key km "k"       'previous-line)
     (define-key km "ctrl-d"  'evil-scroll-down)
     (define-key km "ctrl-u"  'evil-scroll-up)
     (define-key km "g g"     'evil-goto-first-line)
     (define-key km "shift-g" 'feeds-update)
     (define-key km "g r"     'feeds-search-refresh)
     (define-key km "shift-r" 'feeds-update))
   (let ((km (string-append prefix "feeds-show-mode")))
     (define-key km "j"       'next-line)
     (define-key km "k"       'previous-line)
     (define-key km "ctrl-d"  'evil-scroll-down)
     (define-key km "ctrl-u"  'evil-scroll-up)
     (define-key km "g g"     'evil-goto-first-line)
     (define-key km "shift-g" 'evil-goto-last-line)))
 (list "evil-normal:" "helix-normal:"))

;; No line-number gutter: these are list/reading views, not code (the same
;; per-mode option core's `define-list-mode-keys` sets).
(set-option "line-numbers:feeds-search-mode" "false")
(set-option "line-numbers:feeds-show-mode" "false")

;; No global key: the package bound `C-c f`, which the editor already uses for
;; `fold-toggle-at-point` (folding.scm). Bind `feeds` in your init.scm.

(register-command "feeds")
(register-command "feeds-update")
(register-command "feeds-search-show")
(register-command "feeds-search-browse")
(register-command "feeds-search-untag-unread")
(register-command "feeds-search-tag-unread")
(register-command "feeds-search-tag-all")
(register-command "feeds-search-untag-all")
(register-command "feeds-search-set-filter")
(register-command "feeds-search-refresh")
(register-command "feeds-search-quit")
(register-command "feeds-search-yank")
(register-command "feeds-search-clear-filter")
(register-command "feeds-search-mark-all-read")
(register-command "feeds-menu")
(register-command "feeds-show-quit")
(register-command "feeds-show-browse")
(register-command "feeds-show-yank")
(register-command "feeds-show-tag-unread")
(register-command "feeds-show-tag")
(register-command "feeds-show-untag")
(register-command "feeds-show-menu")
(register-command "feeds-show-next")
(register-command "feeds-show-prev")
