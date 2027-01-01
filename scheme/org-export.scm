;; requires: core folding bookmarks narrow org-core org-babel
;; Org-mode AST parser and HTML, Markdown, LaTeX, and ASCII export backends.

;; ===========================================================================
;; Layer 3 — the Org AST parser
;; ===========================================================================
;; `(org-parse TEXT)` → a flat list of block elements, each a list whose head is
;; a type string:
;;   ("heading" level todo priority title tags)
;;   ("para" text) ("src" lang code) ("example" text) ("quote" text)
;;   ("ulist" items) ("olist" items)   items = list of (checkbox . text)
;;   ("table" rows)  rows = ("sep") | ("row" cell …)
;;   ("keyword" key value) ("hr")
;; Both the HTML exporter and the agenda scanner consume this.
(define (org--parse-heading line)
  (let ((h (org--parse-headline line)))
    (list "heading" (string-length (nth h 0)) (or (nth h 1) "")
          (nth h 2) (nth h 3) (nth h 4))))

(define (org--parse-keyword line)
  (let ((c (regexp-captures "^[ \t]*#\\+([A-Za-z_]+):[ \t]*(.*)$" line)))
    (list "keyword" (if (null? c) "" (nth c 1)) (if (null? c) "" (nth c 2)))))

;; Gather lines up to the matching `#+end_…`; → (body-lines . rest-after-end).
(define (org--collect-block ls)
  (let loop ((ls ls) (acc '()))
    (cond ((null? ls) (cons (reverse acc) '()))
          ((org--block-end? (car ls)) (cons (reverse acc) (cdr ls)))
          (else (loop (cdr ls) (cons (car ls) acc))))))

(define (org--parse-item line kind)
  (let* ((stripped (if (equal? kind "u")
                       (replace-regexp-in-string "^[ \t]*[-+][ \t]+" "" line)
                       (replace-regexp-in-string "^[ \t]*[0-9]+[.)][ \t]+" "" line)))
         (cb (regexp-captures "^\\[([ xX-])\\][ \t]*(.*)$" stripped)))
    (if (null? cb)
        (cons "" stripped)
        (cons (if (equal? (string-upcase (nth cb 1)) "X") "X" (nth cb 1)) (nth cb 2)))))

(define (org--collect-list ls kind)
  (let loop ((ls ls) (acc '()))
    (cond ((null? ls) (cons (reverse acc) '()))
          ((and (equal? kind "u") (org--ulist-line? (car ls)))
           (loop (cdr ls) (cons (org--parse-item (car ls) "u") acc)))
          ((and (equal? kind "o") (org--olist-line? (car ls)))
           (loop (cdr ls) (cons (org--parse-item (car ls) "o") acc)))
          (else (cons (reverse acc) ls)))))

(define (org--collect-table ls)
  (let loop ((ls ls) (acc '()))
    (cond ((or (null? ls) (not (org--table-line? (car ls)))) (cons (reverse acc) ls))
          ((org--table-sep? (car ls)) (loop (cdr ls) (cons (list "sep") acc)))
          (else (loop (cdr ls) (cons (cons "row" (org--table-cells (car ls))) acc))))))

(define (org--collect-para ls)
  (let loop ((ls ls) (acc '()))
    (cond ((null? ls) (cons (reverse acc) '()))
          ((let ((l (car ls)))
             (or (equal? (string-trim l) "")
                 (org--heading-level l) (org--keyword-line? l) (org--block-begin? l)
                 (org--table-line? l) (org--ulist-line? l) (org--olist-line? l) (org--hr-line? l)
                 (org--planning-line? l) (org--drawer-opener? l) (org--fixed-width-line? l)))
           (cons (reverse acc) ls))
          (else (loop (cdr ls) (cons (car ls) acc))))))

;; A fixed-width line (`: text`, or a bare `:`) — how babel writes #+RESULTS.
(define (org--fixed-width-line? line) (>= (string-match "^[ \t]*:( |$)" line) 0))
(define (org--collect-fixed ls)
  (let loop ((ls ls) (acc '()))
    (if (and (pair? ls) (org--fixed-width-line? (car ls)))
        (loop (cdr ls) (cons (replace-regexp-in-string "^[ \t]*:( |$)" "" (car ls)) acc))
        (cons (reverse acc) ls))))

;; The lines after the drawer opened at the head of `ls` (past its `:END:`), or
;; #f when it is never closed (then it is just text).
(define (org--skip-drawer ls)
  (let loop ((rest (cdr ls)))
    (cond ((null? rest) #f)
          ((org--drawer-end-line? (car rest)) (cdr rest))
          (else (loop (cdr rest))))))

(define (org-parse text)
  (let loop ((ls (split-many text "\n")) (acc '()))
    (if (null? ls)
        (reverse acc)
        (let ((line (car ls)))
          (cond
            ((equal? (string-trim line) "") (loop (cdr ls) acc))
            ((org--heading-level line) (loop (cdr ls) (cons (org--parse-heading line) acc)))
            ;; Planning lines and drawers (PROPERTIES, LOGBOOK, …) are metadata,
            ;; not content: Emacs's exporters leave them out by default.
            ((org--planning-line? line) (loop (cdr ls) acc))
            ((and (org--drawer-opener? line) (org--skip-drawer ls)) (loop (org--skip-drawer ls) acc))
            ((org--fixed-width-line? line)
             (let ((cd (org--collect-fixed ls)))
               (loop (cdr cd) (cons (list "example" (join-lines (car cd))) acc))))
            ((org--keyword-line? line) (loop (cdr ls) (cons (org--parse-keyword line) acc)))
            ((and (org--block-begin? line) (>= (string-match "[bB][eE][gG][iI][nN]_[sS][rR][cC]" line) 0))
             (let ((cd (org--collect-block (cdr ls))))
               (loop (cdr cd) (cons (list "src" (org--block-lang line) (join-lines (car cd))) acc))))
            ((and (org--block-begin? line) (>= (string-match "[bB][eE][gG][iI][nN]_[eE][xX]" line) 0))
             (let ((cd (org--collect-block (cdr ls))))
               (loop (cdr cd) (cons (list "example" (join-lines (car cd))) acc))))
            ((org--block-begin? line)   ; quote / other block
             (let ((cd (org--collect-block (cdr ls))))
               (loop (cdr cd) (cons (list "quote" (join-lines (car cd))) acc))))
            ((org--hr-line? line) (loop (cdr ls) (cons (list "hr") acc)))
            ((org--ulist-line? line)
             (let ((cd (org--collect-list ls "u")))
               (loop (cdr cd) (cons (list "ulist" (car cd)) acc))))
            ((org--olist-line? line)
             (let ((cd (org--collect-list ls "o")))
               (loop (cdr cd) (cons (list "olist" (car cd)) acc))))
            ((org--table-line? line)
             (let ((cd (org--collect-table ls)))
               (loop (cdr cd) (cons (list "table" (car cd)) acc))))
            (else
             (let ((cd (org--collect-para ls)))
               (loop (cdr cd) (cons (list "para" (join-lines (car cd))) acc)))))))))


;; ===========================================================================
;; Layer 3b — inline splitter & emphasis helpers (shared across all backends)
;; ===========================================================================
(define (org--escape-html s) (html-escape s))

;; Boundary-checked Org emphasis replacement: `marker` (`*`, `/`, `+`, `_`)
;; must be preceded by start-of-string or a valid Org pre-char and followed by
;; end-of-string or a valid Org post-char, with non-whitespace at both ends of
;; the body. Single-pass linear walk so `$` in `body` is never expanded, `open`/
;; `close` never re-trigger the marker, and adjacent spans (`*a* *b*`) share
;; the separating space.
(define (org--replace-emph s marker open close)
  (let* ((m (regexp-quote marker))
         (pat (string-append "(^|[ \t\n({'\";-])" m
                             "([^ \t\n" m "](?:[^" m "\n]*[^ \t\n" m "])?)"
                             m "($|[ \t\n.,;:!?'\"()&}\\-])")))
    (let loop ((rest s) (acc '()))
      (let ((idx (string-match pat rest)))
        (if (< idx 0)
            (string-concat (reverse (cons rest acc)))
            (let* ((c (regexp-captures pat rest))
                   (whole (car c)) (pre (nth c 1)) (body (nth c 2)) (post (nth c 3))
                   (before (byte-take rest idx))
                   (consumed (- (utf8-length whole) (utf8-length post)))
                   (after (byte-drop rest (+ idx consumed))))
              (loop after
                    (cons close (cons body (cons open (cons pre (cons before acc))))))))))))

;; Strip trailing sentence punctuation from a bare URL match so
;; "See https://example.com." keeps the period as ordinary text.
(define (org--trim-bare-url url)
  (let ((c (regexp-captures "^(.*?)([.,;:!?]+)$" url)))
    (if (null? c) url (nth c 1))))

(define org--link-token-re "\\[\\[[^]]+\\](?:\\[[^]]+\\])?\\]")
(define org--url-token-re "(^|[ \t\n({'\"-])(https?://[^ \t\n<>\\)\\]]+)")
(define org--tilde-code-re "(^|[ \t\n({'\"-])~([^ \t\n~](?:[^~\n]*[^ \t\n~])?)~($|[ \t\n.,;:!?'\"()}\\-])")
(define org--eq-code-re "(^|[ \t\n({'\"-])=([^ \t\n=](?:[^=\n]*[^ \t\n=])?)=($|[ \t\n.,;:!?'\"()}\\-])")

;; Find the earliest protected inline token in `s`:
;;   - Org link (`[[url]]` / `[[url][desc]]`)
;;   - Bare URL (`https://…` / `http://…`)
;;   - Boundary-checked inline code/verbatim (`~…~` / `=…=`)
;; Returns `(kind token-start token-end payload)` or #f.
(define (org--next-protected s)
  (let* ((pick (lambda (best cand)
                 (cond ((not cand) best)
                       ((not best) cand)
                       ((< (nth cand 1) (nth best 1)) cand)
                       (else best))))
         (l-idx (string-match org--link-token-re s))
         (l-cand (and (>= l-idx 0)
                      (let* ((c (regexp-captures org--link-token-re s))
                             (whole (car c)))
                        (list 'link l-idx (+ l-idx (utf8-length whole)) whole))))
         (u-idx (string-match org--url-token-re s))
         (u-cand (and (>= u-idx 0)
                      (let* ((c (regexp-captures org--url-token-re s))
                             (pre (nth c 1))
                             (url (org--trim-bare-url (nth c 2)))
                             (start (+ u-idx (utf8-length pre))))
                        (list 'url start (+ start (utf8-length url)) url))))
         (t-idx (string-match org--tilde-code-re s))
         (t-cand (and (>= t-idx 0)
                      (let* ((c (regexp-captures org--tilde-code-re s))
                             (whole (car c)) (pre (nth c 1))
                             (body (nth c 2)) (post (nth c 3))
                             (start (+ t-idx (utf8-length pre)))
                             (end (+ t-idx (- (utf8-length whole) (utf8-length post)))))
                        (list 'code start end body))))
         (e-idx (string-match org--eq-code-re s))
         (e-cand (and (>= e-idx 0)
                      (let* ((c (regexp-captures org--eq-code-re s))
                             (whole (car c)) (pre (nth c 1))
                             (body (nth c 2)) (post (nth c 3))
                             (start (+ e-idx (utf8-length pre)))
                             (end (+ e-idx (- (utf8-length whole) (utf8-length post)))))
                        (list 'code start end body)))))
    (pick (pick (pick l-cand u-cand) t-cand) e-cand)))

;; Split `s` around protected inline tokens (links, bare URLs, code/verbatim
;; spans) so emphasis rules only touch plain text between them and never mangle
;; URL paths, query strings, or code bodies.
(define (org--inline-split s link-fn url-fn code-fn text-fn)
  (let loop ((rest s) (acc '()))
    (let ((tok (org--next-protected rest)))
      (if (not tok)
          (string-concat (reverse (cons (text-fn rest) acc)))
          (let* ((kind (nth tok 0))
                 (start (nth tok 1))
                 (end (nth tok 2))
                 (payload (nth tok 3))
                 (before (byte-take rest start))
                 (after (byte-drop rest end))
                 (rendered (cond ((eq? kind 'link) (link-fn payload))
                                 ((eq? kind 'url)  (url-fn payload))
                                 (else             (code-fn payload)))))
            (loop after (cons rendered (cons (text-fn before) acc))))))))

;; ===========================================================================
;; Layer 3c — HTML export (walks the AST)
;; ===========================================================================
(define (org--inline->html s)
  (org--inline-split s
                     org--link->html
                     org--escape-html
                     (lambda (code) (string-append "<code>" (org--escape-html code) "</code>"))
                     (lambda (t) (org--emphasis->html (org--escape-html t)))))
(define (org--link->html s)
  (let ((c (regexp-captures "^\\[\\[([^]]+)\\]\\[([^]]+)\\]\\]$" s)))
    (if (not (null? c))
        (string-append "<a href=\"" (org--escape-html (nth c 1)) "\">"
                       (org--escape-html (nth c 2)) "</a>")
        (let ((u (regexp-captures "^\\[\\[([^]]+)\\]\\]$" s)))
          (if (not (null? u))
              (let ((eu (org--escape-html (nth u 1))))
                (string-append "<a href=\"" eu "\">" eu "</a>"))
              (org--escape-html s))))))
;; Italic runs FIRST: every tag the other rules emit has a `/` in its closing
;; half (`</strong>`), which the `/.../` rule would otherwise pair up.
(define (org--emphasis->html s)
  (let* ((s (org--replace-emph s "/" "<em>" "</em>"))
         (s (org--replace-emph s "*" "<strong>" "</strong>"))
         (s (org--replace-emph s "+" "<del>" "</del>"))
         (s (org--replace-emph s "_" "<u>" "</u>"))
         (s (replace-regexp-in-string "\\[fn:([^]\n]*)\\]" "<sup>$1</sup>" s)))
    s))

(define (org--list->html e tag)
  (string-append "<" tag ">\n"
    (string-concat (map (lambda (it)
                        (string-append "<li>"
                          (if (equal? (car it) "") "" (string-append "[" (car it) "] "))
                          (org--inline->html (cdr it)) "</li>\n"))
                      (nth e 1)))
    "</" tag ">\n"))

(define (org--table->html e)
  (string-append "<table>\n"
    (string-concat (map (lambda (row)
                        (if (equal? (car row) "sep")
                            ""
                            (string-append "<tr>"
                              (string-concat (map (lambda (c)
                                                  (string-append "<td>" (org--inline->html c) "</td>"))
                                                (cdr row)))
                              "</tr>\n")))
                      (nth e 1)))
    "</table>\n"))

(define (org--block->html e)
  (let ((type (car e)))
    (cond
      ((equal? type "heading")
       (let ((lvl (number->string (min 6 (nth e 1)))) (todo (nth e 2))
             (title (nth e 4)) (tags (nth e 5)))
         (string-append "<h" lvl ">"
           (if (equal? todo "") "" (string-append "<span class=\"todo\">" (org--escape-html todo) "</span> "))
           (org--inline->html title)
           (if (equal? tags "") "" (string-append " <span class=\"tags\">" (org--escape-html tags) "</span>"))
           "</h" lvl ">\n")))
      ((equal? type "para") (string-append "<p>" (org--inline->html (nth e 1)) "</p>\n"))
      ((equal? type "src") (string-append "<pre><code>" (org--escape-html (nth e 2)) "</code></pre>\n"))
      ((equal? type "example") (string-append "<pre>" (org--escape-html (nth e 1)) "</pre>\n"))
      ((equal? type "quote") (string-append "<blockquote>" (org--inline->html (nth e 1)) "</blockquote>\n"))
      ((equal? type "hr") "<hr>\n")
      ((equal? type "ulist") (org--list->html e "ul"))
      ((equal? type "olist") (org--list->html e "ol"))
      ((equal? type "table") (org--table->html e))
      (else ""))))

(define (org--doc-title ast)
  (let loop ((es ast))
    (cond ((null? es) "Untitled")
          ((and (equal? (car (car es)) "keyword")
                (equal? (string-upcase (nth (car es) 1)) "TITLE"))
           (nth (car es) 2))
          (else (loop (cdr es))))))

(define (org--ast->html ast)
  (string-append
    "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>"
    (org--escape-html (org--doc-title ast))
    "</title>\n<style>body{font-family:sans-serif;max-width:48rem;margin:2rem auto;padding:0 1rem;line-height:1.5}pre{background:#f4f4f4;padding:.6rem;overflow:auto}code{background:#f4f4f4}table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:.2rem .5rem}.todo{color:#c00}.tags{color:#888;font-size:.8em}</style>\n</head>\n<body>\n"
    (string-concat (map org--block->html ast))
    "</body>\n</html>\n"))

(define (org--html-output-path) (org--output-path ".html"))

;; C-c C-e h — export the current buffer to a sibling .html file.
(define-command (org-export-html)
  (let ((path (org--html-output-path)))
    (write-file path (org--ast->html (org-parse (buffer-string))))
    (message (string-append "Exported to " path))))


;; ===========================================================================
;; Layer 7j — export backends: Markdown, LaTeX, ASCII (walk the org-parse AST)
;; ===========================================================================
(define (org--range n) (range n))
(define (org--indent-lines text prefix)
  (join-lines (map (lambda (l) (string-append prefix l)) (split-many text "\n"))))
(define (org--ast-table->rows e)
  (map (lambda (r) (if (equal? (car r) "sep") "|-|" (org--row-from-cells (cdr r)))) (nth e 1)))


;; --- Markdown (GitHub-flavored) ---------------------------------------------
(define (org--inline->md s)
  (org--inline-split s
                     org--link->md
                     (lambda (u) u)
                     (lambda (code) (string-append "`" code "`"))
                     org--emphasis->md))
(define (org--link->md s)
  (let* ((s (replace-regexp-in-string "\\[\\[([^]]+)\\]\\[([^]]+)\\]\\]" "[$2]($1)" s))
         (s (replace-regexp-in-string "\\[\\[([^]]+)\\]\\]" "[$1]($1)" s)))
    s))
(define (org--emphasis->md s)
  (let* ((s (org--replace-emph s "*" "**" "**"))
         (s (org--replace-emph s "/" "_" "_"))
         (s (org--replace-emph s "+" "~~" "~~"))
         (s (replace-regexp-in-string "\\[fn:([^]\n]*)\\]" "[^$1]" s)))
    s))
(define (org--list->md e ordered)
  (let loop ((its (nth e 1)) (i 1) (acc ""))
    (if (null? its) acc
        (let ((it (car its)))
          (loop (cdr its) (+ i 1)
                (string-append acc (if ordered (string-append (number->string i) ". ") "- ")
                               (if (equal? (car it) "") "" (string-append "[" (car it) "] "))
                               (org--inline->md (cdr it)) "\n"))))))
(define (org--md-row cells ncols)
  (string-append "|"
    (string-concat (map (lambda (i) (string-append " " (org--inline->md (org--cell cells i)) " |")) (org--range ncols)))
    "\n"))
(define (org--table->md e)
  (let* ((rows (filter (lambda (r) (not (equal? (car r) "sep"))) (nth e 1)))
         (ncols (let loop ((rs rows) (m 1)) (if (null? rs) m (loop (cdr rs) (max m (length (cdr (car rs)))))))))
    (if (null? rows) ""
        (string-append (org--md-row (cdr (car rows)) ncols)
                       "|" (string-concat (map (lambda (i) " --- |") (org--range ncols))) "\n"
                       (string-concat (map (lambda (r) (org--md-row (cdr r) ncols)) (cdr rows)))))))
(define (org--block->md e)
  (let ((type (car e)))
    (cond
      ((equal? type "heading")
       (string-append (string-repeat "#" (min 6 (nth e 1))) " "
                      (if (equal? (nth e 2) "") "" (string-append (nth e 2) " "))
                      (org--inline->md (nth e 4))
                      (if (equal? (nth e 5) "") "" (string-append "  :" (nth e 5) ":")) "\n\n"))
      ((equal? type "para") (string-append (org--inline->md (nth e 1)) "\n\n"))
      ((equal? type "src") (string-append "```" (nth e 1) "\n" (nth e 2) "\n```\n\n"))
      ((equal? type "example") (string-append "```\n" (nth e 1) "\n```\n\n"))
      ((equal? type "quote") (string-append "> " (replace-regexp-in-string "\n" "\n> " (org--inline->md (nth e 1))) "\n\n"))
      ((equal? type "hr") "---\n\n")
      ((equal? type "ulist") (string-append (org--list->md e #f) "\n"))
      ((equal? type "olist") (string-append (org--list->md e #t) "\n"))
      ((equal? type "table") (string-append (org--table->md e) "\n"))
      (else ""))))
(define (org--ast->md ast)
  (let ((title (org--doc-title ast)))
    (string-append (if (equal? title "Untitled") "" (string-append "# " title "\n\n"))
                   (string-concat (map org--block->md ast)))))

;; --- LaTeX ------------------------------------------------------------------
(define (org--escape-latex-core s escape-tilde?)
  (string-concat
   (map (lambda (ch)
          (cond ((char=? ch #\\) "\\textbackslash{}")
                ((char=? ch #\{) "\\{")
                ((char=? ch #\}) "\\}")
                ((char=? ch #\%) "\\%")
                ((char=? ch #\&) "\\&")
                ((char=? ch #\#) "\\#")
                ((char=? ch #\_) "\\_")
                ((char=? ch #\$) "\\$")
                ((char=? ch #\^) "\\textasciicircum{}")
                ((and escape-tilde? (char=? ch #\~)) "\\textasciitilde{}")
                (else (string ch))))
        (string->list s))))
(define (org--escape-latex s) (org--escape-latex-core s #t))
;; Escape only the text between links/URLs/code: a URL keeps its `_` (hyperref
;; reads `\_` literally, breaking the link) — only `%` and `#` need escaping there.
(define (org--inline->latex s)
  (org--inline-split s
                     org--link->latex
                     (lambda (u) (string-append "\\url{" (org--latex-url u) "}"))
                     (lambda (code) (string-append "\\texttt{" (org--escape-latex code) "}"))
                     (lambda (t) (org--emphasis->latex (org--escape-latex t)))))
(define (org--latex-url u)
  (replace-regexp-in-string "#" "\\#" (replace-regexp-in-string "%" "\\%" u)))
(define (org--link->latex s)
  (let ((c (regexp-captures "^\\[\\[([^]]+)\\]\\[([^]]+)\\]\\]$" s)))
    (if (null? c)
        (let ((u (regexp-captures "^\\[\\[([^]]+)\\]\\]$" s)))
          (if (null? u) (org--escape-latex s)
              (string-append "\\url{" (org--latex-url (nth u 1)) "}")))
        (string-append "\\href{" (org--latex-url (nth c 1)) "}{"
                       (org--emphasis->latex (org--escape-latex (nth c 2))) "}"))))
(define (org--emphasis->latex s)
  (let* ((s (org--replace-emph s "*" "\\textbf{" "}"))
         (s (org--replace-emph s "/" "\\emph{" "}")))
    s))
(define (org--latex-section-cmd lvl)
  (cond ((= lvl 1) "\\section") ((= lvl 2) "\\subsection") ((= lvl 3) "\\subsubsection")
        ((= lvl 4) "\\paragraph") (else "\\subparagraph")))
(define (org--list->latex e ordered)
  (let ((env (if ordered "enumerate" "itemize")))
    (string-append "\\begin{" env "}\n"
      (string-concat (map (lambda (it) (string-append "\\item " (org--inline->latex (cdr it)) "\n")) (nth e 1)))
      "\\end{" env "}\n\n")))
(define (org--table->latex e)
  (let* ((rows (filter (lambda (r) (not (equal? (car r) "sep"))) (nth e 1)))
         (ncols (let loop ((rs rows) (m 1)) (if (null? rs) m (loop (cdr rs) (max m (length (cdr (car rs)))))))))
    (string-append "\\begin{tabular}{" (string-concat (map (lambda (i) "l") (org--range ncols))) "}\n"
      (string-concat (map (lambda (r)
        (string-append (string-join (map (lambda (i) (org--inline->latex (org--cell (cdr r) i))) (org--range ncols)) " & ")
                       " \\\\\n")) rows))
      "\\end{tabular}\n\n")))
(define (org--block->latex e)
  (let ((type (car e)))
    (cond
      ((equal? type "heading")
       (string-append (org--latex-section-cmd (nth e 1)) "{" (org--inline->latex (nth e 4)) "}\n\n"))
      ((equal? type "para") (string-append (org--inline->latex (nth e 1)) "\n\n"))
      ((equal? type "src") (string-append "\\begin{verbatim}\n" (nth e 2) "\n\\end{verbatim}\n\n"))
      ((equal? type "example") (string-append "\\begin{verbatim}\n" (nth e 1) "\n\\end{verbatim}\n\n"))
      ((equal? type "quote") (string-append "\\begin{quote}\n" (org--inline->latex (nth e 1)) "\n\\end{quote}\n\n"))
      ((equal? type "hr") "\\hrulefill\n\n")
      ((equal? type "ulist") (org--list->latex e #f))
      ((equal? type "olist") (org--list->latex e #t))
      ((equal? type "table") (org--table->latex e))
      (else ""))))
(define (org--ast->latex ast)
  (string-append
   "\\documentclass{article}\n\\usepackage[utf8]{inputenc}\n\\usepackage{hyperref}\n"
   "\\title{" (org--escape-latex (org--doc-title ast)) "}\n\\begin{document}\n\\maketitle\n\n"
   (string-concat (map org--block->latex ast))
   "\\end{document}\n"))

;; --- ASCII ------------------------------------------------------------------
(define (org--inline->ascii s)
  (org--inline-split s
                     org--link->ascii
                     (lambda (u) u)
                     (lambda (code) code)
                     org--emphasis->ascii))
(define (org--link->ascii s)
  (let* ((s (replace-regexp-in-string "\\[\\[([^]]+)\\]\\[([^]]+)\\]\\]" "$2 ($1)" s))
         (s (replace-regexp-in-string "\\[\\[([^]]+)\\]\\]" "$1" s)))
    s))
(define (org--emphasis->ascii s)
  (let* ((s (org--replace-emph s "*" "" ""))
         (s (org--replace-emph s "/" "" ""))
         (s (org--replace-emph s "+" "" "")))
    s))
(define (org--list->ascii e ordered)
  (let loop ((its (nth e 1)) (i 1) (acc ""))
    (if (null? its) acc
        (let ((it (car its)))
          (loop (cdr its) (+ i 1)
                (string-append acc (if ordered (string-append (number->string i) ". ") "- ")
                               (if (equal? (car it) "") "" (string-append "[" (car it) "] "))
                               (org--inline->ascii (cdr it)) "\n"))))))
(define (org--block->ascii e)
  (let ((type (car e)))
    (cond
      ((equal? type "heading")
       (let* ((title (string-append (if (equal? (nth e 2) "") "" (string-append (nth e 2) " "))
                                    (org--inline->ascii (nth e 4))))
              (ch (cond ((= (nth e 1) 1) "=") ((= (nth e 1) 2) "-") (else "~"))))
         (string-append title "\n" (string-repeat ch (string-width title)) "\n\n")))
      ((equal? type "para") (string-append (org--inline->ascii (nth e 1)) "\n\n"))
      ((equal? type "src") (string-append (org--indent-lines (nth e 2) "    ") "\n\n"))
      ((equal? type "example") (string-append (org--indent-lines (nth e 1) "    ") "\n\n"))
      ((equal? type "quote") (string-append (org--indent-lines (org--inline->ascii (nth e 1)) "  ") "\n\n"))
      ((equal? type "hr") "----------------------------------------\n\n")
      ((equal? type "ulist") (string-append (org--list->ascii e #f) "\n"))
      ((equal? type "olist") (string-append (org--list->ascii e #t) "\n"))
      ((equal? type "table") (string-append (join-lines (org--format-table (org--ast-table->rows e))) "\n\n"))
      (else ""))))
(define (org--ast->ascii ast) (string-concat (map org--block->ascii ast)))

;; Export commands (C-c C-e m / l / a).
(define-command (org-export-markdown)
  (let ((p (org--output-path ".md")))
    (write-file p (org--ast->md (org-parse (buffer-string)))) (message (string-append "Exported to " p))))
(define-command (org-export-latex)
  (let ((p (org--output-path ".tex")))
    (write-file p (org--ast->latex (org-parse (buffer-string)))) (message (string-append "Exported to " p))))
(define-command (org-export-ascii)
  (let ((p (org--output-path ".txt")))
    (write-file p (org--ast->ascii (org-parse (buffer-string)))) (message (string-append "Exported to " p))))

