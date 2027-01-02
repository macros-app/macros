;; requires: core helm hooks projectile session term tutorial

;; welcome.scm — the graphical welcome screen (`M-x welcome`) and startup-buffer
;; dispatch. A read-only special buffer (welcome-mode) featuring a large,
;; 2D viridis-gradient Macros `()` emblem beside centered rounded action cards
;; with bundled Lucide SVG icons (automatically stacking vertically in narrow
;; panes). Each menu row carries an action via per-line metadata; RET or a left
;; click runs it:
;;
;;   * "Tutorial"        -> help-with-tutorial (or [emacs]/[vim]/[helix] pills)
;;   * "Find a file"     -> helm-find-files
;;   * "Switch project"  -> projectile-switch-project
;;   * "Settings"        -> open-settings
;;   * a recent project  -> open a default file in that project
;;   * startup prefs     -> toggle `show-welcome-screen` and pick `startup-buffer`
;;                          (persisted immediately to settings.json via `save-option`)
;;
;; Recent projects come from projectile's persisted ring (*projectile-recent*,
;; written to ~/.config/macros/projects and reloaded at startup), so the list is
;; populated the moment the app opens — even before any file is visited.

;; --- configuration ----------------------------------------------------------
;; Candidate "default" files to open when a project row is clicked, in order.
;; README first; later entries are the "something else" fallback so an opened
;; file always exists to register the project with projectile.
(define *welcome-default-files*
  (list "README.md" "README.org" "README.rst" "README.txt" "README"
        "Cargo.toml" "package.json" "go.mod" "Makefile" "main.rs" "index.js"))

;; How many recent projects to list.
(define *welcome-recent-count* 5)

;; Outer display width (in monospace columns) of the menu cards, logo, and gap.
(define *welcome-card-width* 58)
(define *welcome-logo-width* 27)
(define *welcome-col-gap*    5)
;; Minimum pane width (cols) to show the side-by-side two-column hero layout
;; (`27 + 5 + 58 = 90` plus 2 cols margin on each side).
(define *welcome-side-by-side-min-cols* 94)

;; Selectable `startup-buffer` values: `(option-value pill-label display-name)`.
(define *welcome-startup-buffers*
  (list (list "empty"    "[empty]"   "empty buffer")
        (list "terminal" "[term]"    "terminal")
        (list "prose"    "[writer]"  "Writer")
        (list "scratch"  "[scratch]" "scratch")))

(define (welcome-normalize-startup-buffer val)
  (cond
    ((or (equal? val "terminal") (equal? val "term")) "terminal")
    ((or (equal? val "prose") (equal? val "writer"))  "prose")
    ((equal? val "scratch")                           "scratch")
    (else                                             "empty")))

(define (welcome-startup-buffer-label choice)
  (cond
    ((equal? choice "terminal") "terminal")
    ((equal? choice "prose")    "Writer")
    ((equal? choice "scratch")  "scratch")
    (else                       "empty buffer")))

(define (welcome-show-on-startup?)
  (if (get-option "show-welcome-screen") #t #f))

(define (welcome-toggle-show-on-startup)
  (let ((next (not (welcome-show-on-startup?))))
    (message (if next
                 "Welcome screen will show on startup"
                 "Welcome screen hidden on startup (re-open with M-x welcome)"))
    (save-option "show-welcome-screen" next)))

(define (welcome-select-startup-buffer value label)
  (message (string-append "Default buffer set to " label))
  (save-option "startup-buffer" value))

;; --- Macros `()` gradient logo ----------------------------------------------
;; High-resolution 2x2 quadrant-block rasterization of `assets/brand/logo.svg`
;; (`M430,288 Q260,512 430,736` and `M594,288 Q764,512 594,736`), rendered in
;; the bundled `"Macros Plot"` font so adjacent quadrant blocks tile seamlessly
;; with zero horizontal or vertical gaps.
;;
;; Each entry is `(indent left-stroke gap right-stroke trail)` summing to
;; exactly `*welcome-logo-width*` (27) display columns:
;;   - `left-stroke` is shaded outer-rim -> viridis core -> bright inner rim
;;   - `right-stroke` is shaded bright inner rim -> viridis core -> outer-rim
;; giving a true 2D gradient: top-to-bottom viridis heat ramp matching the
;; official icon plus a subtle horizontal specular glow along the inner curve.
(define *welcome-logo-rows*
  (list
    (list "       " "▄▄▄▄"    "     "         "▄▄▄▄"    "       ")
    (list "      "  "▟████▘"  "   "           "▝████▙"  "      " )
    (list "    "    "▗█████▘" "     "         "▝█████▖" "    "   )
    (list "   "     "▗████▛▘" "       "       "▝▜████▖" "   "    )
    (list "   "     "▟████"   "           "   "████▙"   "   "    )
    (list "  "      "▐████▘"  "           "   "▝████▌"  "  "     )
    (list "  "      "▟████"   "             " "████▙"   "  "     )
    (list "  "      "████▌"   "             " "▐████"   "  "     )
    (list "  "      "▜████"   "             " "████▛"   "  "     )
    (list "  "      "▐████▖"  "           "   "▗████▌"  "  "     )
    (list "   "     "▜████"   "           "   "████▛"   "   "    )
    (list "   "     "▝████▙▖" "       "       "▗▟████▘" "   "    )
    (list "    "    "▝█████▖" "     "         "▗█████▘" "    "   )
    (list "      "  "▜████▖"  "   "           "▗████▛"  "      " )
    (list "       " "▀▀▀▀"    "     "         "▀▀▀▀"    "       ")))

;; 15-stop viridis heat gradient from `assets/brand/logo.svg` (top solar yellow
;; #fde725 -> lime #a0da39 -> emerald teal #1fa187 -> bottom ocean blue #365c8d).
;; Each entry is `(outer-hex core-hex inner-highlight-hex)`.
(define *welcome-logo-palette*
  (list
    (list "#dac720" "#fde725" "#fdec55")
    (list "#c7c424" "#e7e42a" "#ecea59")
    (list "#b3c128" "#d1e12f" "#dbe75c")
    (list "#a0bf2c" "#bbde33" "#cae560")
    (list "#8dbc30" "#a4db38" "#b8e364")
    (list "#77b33c" "#8bd146" "#a4db6e")
    (list "#61a94a" "#71c556" "#90d27b")
    (list "#4a9f57" "#56b966" "#7bc987")
    (list "#349565" "#3cae75" "#67c094")
    (list "#1d8b73" "#22a285" "#52b7a0")
    (list "#1e8075" "#239488" "#54aca2")
    (list "#227376" "#288689" "#57a1a3")
    (list "#266777" "#2d788b" "#5b96a4")
    (list "#2a5b78" "#316a8c" "#5f8ba5")
    (list "#2e4f79" "#365c8d" "#6280a6")))

;; 9-stop symmetric horizontal viridis ramp for the accent hairline rule.
(define *welcome-rule-palette*
  (list "#365c8d" "#268d89" "#56b966" "#b0dc36" "#fde725"
        "#b0dc36" "#56b966" "#268d89" "#365c8d"))

;; Install the welcome screen's gradient and icon faces. These face names are
;; outside the bundled theme face set, so they persist across `load-theme`.
(define (welcome-define-faces)
  (let loop ((i 0) (pal *welcome-logo-palette*))
    (when (not (null? pal))
      (let* ((row (car pal))
             (idx (int->string i))
             (fo (string-append "welcome-logo-o-" idx))
             (fm (string-append "welcome-logo-m-" idx))
             (fi (string-append "welcome-logo-i-" idx)))
        (set-face fo (car row))
        (set-face fm (cadr row))
        (set-face fi (caddr row))
        (set-face-font fo "Macros Plot")
        (set-face-font fm "Macros Plot")
        (set-face-font fi "Macros Plot"))
      (loop (+ i 1) (cdr pal))))
  (let loop ((i 0) (pal *welcome-rule-palette*))
    (when (not (null? pal))
      (set-face (string-append "welcome-rule-" (int->string i)) (car pal))
      (loop (+ i 1) (cdr pal))))
  ;; Section header and per-row SVG icon tints drawn from the brand ramp.
  (set-face "welcome-section" "#1fa187")
  (set-face-bold "welcome-section" #t)
  (set-face "welcome-icon-0" "#7ad151")
  (set-face "welcome-icon-1" "#1fa187")
  (set-face "welcome-icon-2" "#277f8e")
  (set-face "welcome-icon-3" "#5b89c4"))

;; --- per-render state -------------------------------------------------------
(define *welcome-lines*    '())   ; rendered text, reversed
(define *welcome-faces*    '())   ; (line face), reversed
(define *welcome-overlays* '())   ; (start end face) byte spans, reversed
(define *welcome-icons*    '())   ; (line byte-col icon-name face), reversed
(define *welcome-actions*  '())   ; (line lo hi thunk), reversed
(define *welcome-n*        0)     ; current 0-based line index
(define *welcome-byte*     0)     ; current byte offset at start of line

;; Record an action thunk for `line`, active over byte-columns [lo,hi); lo/hi #f
;; means the whole line. (Columns are byte offsets from the line start, matching
;; `point` / `line-bounds`, so a click or RET on a multi-byte line still lands on
;; the right segment.) Newest-first, like the other welcome state.
(define (welcome-add-action line lo hi action)
  (set! *welcome-actions* (cons (list line lo hi action) *welcome-actions*)))

;; Emit one plain line, optionally tagging it with a line face and whole-line action.
(define (welcome-emit text face action)
  (set! *welcome-lines* (cons text *welcome-lines*))
  (when face
    (set! *welcome-faces* (cons (list *welcome-n* face) *welcome-faces*)))
  (when action
    (welcome-add-action *welcome-n* #f #f action))
  (set! *welcome-byte* (+ *welcome-byte* (utf8-length text) 1))
  (set! *welcome-n* (+ *welcome-n* 1)))

;; Emit one line assembled from `(text face)` segments, recording exact UTF-8
;; byte overlay spans automatically. Optional `icon` is `(byte-col name face)`
;; relative to the line start; `actions` is a list of `(lo hi thunk)`.
(define (welcome-emit-rich segments icon actions)
  (let loop ((segs segments) (texts '()) (at *welcome-byte*))
    (if (null? segs)
        (let ((text (string-concat (reverse texts))))
          (set! *welcome-lines* (cons text *welcome-lines*))
          (when icon
            (set! *welcome-icons*
                  (cons (list *welcome-n* (car icon) (cadr icon) (caddr icon))
                        *welcome-icons*)))
          (for-each
            (lambda (act)
              (welcome-add-action *welcome-n* (car act) (cadr act) (caddr act)))
            actions)
          (set! *welcome-byte* (+ *welcome-byte* (utf8-length text) 1))
          (set! *welcome-n* (+ *welcome-n* 1)))
        (let* ((seg (car segs))
               (s (car seg))
               (face (cadr seg))
               (n (utf8-length s)))
          (when (and face (> n 0))
            (set! *welcome-overlays*
                  (cons (list at (+ at n) face) *welcome-overlays*)))
          (loop (cdr segs) (cons s texts) (+ at n))))))

;; Total UTF-8 byte length of a list of `(text face)` segments.
(define (welcome-segs-bytes segs)
  (let loop ((ss segs) (n 0))
    (if (null? ss) n (loop (cdr ss) (+ n (utf8-length (car (car ss))))))))

;; --- recent projects --------------------------------------------------------
;; The first `n` of projectile's persisted recent-projects ring, newest-first,
;; skipping any root that has since been deleted from disk.
(define (welcome-recent-projects n)
  (take (filter (lambda (root) (file-exists? root)) *projectile-recent*) n))

;; --- default-file resolution ------------------------------------------------
(define (welcome-first-existing root names)
  (cond ((null? names) #f)
        ((file-exists? (path-join root (car names))) (path-join root (car names)))
        (else (welcome-first-existing root (cdr names)))))

(define (welcome-first-file root)
  (let loop ((entries (list-directory root)))
    (cond ((null? entries) #f)
          ((ends-with? (car entries) "/") (loop (cdr entries)))
          (else (car entries)))))

(define (welcome-project-file root)
  (or (welcome-first-existing root *welcome-default-files*)
      (welcome-first-file root)
      (let ((fs (project-files root)))
        (if (null? fs) #f (car fs)))))

(define (welcome-open-project root)
  (let ((file (welcome-project-file root)))
    (if file
        (open-file file)          ; find-file-hook -> projectile registers the root
        (message (string-append "No file to open in " (basename root))))))

;; --- text layout helpers ----------------------------------------------------
(define (welcome-pad s width) (pad-right s width))

;; Horizontal left margin in spaces to center an element of `width` display
;; columns inside `cols`, keeping at least a 2-column breathing margin.
(define (welcome-margin cols width)
  (string-repeat " " (max 2 (quotient (- cols width) 2))))

;; Truncate `s` on the right with "…" so it never exceeds `max-len` chars.
(define (welcome-truncate-right s max-len)
  (if (<= (string-length s) max-len)
      s
      (string-append (substring s 0 (max 0 (- max-len 1))) "…")))

;; Truncate a path on the left with "…" so the directory/file tail stays visible.
(define (welcome-truncate-left s max-len)
  (let ((n (string-length s)))
    (if (<= n max-len)
        s
        (string-append "…" (substring s (max 0 (+ (- n max-len) 1)) n)))))

;; Replace a leading $HOME with "~" for compact paths.
(define (welcome-abbrev path)
  (let ((home (getenv "HOME")))
    (if (and home (not (equal? home "")) (starts-with? path home))
        (string-append "~" (substring path (string-length home) (string-length path)))
        path)))

;; Split a stroke string into `(first-char middle-chars last-char)` segments for
;; 2D outer/core/inner gradient shading. Short strokes (<= 2 chars) omit middle.
(define (welcome-stroke-segments stroke left-face mid-face right-face)
  (let ((n (string-length stroke)))
    (cond
      ((<= n 0) '())
      ((= n 1) (list (list stroke mid-face)))
      ((= n 2) (list (list (substring stroke 0 1) left-face)
                     (list (substring stroke 1 2) right-face)))
      (else (list (list (substring stroke 0 1) left-face)
                  (list (substring stroke 1 (- n 1)) mid-face)
                  (list (substring stroke (- n 1) n) right-face))))))

;; Build the 15 rows of the Macros `()` logo as a list of segment lists, each
;; spanning exact display width `*welcome-logo-width*` (27 columns).
(define (welcome-build-logo-rows)
  (let loop ((i 0) (rows *welcome-logo-rows*) (acc '()))
    (if (null? rows)
        (reverse acc)
        (let* ((row     (car rows))
               (indent  (car row))
               (left-s  (cadr row))
               (gap     (caddr row))
               (right-s (cadddr row))
               (trail   (nth row 4))
               (idx (int->string i))
               (fo (string-append "welcome-logo-o-" idx))
               (fm (string-append "welcome-logo-m-" idx))
               (fi (string-append "welcome-logo-i-" idx))
               (segs (append
                       (list (list indent #f))
                       (welcome-stroke-segments left-s fo fm fi)
                       (list (list gap #f))
                       (welcome-stroke-segments right-s fi fm fo)
                       (list (list trail #f)))))
          (loop (+ i 1) (cdr rows) (cons segs acc))))))

;; --- composable right-column card rows --------------------------------------
;; Each card row is `(segments icon actions)` where `icon` (`(byte-col name face)`
;; or `#f`) and `actions` (`((lo hi thunk) ...)`) use byte offsets relative to
;; column 0 of the card itself (`│` starts at byte 0). Composing side-by-side or
;; stacked simply prepends the left prefix and shifts those offsets by the
;; prefix's exact UTF-8 byte length.
(define (welcome-card-row segs icon actions) (list segs icon actions))

(define (welcome-card-top-row title)
  (let ((tail-n (max 1 (- *welcome-card-width* 5 (string-length title)))))
    (welcome-card-row
      (list (list "╭─ " "comment")
            (list title "welcome-section")
            (list (string-append " " (string-repeat "─" tail-n) "╮") "comment"))
      #f '())))

(define (welcome-card-blank-row)
  (welcome-card-row
    (list (list "│" "comment")
          (list (string-repeat " " (- *welcome-card-width* 2)) #f)
          (list "│" "comment"))
    #f '()))

(define (welcome-card-bottom-row)
  (welcome-card-row
    (list (list (string-append "╰" (string-repeat "─" (- *welcome-card-width* 2)) "╯")
                "comment"))
    #f '()))

(define (welcome-card-action-row icon-name icon-face label shortcut action)
  (let* ((inner-w (- *welcome-card-width* 2))
         (gap-n (max 2 (- inner-w 5 (string-length label) (string-length shortcut) 2))))
    ;; Icon sits after "│" (3 bytes) + "  " (2 bytes) = byte offset 5.
    (welcome-card-row
      (list (list "│" "comment")
            (list "     " #f)
            (list label "foreground")
            (list (string-repeat " " gap-n) #f)
            (list shortcut "comment")
            (list "  " #f)
            (list "│" "comment"))
      (list 5 icon-name icon-face)
      (list (list #f #f action)))))

(define (welcome-card-tutorial-row)
  (let* ((border-bytes 3) ; "│" is 3 UTF-8 bytes
         (prefix "     Tutorial      ")
         (emacs-label "[emacs]")
         (gap "  ")
         (vim-label "[vim]")
         (helix-label "[helix]")
         (shortcut "C-h t")
         (right-gap-n (max 2 (- (- *welcome-card-width* 2)
                                (string-length prefix)
                                (string-length emacs-label)
                                (string-length gap)
                                (string-length vim-label)
                                (string-length gap)
                                (string-length helix-label)
                                (string-length shortcut)
                                2)))
         (emacs-lo (+ border-bytes (utf8-length prefix)))
         (emacs-hi (+ emacs-lo (utf8-length emacs-label)))
         (vim-lo   (+ emacs-hi (utf8-length gap)))
         (vim-hi   (+ vim-lo (utf8-length vim-label)))
         (helix-lo (+ vim-hi (utf8-length gap)))
         (helix-hi (+ helix-lo (utf8-length helix-label))))
    (welcome-card-row
      (list (list "│" "comment")
            (list "     " #f)
            (list "Tutorial" "foreground")
            (list "      " #f)
            (list emacs-label "function")
            (list gap #f)
            (list vim-label "function")
            (list gap #f)
            (list helix-label "function")
            (list (string-repeat " " right-gap-n) #f)
            (list shortcut "comment")
            (list "  " #f)
            (list "│" "comment"))
      (list 5 "file-text" "welcome-icon-0")
      (list (list emacs-lo emacs-hi (lambda () (help-with-emacs-tutorial)))
            (list vim-lo   vim-hi   (lambda () (help-with-vim-tutorial)))
            (list helix-lo helix-hi (lambda () (help-with-helix-tutorial)))
            (list #f #f (lambda () (help-with-tutorial)))))))

(define (welcome-card-project-row root)
  (let ((name (welcome-pad (welcome-truncate-right (basename root) 18) 20))
        (path (welcome-pad (welcome-truncate-left (welcome-abbrev root) 29) 29)))
    (welcome-card-row
      (list (list "│" "comment")
            (list "     " #f)
            (list name "foreground")
            (list path "comment")
            (list "  " #f)
            (list "│" "comment"))
      (list 5 "folder" "welcome-icon-1")
      (list (list #f #f (lambda () (welcome-open-project root)))))))

(define (welcome-card-empty-projects-row)
  (let* ((empty-msg "No recent projects yet — open a file to begin")
         (inner-w (- *welcome-card-width* 2))
         (lpad (quotient (- inner-w (string-length empty-msg)) 2))
         (rpad (max 0 (- inner-w lpad (string-length empty-msg)))))
    (welcome-card-row
      (list (list "│" "comment")
            (list (string-repeat " " lpad) #f)
            (list empty-msg "comment")
            (list (string-repeat " " rpad) #f)
            (list "│" "comment"))
      #f '())))

;; Assemble the two stacked cards (Getting Started + Recent Projects) as a list
;; of composable card rows.
(define (welcome-build-card-rows projects)
  (append
    (list (welcome-card-top-row "Getting Started")
          (welcome-card-blank-row)
          (welcome-card-tutorial-row)
          (welcome-card-action-row "search" "welcome-icon-1"
                                   "Find a file" "C-x C-f"
                                   (lambda () (helm-find-files)))
          (welcome-card-action-row "folder" "welcome-icon-2"
                                   "Switch project" "C-c p p"
                                   (lambda () (projectile-switch-project)))
          (welcome-card-action-row "settings-2" "welcome-icon-3"
                                   "Settings" "M-x settings"
                                   (lambda () (open-settings)))
          (welcome-card-blank-row)
          (welcome-card-bottom-row)
          ;; 1-row visual gap between the two cards.
          (welcome-card-row '() #f '())
          (welcome-card-top-row "Recent Projects")
          (welcome-card-blank-row))
    (if (null? projects)
        (list (welcome-card-empty-projects-row))
        (map welcome-card-project-row projects))
    (list (welcome-card-blank-row)
          (welcome-card-bottom-row))))

;; Shift a list of `(lo hi thunk)` action ranges by `shift` bytes.
(define (welcome-shift-actions actions shift)
  (map (lambda (act)
         (let ((lo (car act)) (hi (cadr act)) (thunk (caddr act)))
           (if (and lo hi)
               (list (+ lo shift) (+ hi shift) thunk)
               (list #f #f thunk))))
       actions))

;; Shift a card row's icon & click byte ranges by `shift` and emit with `prefix-segs`.
(define (welcome-emit-prefixed-card-row prefix-segs card-row)
  (let* ((shift   (welcome-segs-bytes prefix-segs))
         (r-segs  (car card-row))
         (r-icon  (cadr card-row))
         (r-acts  (caddr card-row))
         (icon    (and r-icon
                       (list (+ (car r-icon) shift) (cadr r-icon) (caddr r-icon))))
         (actions (welcome-shift-actions r-acts shift)))
    (welcome-emit-rich (append prefix-segs r-segs) icon actions)))

;; Build `(segments actions display-width)` for the "Show welcome on startup"
;; checkbox, with action byte offsets relative to column 0 of the fragment.
(define (welcome-startup-toggle-part show?)
  (let* ((box        (if show? "[✓]" "[ ]"))
         (label      " Show welcome on startup")
         (box-face   (if show? "welcome-section" "comment"))
         (label-face (if show? "foreground" "comment"))
         (segs       (list (list box box-face) (list label label-face)))
         (bytes      (+ (utf8-length box) (utf8-length label)))
         (width      (+ (string-length box) (string-length label)))
         (acts       (list (list 0 bytes (lambda () (welcome-toggle-show-on-startup))))))
    (list segs acts width)))

;; Build `(segments actions display-width)` for the default-buffer pill selector,
;; with action byte offsets relative to column 0 of the fragment.
(define (welcome-startup-picker-part active-choice)
  (let ((prefix "Default: "))
    (let loop ((items *welcome-startup-buffers*)
               (first? #t)
               (segs (list (list prefix "comment")))
               (acts '())
               (pos (utf8-length prefix))
               (width (string-length prefix)))
      (if (null? items)
          (list (reverse segs) (reverse acts) width)
          (let* ((item    (car items))
                 (val     (car item))
                 (pill    (cadr item))
                 (display (caddr item))
                 (segs1   (if first? segs (cons (list "  " #f) segs)))
                 (pos1    (if first? pos (+ pos 2)))
                 (width1  (if first? width (+ width 2)))
                 (face    (if (equal? val active-choice) "welcome-section" "comment"))
                 (p-bytes (utf8-length pill))
                 (act     (list pos1 (+ pos1 p-bytes)
                                (lambda () (welcome-select-startup-buffer val display)))))
            (loop (cdr items)
                  #f
                  (cons (list pill face) segs1)
                  (cons act acts)
                  (+ pos1 p-bytes)
                  (+ width1 (string-length pill))))))))

;; Minimum pane width (cols) to fit the startup toggle and default-buffer picker
;; on a single centered line (`27 + 7 + 45 = 79` plus 2 cols margin per side).
(define *welcome-prefs-single-line-min-cols* 83)

;; Emit the centered startup-preferences strip (single line when wide, stacked
;; across two centered lines in narrow panes).
(define (welcome-emit-startup-prefs cols show? active-choice)
  (let* ((toggle   (welcome-startup-toggle-part show?))
         (t-segs   (car toggle))
         (t-acts   (cadr toggle))
         (t-width  (caddr toggle))
         (picker   (welcome-startup-picker-part active-choice))
         (p-segs   (car picker))
         (p-acts   (cadr picker))
         (p-width  (caddr picker))
         (sep      "   ·   ")
         (comb-w   (+ t-width (string-length sep) p-width)))
    (if (>= cols *welcome-prefs-single-line-min-cols*)
        (let* ((pad      (welcome-margin cols comb-w))
               (pad-b    (utf8-length pad))
               (t-bytes  (welcome-segs-bytes t-segs))
               (p-shift  (+ pad-b t-bytes (utf8-length sep))))
          (welcome-emit-rich
            (append (list (list pad #f))
                    t-segs
                    (list (list sep "comment"))
                    p-segs)
            #f
            (append (welcome-shift-actions t-acts pad-b)
                    (welcome-shift-actions p-acts p-shift))))
        (let* ((t-pad   (welcome-margin cols t-width))
               (t-pad-b (utf8-length t-pad))
               (p-pad   (welcome-margin cols p-width))
               (p-pad-b (utf8-length p-pad)))
          (welcome-emit-rich
            (cons (list t-pad #f) t-segs)
            #f
            (append (welcome-shift-actions t-acts t-pad-b)
                    (list (list #f #f (lambda () (welcome-toggle-show-on-startup))))))
          (welcome-emit-rich
            (cons (list p-pad #f) p-segs)
            #f
            (welcome-shift-actions p-acts p-pad-b))))))

;; Emit a centered 44-column horizontal hairline sweeping smoothly through the
;; viridis palette (indigo -> teal -> emerald -> lime -> gold -> ... -> indigo).
(define (welcome-emit-gradient-rule cols)
  (let* ((widths (list 5 5 5 5 4 5 5 5 5))
         (pad (welcome-margin cols 44)))
    (let loop ((i 0) (ws widths) (segs (list (list pad #f))))
      (if (null? ws)
          (welcome-emit-rich (reverse segs) #f '())
          (loop (+ i 1)
                (cdr ws)
                (cons (list (string-repeat "─" (car ws))
                            (string-append "welcome-rule-" (int->string i)))
                      segs))))))

;; --- rendering --------------------------------------------------------------
(define (welcome-render)
  (welcome-define-faces)
  (set! *welcome-lines*    '())
  (set! *welcome-faces*    '())
  (set! *welcome-overlays* '())
  (set! *welcome-icons*    '())
  (set! *welcome-actions*  '())
  (set! *welcome-n*        0)
  (set! *welcome-byte*     0)

  (let* ((raw-cols  (window-columns))
         (raw-rows  (window-rows))
         (cols      (if (> raw-cols 0) raw-cols 108))
         (rows      (if (> raw-rows 0) raw-rows 34))
         (projects  (welcome-recent-projects *welcome-recent-count*))
         (logo-rows (welcome-build-logo-rows))
         (card-rows (welcome-build-card-rows projects))
         (logo-h    (length logo-rows))
         (cards-h   (length card-rows))
         (side-by-side? (>= cols *welcome-side-by-side-min-cols*))
         (show-startup? (welcome-show-on-startup?))
         (startup-choice (welcome-normalize-startup-buffer (get-option "startup-buffer")))
         (prefs-h   (if (>= cols *welcome-prefs-single-line-min-cols*) 1 2))
         (tagline   "The Emacs you know, with a modern engine")
         (footer    (string-append "RET or click to open  ·  q for "
                                   (welcome-startup-buffer-label startup-choice)
                                   "  ·  M-x commands"))
         ;; Total rendered height for vertical centering.
         (hero-h    (if side-by-side?
                        (max logo-h cards-h)
                        (+ logo-h 2 cards-h)))
         (content-h (+ hero-h 6 prefs-h)) ; blank + tagline + rule + blank + prefs + blank + footer
         (top-pad   (max 1 (quotient (- rows content-h) 2))))

    ;; Vertical centering margin.
    (let loop ((k 0))
      (when (< k top-pad)
        (welcome-emit "" #f #f)
        (loop (+ k 1))))

    (if side-by-side?
        ;; Two-column hero: gradient Macros `()` logo vertically centered on the
        ;; left, Getting Started + Recent Projects cards stacked on the right.
        (let* ((total-w (+ *welcome-logo-width* *welcome-col-gap* *welcome-card-width*))
               (pad     (welcome-margin cols total-w))
               (gutter  (string-repeat " " *welcome-col-gap*))
               (blank-l (list (list (string-repeat " " *welcome-logo-width*) #f)))
               (l-off   (quotient (- hero-h logo-h) 2))
               (r-off   (quotient (- hero-h cards-h) 2)))
          (let loop ((i 0))
            (when (< i hero-h)
              (let* ((l-idx (- i l-off))
                     (r-idx (- i r-off))
                     (l-segs (if (and (>= l-idx 0) (< l-idx logo-h))
                                 (nth logo-rows l-idx)
                                 blank-l))
                     (r-row  (if (and (>= r-idx 0) (< r-idx cards-h))
                                 (nth card-rows r-idx)
                                 (welcome-card-row '() #f '())))
                     (has-r? (not (null? (car r-row)))))
                (if has-r?
                    (welcome-emit-prefixed-card-row
                      (append (list (list pad #f)) l-segs (list (list gutter #f)))
                      r-row)
                    (welcome-emit-rich (cons (list pad #f) l-segs) #f '())))
              (loop (+ i 1)))))
        ;; Narrow pane fallback: logo centered above the stacked cards.
        (let ((logo-pad (welcome-margin cols *welcome-logo-width*))
              (card-pad (welcome-margin cols *welcome-card-width*)))
          (for-each
            (lambda (l-segs) (welcome-emit-rich (cons (list logo-pad #f) l-segs) #f '()))
            logo-rows)
          (welcome-emit "" #f #f)
          (welcome-emit "" #f #f)
          (for-each
            (lambda (r-row)
              (if (null? (car r-row))
                  (welcome-emit "" #f #f)
                  (welcome-emit-prefixed-card-row (list (list card-pad #f)) r-row)))
            card-rows)))

    ;; Subtle centered tagline, viridis gradient rule, startup prefs, and footer hints.
    (welcome-emit "" #f #f)
    (welcome-emit (string-append (welcome-margin cols (string-length tagline)) tagline)
                  "comment" #f)
    (welcome-emit-gradient-rule cols)
    (welcome-emit "" #f #f)
    (welcome-emit-startup-prefs cols show-startup? startup-choice)
    (welcome-emit "" #f #f)
    (welcome-emit (string-append (welcome-margin cols (string-length footer)) footer)
                  "comment" #f))

  (render-buffer "*welcome*" "welcome-mode"
                 (join-lines (reverse *welcome-lines*))
                 (reverse *welcome-faces*))
  (clear-overlays)
  (overlay-set-faces (reverse *welcome-overlays*))
  (clear-line-icons)
  (for-each
    (lambda (ic) (add-line-icon (car ic) (cadr ic) (caddr ic) (cadddr ic)))
    (reverse *welcome-icons*)))

;; --- interaction ------------------------------------------------------------
;; The action thunk for (line, col): the first segment whose [lo,hi) byte range
;; contains col wins; otherwise a whole-line action (lo/hi #f) for that line, if
;; any; otherwise #f. A precise label hit (mouse, or RET with point on it) thus
;; beats the row's fallback regardless of record order.
(define (welcome-action-at line col)
  (let loop ((as *welcome-actions*) (whole #f))
    (if (null? as)
        whole
        (let* ((rec (car as)) (rl (car rec)) (lo (cadr rec)) (hi (caddr rec))
               (thunk (cadddr rec)))
          (cond ((not (= rl line)) (loop (cdr as) whole))
                ((and lo hi)
                 (if (and (>= col lo) (< col hi)) thunk (loop (cdr as) whole)))
                (else (loop (cdr as) thunk)))))))

;; RET / left click: run the action under point on the current line, if any.
;; `col` is the byte offset of point within the line (point minus line start),
;; matching the byte-column ranges stored by `welcome-emit-rich`. Clicks on
;; the logo or blank lines do nothing.
(define (welcome-visit)
  (let* ((line (buffer-line))
         (col  (- (point) (car (line-bounds))))
         (act  (welcome-action-at line col)))
    (when act (act))))

;; Show (or refresh) the welcome buffer and switch to it.
(define (welcome) (welcome-render))
(define (welcome-refresh) (welcome-render))

;; Re-center automatically when the window or split pane is resized while
;; `*welcome*` is visible.
(define (welcome-on-resize)
  (when (equal? (current-buffer) "*welcome*")
    (welcome-render)))

;; Re-render `*welcome*` live when startup preferences change (from `*welcome*`
;; itself or from the Settings window).
(define (welcome-on-option-change _val)
  (when (equal? (current-buffer) "*welcome*")
    (welcome-render)))

;; q dismisses the splash to the configured `startup-buffer`.
(define (welcome-dismiss)
  (let ((choice (welcome-normalize-startup-buffer (get-option "startup-buffer"))))
    (cond
      ((equal? choice "terminal") (term))
      ((equal? choice "prose")    (new-prose-buffer))
      ((equal? choice "scratch")  (switch-to-buffer "*scratch*"))
      (else                       (new-empty-buffer)))
    (kill-buffer-named "*welcome*")))

;; Keep the welcome canvas crisp and distraction-free (no gutter line numbers,
;; no soft wrap breaking centered graphics, no full-width hl-line bar cutting
;; across the logo or cards).
(set-option "line-numbers:welcome-mode" "false")
(set-option "word-wrap:welcome-mode" "false")
(set-option "hl-line:welcome-mode" "false")

(define-list-mode-keys "welcome-mode" 'welcome-visit)
(define-key "welcome-mode" "mouse-1" 'welcome-visit)
(define-key "welcome-mode" "g"       'welcome-refresh)
(define-key "welcome-mode" "q"       'welcome-dismiss)  ; splash q ≠ kill-buffer

;; Under evil-mode, the collection layer (evil.scm) gives this read-only buffer
;; only j/k. Add horizontal motion so the cursor can reach a specific target on a
;; multi-target row — e.g. the [emacs] vs [vim] labels on the tutorial line,
;; which RET then opens.
(define-key "evil-normal:welcome-mode" "h" 'backward-char)
(define-key "evil-normal:welcome-mode" "l" 'forward-char)
(define-key "evil-normal:welcome-mode" "w" 'forward-word-start)
(define-key "evil-normal:welcome-mode" "b" 'backward-word-start)
(define-key "evil-normal:welcome-mode" "0" 'move-beginning-of-line)
(define-key "evil-normal:welcome-mode" "$" 'move-end-of-line)

;; Same horizontal motion under helix-mode (its collection layer also gives this
;; buffer only j/k), so a Helix user can reach the [helix] label and press RET.
(define-key "helix-normal:welcome-mode" "h" 'backward-char)
(define-key "helix-normal:welcome-mode" "l" 'forward-char)
(define-key "helix-normal:welcome-mode" "w" 'forward-word-start)
(define-key "helix-normal:welcome-mode" "b" 'backward-word-start)
(define-key "helix-normal:welcome-mode" "0" 'move-beginning-of-line)
(define-key "helix-normal:welcome-mode" "$" 'move-end-of-line)

(register-command 'welcome)
(add-hook "window-resize-hook" 'welcome-on-resize)
(add-option-watcher "show-welcome-screen" welcome-on-option-change)
(add-option-watcher "startup-buffer"      welcome-on-option-change)

;; Open the welcome screen (when `show-welcome-screen` is on, the default) or
;; the configured `startup-buffer` ("empty" by default, or "terminal" / "prose"
;; / "scratch") after init and desktop restore complete. Runs lazily from
;; `after-init-hook` (after `session-startup`) so CLI file launches, `--attach`,
;; restored desktop sessions, and any buffer opened by the user's `init.scm`
;; never replace the user's active buffer.
(define (startup-open-initial-buffer)
  (when (and (null? (session-launch-files))
             (not (multiplexer-attach-launch?))
             (not (desktop-restored?))
             (equal? (current-buffer) "*scratch*"))
    (if (get-option "show-welcome-screen")
        (welcome)
        (let ((choice (welcome-normalize-startup-buffer (get-option "startup-buffer"))))
          (cond
            ((equal? choice "terminal") (term))
            ((equal? choice "scratch")  #f)
            ((equal? choice "prose")    (new-prose-buffer))
            (else                       (new-empty-buffer)))))))

(add-hook "after-init-hook" 'startup-open-initial-buffer)
