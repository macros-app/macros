;; requires: core

;; feeds — an elfeed-style RSS/Atom feed reader for the macros editor, in
;; Steel.
;;
;; A clone of Emacs `elfeed`: a search buffer listing entries from all your
;; feeds (newest first, filterable with elfeed's little query language), and a
;; show buffer that renders one entry. The database persists across restarts.
;;
;;   * fetch   — one-shot async `http-request` per feed (the editor's Rust core
;;               does the networking on a worker thread; the UI never blocks).
;;               Feeds are fetched one at a time off a queue, so the single
;;               named response callback is never ambiguous.
;;   * parse   — RSS 2.0 and Atom, via the same regex+char-walk approach as
;;               macros-web-reader: capture groups return STRINGS (safe), and
;;               anything positional walks chars, never mixing the engine's
;;               byte-offset matches with char-indexed substring.
;;   * store   — a flat file (~/.macros-feeds-db by default), one entry per
;;               line, fields separated by US (0x1f), newlines in content
;;               escaped as RS (0x1e). Loaded on first use, written after every
;;               fetch and read/unread/tag change.
;;   * search  — elfeed's filter language (subset): `+tag -tag @2-weeks-ago
;;               #100 regex !notregex`, entries sorted newest-first.
;;
;;   M-x feeds                open the search buffer
;;
;;   in *feeds-search*:
;;     enter / click    show the entry on this line (marks it read)
;;     b                open the entry's link in the system browser (marks read)
;;     y                copy the entry's link
;;     r / u            mark read / unread (and move down)
;;     A                mark every entry in the view read (asks first)
;;     + / -            add / remove a tag on the entry at point
;;     s / c            edit the filter / reset it to the default
;;     g                refresh the view from the database
;;     G                fetch all feeds
;;     n / p            next / previous line
;;     ?                menu of every command
;;     q                back to the buffer `feeds` was opened from
;;
;;   in *feeds-entry*:
;;     n / p            next / previous entry in the current view
;;     b / y            open / copy this entry's link
;;     u                mark this entry unread again
;;     + / -            add / remove a tag
;;     ?                menu of every command
;;     q                back to the search buffer
;;
;; Everything here is self-contained — it only calls editor primitives, Steel
;; builtins, and core.scm (`ymd->days`, `days->ymd`, `sort-by`, `pad2`,
;; `read-string`), so core is its only `requires:`.

;; ── configuration ───────────────────────────────────────────────────────────
;; The feed list. In init.scm, set the "feeds" OPTION — a whitespace-
;; separated string of `url` or `url|tag,tag` entries:
;;
;;   (set-option "feeds"
;;               "https://lobste.rs/rss|dev https://xkcd.com/atom.xml")
;;
;; `*feeds-list*` below is the fallback when the option is unset: each element
;; is a URL string or a list of URL + tags (symbols or strings) auto-applied
;; to NEW entries.
(define *feeds-list* '())

;; Where the database file lives, and the filter the search buffer starts
;; with (elfeed's default). Both are ALSO settable from init.scm as the
;; "feeds-db-file" / "feeds-filter" options — the option, when set, wins over
;; the global. Options are read lazily at use time because `set-option` is
;; queued, and your init.scm runs after this file has loaded.
(define *feeds-db-file* (string-append (getenv "HOME") "/.macros-feeds-db"))
(define *feeds-search-filter* "@6-months-ago +unread")

;; Search-buffer column widths (chars) and show-buffer wrap width.
(define *feeds-feed-width* 18)
(define *feeds-title-width* 90)
(define *feeds-show-width* 80)

;; Extra request headers. Some hosts refuse bare HTTP client user agents.
(define *feeds-user-agent*
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) macros-feeds")

;; ── state ───────────────────────────────────────────────────────────────────
;; ALL mutable runtime state lives in ONE global hash (the web-reader pattern),
;; so the package exposes a single collidable name. Slots are read with
;; `(ef--st 'key)`, written with `(ef--st! 'key v)`; every key is seeded so a
;; #f always means "the value is #f", never "missing".
;;
;; The database itself is two slots: 'db (hash id → entry-hash) plus 'ids (the
;; insertion-ordered id list) — Steel hash iteration is avoided entirely by
;; carrying the key list alongside.
(define *feeds-state*
  (hash
   'db          (hash)  ; id → entry hash
   'ids         '()     ; every id, insertion order (drives persistence)
   'loaded      #f      ; db file has been read this session
   'filter      #f      ; the ACTIVE filter; #f = not set yet → (ef--filter) default
   'view        '()     ; ids currently rendered, display order
   'view-offset 3       ; buffer line of the first entry row
   'current     #f      ; id shown in *feeds-entry*
   'queue       '()     ; (url . tags) still to fetch this update
   'fetching    #f      ; (url . tags) in flight, or #f
   'fetch-total 0       ; feeds queued by the running update (progress header)
   'origin      #f      ; buffer `feeds` was opened from (`q` returns there)
   'confirm     #f      ; pending y-or-n-p action (thunk), or #f
   'new-count   0       ; entries added by the running update
   'err-count   0))     ; feeds that failed in the running update

(define (ef--st key)    (hash-try-get *feeds-state* key))
(define (ef--st! key v) (set! *feeds-state* (hash-insert *feeds-state* key v)))

;; A config knob: the named option when it's set to a string, else the
;; global's value (the k8s pattern — options are init.scm's only channel).
(define (ef--knob opt fallback)
  (let ((v (get-option opt)))
    (if (string? v) v fallback)))

;; Expand a leading ~/ (an option value may use it; the Rust file primitives
;; want an absolute path).
(define (ef--expand-home p) (expand-file-name p))

(define (ef--db-file) (ef--expand-home (ef--knob "feeds-db-file" *feeds-db-file*)))

;; The active search filter: the runtime value once the user has set one
;; (`s`), else the configured default.
(define (ef--filter) (or (ef--st 'filter) (ef--knob "feeds-filter" *feeds-search-filter*)))

;; ── tiny helpers (self-contained, byte/char-safe) ───────────────────────────
(define (ef--trim s) (replace-regexp-in-string "^\\s+|\\s+$" "" s))

;; Split `s` on every occurrence of the single character `ch` — one char-list
;; pass, so no byte/char index mixing (see macros-web-reader for the war story).
(define (ef--split-char s ch)
  (let loop ((cs (string->list s)) (cur '()) (acc '()))
    (cond ((null? cs) (reverse (cons (list->string (reverse cur)) acc)))
          ((char=? (car cs) ch)
           (loop (cdr cs) '() (cons (list->string (reverse cur)) acc)))
          (else (loop (cdr cs) (cons (car cs) cur) acc)))))

;; UTF-8 byte length of `s` — overlay spans and click columns are byte-based.
(define (ef--bytelen s) (utf8-length s))

;; First capture group of `pat` in `s`, or #f. Captures return STRINGS — the
;; only regex result that is safe to combine with char-indexed operations.
(define (ef--cap pat s)
  (let ((c (regexp-captures pat s)))
    (if (null? c) #f (nth c 1))))

(define (ef--matches? pat s) (not (null? (regexp-captures pat s))))

;; alist get with equal? keys, or #f.
(define (ef--aget amap key) (alist-ref amap key))

;; Pad/truncate `s` to exactly `w` display chars (char-indexed on purpose).
(define (ef--fit s w)
  (let ((n (string-length s)))
    (if (> n w) (substring s 0 w) (pad-right s w))))

(define (ef--truncate s w)
  (if (> (string-length s) w) (string-append (substring s 0 (- w 1)) "…") s))

;; Greedy word wrap at `width` chars; never breaks inside a word.
(define (ef--wrap s width)
  (let loop ((ws (filter (lambda (w) (not (equal? w ""))) (ef--split-char s #\space)))
             (cur "") (acc '()))
    (cond
      ((null? ws) (reverse (if (equal? cur "") acc (cons cur acc))))
      ((equal? cur "") (loop (cdr ws) (car ws) acc))
      ((<= (+ (string-length cur) 1 (string-length (car ws))) width)
       (loop (cdr ws) (string-append cur " " (car ws)) acc))
      (else (loop (cdr ws) (car ws) (cons cur acc))))))

;; Field/record separators for the db file, and the id joiner.
(define ef--us (list->string (list (integer->char 31))))   ; field sep
(define ef--rs (list->string (list (integer->char 30))))   ; escaped newline
(define ef--soh (integer->char 1))                          ; regex sentinel
(define ef--soh-str (list->string (list ef--soh)))
(define ef--stx (integer->char 2))                          ; CDATA sentinel
(define ef--stx-str (list->string (list ef--stx)))

;; Strip control chars that would corrupt the db line format or the rendered
;; buffer; newlines become spaces (single-line fields only).
(define (ef--sanitize s)
  (list->string
   (map (lambda (c) (if (< (char->integer c) 32) #\space c))
        (string->list s))))

;; ── entities ────────────────────────────────────────────────────────────────
(define (ef--concat xs) (string-concat xs))
(define (ef--join xs sep) (string-join xs sep))
(define (ef--entities s) (html-decode-entities s))

;; ── dates ───────────────────────────────────────────────────────────────────
;; Parse feed timestamps to unix epoch seconds via core.scm's `ymd->days`.
;; Timezone offsets are ignored (a feed reader sorts by day, not by minute).
(define ef--months
  '(("Jan" . 1) ("Feb" . 2) ("Mar" . 3) ("Apr" . 4) ("May" . 5) ("Jun" . 6)
    ("Jul" . 7) ("Aug" . 8) ("Sep" . 9) ("Oct" . 10) ("Nov" . 11) ("Dec" . 12)))

(define (ef--now) (or (string->number (current-time "%s")) 0))

(define (ef--epoch y mo d h mi)
  (+ (* 86400 (ymd->days y mo d)) (* 3600 h) (* 60 mi)))

;; RFC 822 ("Tue, 08 Jul 2025 07:33:00 +0000") or ISO 8601
;; ("2025-07-08T07:33:00Z" / "2025-07-08"); anything else → now.
(define (ef--parse-date s)
  (let ((s (if s (ef--trim s) "")))
    (cond
      ((equal? s "") (ef--now))
      ((ef--matches? "^[0-9]{4}-[0-9]{2}-[0-9]{2}" s)
       (let* ((c (regexp-captures
                  "^([0-9]{4})-([0-9]{2})-([0-9]{2})([T ]([0-9]{2}):([0-9]{2}))?" s))
              (y (string->number (nth c 1)))
              (mo (string->number (nth c 2)))
              (d (string->number (nth c 3)))
              (h (if (and (> (length c) 5) (nth c 5) (not (equal? (nth c 5) "")))
                     (string->number (nth c 5)) 0))
              (mi (if (and (> (length c) 6) (nth c 6) (not (equal? (nth c 6) "")))
                      (string->number (nth c 6)) 0)))
         (ef--epoch y mo d h mi)))
      ((ef--matches? "[0-9]{1,2}\\s+[A-Za-z]{3}[a-z]*\\s+[0-9]{2,4}" s)
       (let* ((c (regexp-captures
                  "([0-9]{1,2})\\s+([A-Za-z]{3})[a-z]*\\s+([0-9]{2,4})(\\s+([0-9]{2}):([0-9]{2}))?" s))
              (d (string->number (nth c 1)))
              (mo (or (ef--aget ef--months (nth c 2)) 1))
              (y0 (string->number (nth c 3)))
              (y (if (< y0 100) (+ y0 2000) y0))
              (h (if (and (> (length c) 5) (nth c 5) (not (equal? (nth c 5) "")))
                     (string->number (nth c 5)) 0))
              (mi (if (and (> (length c) 6) (nth c 6) (not (equal? (nth c 6) "")))
                      (string->number (nth c 6)) 0)))
         (ef--epoch y mo d h mi)))
      (else (ef--now)))))

(define (ef--date-string epoch)
  (days->iso-date (quotient epoch 86400)))

;; ── feed parsing (RSS 2.0 + Atom) ───────────────────────────────────────────
(define (ef--strip-cdata s)
  (replace-regexp-in-string "(?is)<!\\[CDATA\\[(.*?)\\]\\]>" "$1" s))

;; Split `s` into alternating outside-CDATA / inside-CDATA segments using
;; `ef--stx` (stripping any raw STX control bytes first).
(define (ef--split-cdata s)
  (let* ((clean (replace-regexp-in-string ef--stx-str "" s))
         (fenced (replace-regexp-in-string "(?is)<!\\[CDATA\\[(.*?)\\]\\]>"
                                           (string-append ef--stx-str "$1" ef--stx-str)
                                           clean)))
    (ef--split-char fenced ef--stx)))

;; Clean a single-line text field: drop XML tags and decode entities outside
;; CDATA, preserve literal text inside CDATA, then squeeze whitespace and strip
;; control chars.
(define (ef--clean-text s)
  (if (not s)
      ""
      (let* ((parts (ef--split-cdata s))
             (joined
              (let loop ((ps parts) (cdata? #f) (acc '()))
                (if (null? ps)
                    (ef--concat (reverse acc))
                    (let ((seg (if cdata?
                                   (car ps)
                                   (ef--entities
                                    (replace-regexp-in-string "(?s)<[^>]*>" " " (car ps))))))
                      (loop (cdr ps) (not cdata?) (cons seg acc)))))))
        (ef--sanitize
         (ef--trim
          (replace-regexp-in-string "\\s+" " " joined))))))

;; Split a feed document into (header . entry-blocks) by fencing each
;; <item>/<entry> open tag OUTSIDE CDATA with the sentinel and splitting on it —
;; byte-safe, and immune to `<item>`/`<entry>` appearing inside CDATA sections.
(define (ef--blocks xml)
  (let* ((clean (replace-regexp-in-string ef--soh-str "" xml))
         (parts (ef--split-cdata clean))
         (marked
          (let loop ((ps parts) (cdata? #f) (acc '()))
            (if (null? ps)
                (ef--concat (reverse acc))
                (let ((seg (if cdata?
                               (string-append "<![CDATA[" (car ps) "]]>")
                               (replace-regexp-in-string "(?i)<(item|entry)([\\s>])"
                                                         (string-append ef--soh-str "<$1$2")
                                                         (car ps)))))
                  (loop (cdr ps) (not cdata?) (cons seg acc))))))
         (pieces (ef--split-char marked ef--soh)))
    (cons (car pieces) (cdr pieces))))

;; The entry's link. Atom: prefer rel="alternate" href (in either attribute
;; order), then RSS <link>…</link> (plain or CDATA), then any <link href="…">.
(define (ef--block-link block)
  (or (ef--cap "(?is)<link[^>]*rel=[\"']alternate[\"'][^>]*href=[\"']([^\"']+)" block)
      (ef--cap "(?is)<link[^>]*href=[\"']([^\"']+)[\"'][^>]*rel=[\"']alternate[\"']" block)
      (ef--cap "(?is)<link[^>]*>\\s*<!\\[CDATA\\[\\s*(https?://[^\\s\\]]+)\\s*\\]\\]>\\s*</link>" block)
      (ef--cap "(?is)<link[^>]*>\\s*(https?://[^<\\s]+)\\s*</link>" block)
      (ef--cap "(?is)<link[^>]+href=[\"']([^\"']+)" block)
      ""))

(define (ef--block-content block)
  (ef--strip-cdata
   (or (ef--cap "(?is)<content:encoded[^>]*>(.*?)</content:encoded>" block)
       (ef--cap "(?is)<content[\\s>][^>]*>(.*?)</content>" block)
       (ef--cap "(?is)<description[^>]*>(.*?)</description>" block)
       (ef--cap "(?is)<summary[^>]*>(.*?)</summary>" block)
       "")))

(define (ef--block-date block)
  (ef--strip-cdata
   (or (ef--cap "(?is)<pubDate[^>]*>(.*?)</pubDate>" block)
       (ef--cap "(?is)<dc:date[^>]*>(.*?)</dc:date>" block)
       (ef--cap "(?is)<published[^>]*>(.*?)</published>" block)
       (ef--cap "(?is)<updated[^>]*>(.*?)</updated>" block)
       "")))

;; Parse one feed body → (feed-title . entries), each entry a hash WITHOUT id /
;; feed-url / tags (the merge step adds those). Malformed blocks are skipped.
(define (ef--parse-feed body)
  (let* ((hb (ef--blocks body))
         (feed-title (ef--clean-text (or (ef--cap "(?is)<title[^>]*>(.*?)</title>" (car hb)) "")))
         (entries
          (filter
           (lambda (e) (not (equal? (hash-try-get e 'title) "")))
           (map
            (lambda (block)
              (let* ((title (ef--clean-text (ef--cap "(?is)<title[^>]*>(.*?)</title>" block)))
                     (link (ef--sanitize (ef--trim (ef--entities (ef--block-link block)))))
                     (guid (ef--clean-text
                            (or (ef--cap "(?is)<guid[^>]*>(.*?)</guid>" block)
                                (ef--cap "(?is)<id[^>]*>(.*?)</id>" block)
                                "")))
                     (date (ef--parse-date (ef--block-date block)))
                     (content (replace-regexp-in-string ef--us " " (ef--block-content block))))
                (hash 'title title
                      'link link
                      'guid (if (equal? guid "") (if (equal? link "") title link) guid)
                      'date date
                      'content content)))
            (cdr hb)))))
    (cons feed-title entries)))

;; ── database ────────────────────────────────────────────────────────────────
;; One line per entry: id␟feed-url␟feed-title␟title␟link␟epoch␟tags␟content
;; (␟ = 0x1f; newlines inside content stored as 0x1e). Line 1 is a version tag.
(define (ef--entry-line e)
  (string-append
   (hash-try-get e 'id) ef--us
   (hash-try-get e 'feed-url) ef--us
   (hash-try-get e 'feed-title) ef--us
   (hash-try-get e 'title) ef--us
   (hash-try-get e 'link) ef--us
   (number->string (hash-try-get e 'date)) ef--us
   (ef--join (hash-try-get e 'tags) ",") ef--us
   (replace-regexp-in-string "\r" ""
    (replace-regexp-in-string "\n" ef--rs (hash-try-get e 'content)))))

(define (ef--db-save)
  (let loop ((ids (reverse (ef--st 'ids))) (lines '("macros-feeds-db 1")))
    (if (null? ids)
        (write-file (ef--db-file)
                    (string-append (ef--join (reverse lines) "\n") "\n"))
        (let ((e (hash-try-get (ef--st 'db) (car ids))))
          (loop (cdr ids) (if e (cons (ef--entry-line e) lines) lines))))))

(define (ef--db-load)
  (when (not (ef--st 'loaded))
    (ef--st! 'loaded #t)
    ;; Migration: this package used to be macros-elfeed; if the new db file
    ;; doesn't exist yet, read the old one (the next save writes the new path).
    (let ((path (if (file-exists? (ef--db-file))
                    (ef--db-file)
                    (string-append (getenv "HOME") "/.macros-elfeed-db"))))
     (when (file-exists? path)
      (let loop ((lines (ef--split-char (read-file path) #\newline)))
        (when (pair? lines)
          (let ((f (ef--split-char (car lines) (integer->char 31))))
            (when (= (length f) 8)
              (let* ((id (nth f 0))
                     (tags (filter (lambda (t) (not (equal? t "")))
                                   (ef--split-char (nth f 6) #\,)))
                     (e (hash 'id id
                              'feed-url (nth f 1)
                              'feed-title (nth f 2)
                              'title (nth f 3)
                              'link (nth f 4)
                              'date (or (string->number (nth f 5)) 0)
                              'tags tags
                              'content (replace-regexp-in-string ef--rs "\n" (nth f 7)))))
                (when (not (hash-try-get (ef--st 'db) id))
                  (ef--st! 'ids (cons id (ef--st 'ids))))
                (ef--st! 'db (hash-insert (ef--st 'db) id e)))))
          (loop (cdr lines))))))))

;; Merge freshly parsed entries into the db. Existing ids are left untouched
;; (their read/unread state and tags are the user's); new ids arrive tagged
;; `unread` plus the feed's configured auto-tags. Returns how many were new.
(define (ef--db-merge url feed-title auto-tags entries)
  (let loop ((es entries) (added 0))
    (if (null? es)
        added
        (let* ((e (car es))
               (id (string-append url (list->string (list (integer->char 2)))
                                  (hash-try-get e 'guid))))
          (if (hash-try-get (ef--st 'db) id)
              (loop (cdr es) added)
              (let ((full (hash 'id id
                                'feed-url url
                                'feed-title (if (equal? feed-title "") url feed-title)
                                'title (hash-try-get e 'title)
                                'link (hash-try-get e 'link)
                                'date (hash-try-get e 'date)
                                'tags (cons "unread" auto-tags)
                                'content (hash-try-get e 'content))))
                (ef--st! 'db (hash-insert (ef--st 'db) id full))
                (ef--st! 'ids (cons id (ef--st 'ids)))
                (loop (cdr es) (+ added 1))))))))

;; Mutate one entry's tags: `op` is 'add or 'remove. Saves the db.
(define (ef--retag id tag op)
  (let ((e (hash-try-get (ef--st 'db) id)))
    (when e
      (let* ((tags (hash-try-get e 'tags))
             (tags (cond ((equal? op 'add) (if (member tag tags) tags (cons tag tags)))
                         (else (filter (lambda (t) (not (equal? t tag))) tags)))))
        (ef--st! 'db (hash-insert (ef--st 'db) id (hash-insert e 'tags tags)))
        (ef--db-save)))))

;; ── filter language ─────────────────────────────────────────────────────────
;; "+tag -tag @2-weeks-ago #50 regex !regex" → hash of compiled predicates.
(define (ef--age->seconds spec)                     ; "6-months-ago" → seconds
  (let* ((c (regexp-captures "^([0-9]+)-?([a-z]+)" spec)))
    (if (null? c)
        #f
        (let* ((n (string->number (nth c 1)))
               (u (substring (nth c 2) 0 1))
               (secs (cond ((equal? u "d") 86400)
                           ((equal? u "w") 604800)
                           ((equal? u "m") 2626560)      ; 30.4 days
                           ((equal? u "y") 31557600)
                           (else 86400))))
          (if n (* n secs) #f)))))

(define (ef--parse-filter str)
  (let loop ((toks (filter (lambda (t) (not (equal? t "")))
                           (ef--split-char (ef--trim str) #\space)))
             (must '()) (mustnot '()) (since #f) (limit #f) (yes '()) (no '()))
    (if (null? toks)
        (hash 'must must 'mustnot mustnot 'since since 'limit limit
              'matches yes 'notmatches no)
        (let* ((tok (car toks))
               (head (substring tok 0 1))
               (rest (substring tok 1 (string-length tok))))
          (cond
            ((equal? head "+") (loop (cdr toks) (cons rest must) mustnot since limit yes no))
            ((equal? head "-") (loop (cdr toks) must (cons rest mustnot) since limit yes no))
            ((equal? head "#") (loop (cdr toks) must mustnot since (string->number rest) yes no))
            ((equal? head "@")
             (let ((secs (ef--age->seconds rest)))
               (loop (cdr toks) must mustnot
                     (if secs (- (ef--now) secs) since) limit yes no)))
            ((equal? head "!") (loop (cdr toks) must mustnot since limit yes (cons rest no)))
            (else (loop (cdr toks) must mustnot since limit (cons tok yes) no)))))))

(define (ef--entry-visible? e flt)
  (let ((tags (hash-try-get e 'tags))
        (text (string-append (hash-try-get e 'title) " " (hash-try-get e 'feed-title)))
        (since (hash-try-get flt 'since)))
    (and
     (let all ((ts (hash-try-get flt 'must)))
       (or (null? ts) (and (member (car ts) tags) (all (cdr ts)))))
     (let none ((ts (hash-try-get flt 'mustnot)))
       (or (null? ts) (and (not (member (car ts) tags)) (none (cdr ts)))))
     (or (not since) (>= (hash-try-get e 'date) since))
     (let all ((ps (hash-try-get flt 'matches)))
       (or (null? ps)
           (and (ef--matches? (string-append "(?i)" (car ps)) text) (all (cdr ps)))))
     (let none ((ps (hash-try-get flt 'notmatches)))
       (or (null? ps)
           (and (not (ef--matches? (string-append "(?i)" (car ps)) text)) (none (cdr ps))))))))

;; The filtered view: newest first, capped by #limit.
(define (ef--visible-ids)
  (let* ((flt (ef--parse-filter (ef--filter)))
         (db (ef--st 'db))
         (vis (filter (lambda (id)
                        (let ((e (hash-try-get db id)))
                          (and e (ef--entry-visible? e flt))))
                      (ef--st 'ids)))
         (sorted (sort-by (lambda (id) (hash-try-get (hash-try-get db id) 'date))
                          > vis))
         (limit (hash-try-get flt 'limit)))
    (if (and limit (> (length sorted) limit))
        (let take ((xs sorted) (n limit) (acc '()))
          (if (or (= n 0) (null? xs)) (reverse acc) (take (cdr xs) (- n 1) (cons (car xs) acc))))
        sorted)))
