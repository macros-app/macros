;; requires: core titlebar-menu

;; Buffer list title-bar menu — the built-in "Buffers" dropdown in the title
;; bar, right of the traffic lights. Lists every open buffer (active first,
;; checkmarked, and shown on the trigger) and switches to the picked buffer on
;; click (or filter + Enter).
;;
;; On by default; configure visibility in init.scm with either:
;;   (set-option "buffer-dropdown" #f)    ; or #t
;;   (titlebar-menu-hide "Buffers")       ; or (titlebar-menu-show "Buffers")
;; Or toggle live with M-x buffer-dropdown-mode.

(define buffer-menu "Buffers")

;; Keep `(get-option "buffer-dropdown")` aligned when toggled via
;; `titlebar-menu-hide` / `titlebar-menu-show`.
(define (buffer-menu-on-visibility visible)
  (set-option "buffer-dropdown" visible))

;; Registered at load, before the user's init.scm and before perspectives.scm,
;; so it sits leftmost in the title bar.
(titlebar-menu-configure! buffer-menu
                          'section "Open Buffers"
                          'on-select 'buffer-menu-select
                          'on-visibility buffer-menu-on-visibility)

;; The dropdown's click callback: switch the selected window to the picked
;; buffer (deliberate switch, so perspectives and hooks follow).
(define (buffer-menu-select name)
  (switch-to-buffer name))

;; Re-expose the menu after `(set-option "buffer-dropdown" #t)` /
;; `buffer-dropdown-mode` if it had previously been hidden with
;; `(titlebar-menu-hide "Buffers")`. Uses `titlebar-menu-update!` directly so
;; it does not re-emit `set-option`.
(define (buffer-menu-show)
  (titlebar-menu-update! buffer-menu (list 'hidden #f)))

;; Publish every open buffer to the title-bar dropdown, marking the active one.
;; `(buffer-names)` always puts the active buffer first, so `(car names)` is a
;; safe fallback before the first snapshot publish at startup.
(define (buffer-menu-sync)
  (let* ((names (buffer-names))
         (cur (current-buffer))
         (active (if (and (not (equal? cur "")) (member cur names))
                     cur
                     (if (null? names) "" (car names)))))
    (titlebar-menu-set!
      buffer-menu
      (map (lambda (name) (cons name "")) names)
      active)))

(add-hook "buffer-list-update-hook" "buffer-menu-sync")
(add-hook "after-init-hook" "buffer-menu-sync")
(buffer-menu-sync)
