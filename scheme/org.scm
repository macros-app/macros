;; requires: core folding bookmarks narrow org-core org-babel org-export org-agenda
;; Org-mode entry point, C-c C-c dispatcher, and keymaps.

;; ===========================================================================
;; C-c C-c dispatcher (context-sensitive, like Org's)
;; ===========================================================================
(define (org-ctrl-c-ctrl-c)
  (let* ((L (buffer-line)) (line (org--line-text L)))
    (cond ((org--src-block-bounds L) (org-babel-execute))
          ((or (org--table-line? line) (org--tblfm-line? line)) (org-table-recalculate))
          ((>= (string-match "src_[A-Za-z0-9]+(\\[[^]]*\\])?\\{" line) 0) (org-babel-execute-inline))
          ((org--heading-level line) (org-set-tags))
          ((org-toggle-checkbox) #t)
          (else (message "C-c C-c: nothing to do here")))))

;; Flip leading-star hiding for the session and repaint.
(define-command (org-toggle-leading-stars)
  (set! *org-hide-leading-stars* (not *org-hide-leading-stars*))
  (org--fontify)
  (message (if *org-hide-leading-stars*
               "Leading stars hidden"
               "Leading stars shown")))

;; Flip virtual indentation for the session and repaint.
(define-command (org-toggle-indent)
  (set! *org-indent* (not *org-indent*))
  (org--fontify)
  (message (if *org-indent* "Org indent on" "Org indent off")))


;; ===========================================================================
;; Turn the active buffer into an Org buffer (M-x org-mode, or auto for .org).
(define (org--activate)
  (set-major-mode "org-mode")
  (buffer-local-set "org-active" "t")
  ;; Use Org's outline folding (headlines) for this buffer's chevrons rather
  ;; than the generic indentation folder.
  (buffer-local-set "fold-style" "org")
  (org--fontify)
  ;; Fold chevrons walk every heading (another whole-buffer pass); skip on
  ;; oversized files, same threshold as fontify so neither hangs the engine.
  (when (org--fontify-ok?) (org--refresh-fold-markers)))

(define-command (org-mode)
  (org--activate)
  (message "Org mode"))

;; .org files: activate on open. (set-major-mode installs the org-mode keymap.)
(define (org--maybe-activate)
  (when (and (ends-with? (org--file-or-name) ".org")
             (not (equal? (buffer-local-get "org-active") "t")))
    (org--activate)))
(add-hook "find-file-hook" "org--maybe-activate")
;; Buffers restored by desktop-save are visited in the background without
;; find-file-hook, so also activate when one first becomes current (a no-op
;; for a buffer that is already active).
(add-hook "buffer-switch-hook" "org--maybe-activate")
(add-hook "after-change-functions" "org--fontify-schedule")

;; ===========================================================================
;; Keymap + M-x
;; ===========================================================================
;; TAB / S-TAB / RET / M-arrows are context-sensitive: in a table they edit it,
;; otherwise they fall back to heading folding / structure editing (like Org).
(define-key "org-mode" "tab" 'org-tab)
(define-key "org-mode" "shift-tab" 'org-shift-tab)
(define-key "org-mode" "enter" 'org-return)
(define-key "org-mode" "ctrl-k" 'org-kill-line)
(define-key "org-mode" "ctrl-c ctrl-t" 'org-todo)
(define-key "org-mode" "ctrl-c ctrl-n" 'org-next-visible-heading)
(define-key "org-mode" "ctrl-c ctrl-p" 'org-previous-visible-heading)
(define-key "org-mode" "ctrl-c ctrl-c" 'org-ctrl-c-ctrl-c)
(define-key "org-mode" "ctrl-c ctrl-q" 'org-set-tags)
(define-key "org-mode" "ctrl-c ," 'org-set-priority)
(define-key "org-mode" "alt-enter" 'org-meta-return)
(define-key "org-mode" "alt-left" 'org-meta-left)
(define-key "org-mode" "alt-right" 'org-meta-right)
(define-key "org-mode" "alt-up" 'org-meta-up)
(define-key "org-mode" "alt-down" 'org-meta-down)
;; Table structure: insert/delete column (M-S-←/→) and row (M-S-↓/↑).
(define-key "org-mode" "alt-shift-right" 'org-table-insert-column)
(define-key "org-mode" "alt-shift-left" 'org-table-delete-column)
(define-key "org-mode" "alt-shift-down" 'org-table-insert-row)
(define-key "org-mode" "alt-shift-up" 'org-table-delete-row)
;; Export dispatcher prefix C-c C-e: h html, m markdown, l latex, a ascii.
(define-key "org-mode" "ctrl-c ctrl-e h" 'org-export-html)
(define-key "org-mode" "ctrl-c ctrl-e m" 'org-export-markdown)
(define-key "org-mode" "ctrl-c ctrl-e l" 'org-export-latex)
(define-key "org-mode" "ctrl-c ctrl-e a" 'org-export-ascii)
(define-key "org-mode" "ctrl-c a" 'org-agenda)
(define-key "org-mode" "ctrl-c shift-a" 'org-agenda-dispatch)
(define-key "org-mode" "ctrl-c t" 'org-todo-list)
(define-key "org-mode" "ctrl-c c" 'org-capture)
;; Scheduling / properties / links / footnotes.
(define-key "org-mode" "ctrl-c ctrl-s" 'org-schedule)
(define-key "org-mode" "ctrl-c ctrl-d" 'org-deadline)
(define-key "org-mode" "ctrl-c ." 'org-time-stamp)
(define-key "org-mode" "ctrl-c ctrl-w" 'org-refile)
(define-key "org-mode" "ctrl-c \\" 'org-tags-view)
(define-key "org-mode" "ctrl-c ctrl-l" 'org-insert-link)
(define-key "org-mode" "ctrl-c l" 'org-store-link)
;; Clocking / properties / archive / columns / footnote / inline images / latex
;; live under the C-c C-x prefix.
(define-key "org-mode" "ctrl-x n s" 'org-narrow-to-subtree)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-i" 'org-clock-in)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-o" 'org-clock-out)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-x" 'org-clock-cancel)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-r" 'org-clock-report)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-a" 'org-archive-subtree)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-c" 'org-columns)
(define-key "org-mode" "ctrl-c ctrl-x p" 'org-set-property)
(define-key "org-mode" "ctrl-c ctrl-x f" 'org-footnote-new)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-v" 'org-toggle-inline-images)
(define-key "org-mode" "ctrl-c ctrl-x ctrl-l" 'org-toggle-latex-preview)

;; Agenda / capture / store-link are useful from any buffer too.
(define-key "fundamental" "ctrl-c a" 'org-agenda)
(define-key "fundamental" "ctrl-c c" 'org-capture)
(define-key "fundamental" "ctrl-c l" 'org-store-link)

;; *Org Agenda* buffer.
(define-list-mode-keys "org-agenda-mode" 'org-agenda-visit)
(define-key "org-agenda-mode" "g" 'org-agenda-redo)


;; *Org Columns* buffer.
(define-key "org-columns-mode" "q" 'kill-buffer)
(set-option "line-numbers:org-columns-mode" "false")

;; *scratch* defaults to Org mode (Emacs `initial-major-mode`). At startup the
;; active buffer is *scratch* (this file evals before welcome.scm), so switch it
;; to org-mode here — the same steps org--maybe-activate runs for .org files,
;; minus the find-file message. The mode sticks to the buffer, so dismissing the
;; splash with `q` lands you in an Org *scratch* buffer.
(when (equal? (current-buffer) "*scratch*")
  (set-major-mode "org-mode")
  (buffer-local-set "org-active" "t")
  (buffer-local-set "fold-style" "org")
  (org--fontify))
