;; requires: core fundamental helm

;; Buffer Multiplexer (*mux*) — Magit-style dashboard for sharing this Macros
;; session over HTTPS (Tailscale device via browser login or Local HTTPS),
;; pairing other Macros instances with a 5-minute code + crisp inline PNG QR
;; code, managing access control & connected clients, and connecting to remote
;; hosts whose buffers appear as `host:name` in `list-buffers` and `ibuffer`.

;; --- helpers ----------------------------------------------------------------

(define (mux--get alist key default)
  (let loop ((xs alist))
    (cond ((null? xs) default)
          ((equal? (car (car xs)) key) (car (cdr (car xs))))
          (else (loop (cdr xs))))))

(define (mux--short-fp fp)
  (let ((n (string-length fp)))
    (if (> n 16)
        (string-append (substring fp 0 8) "…" (substring fp (- n 8) n))
        fp)))

;; Line -> action metadata recorded on each render so RET / K / d / D act on
;; the row under point (client row, saved-host row, or connected-host row).
(define *mux-line-actions* '())

(define (mux--record-action! line tag payload)
  (set! *mux-line-actions* (cons (list line tag payload) *mux-line-actions*)))

(define (mux--action-at-line line)
  (if (not (equal? (current-buffer) "*mux*"))
      #f
      (let loop ((xs *mux-line-actions*))
        (cond ((null? xs) #f)
              ((equal? (car (car xs)) line) (car xs))
              (else (loop (cdr xs)))))))

;; --- *mux* dashboard renderer -----------------------------------------------

(define (mux--render quiet?)
  (let* ((st (mux-host-status))
         (cfg (mux-config))
         (connected (mux-connected-hosts))
         (saved (mux-saved-hosts))
         (focused-host (mux-focused-host))
         (active (mux--get st "active" #f))
         (raw-host-name (mux--get st "host-name" ""))
         (host-name (if (equal? raw-host-name "")
                        (mux--get cfg "device-name" "")
                        raw-host-name))
         (transport (if active (mux--get st "transport" "local-https")
                        (mux--get cfg "transport" "tailscale")))
         (is-tailscale (equal? transport "tailscale"))
         (state (mux--get st "state" "stopped"))
         (url (mux--get st "url" ""))
         (auth-url (mux--get st "auth-url" ""))
         (tailnet-ip (mux--get st "tailnet-ip" ""))
         (fqdn (mux--get st "fqdn" ""))
         (fp (mux--get st "fingerprint" ""))
         (owner-login (mux--get st "owner-login" ""))
         (listening (and active (equal? state "listening")))
         (clients (mux--get st "clients" '()))
         (pair-code (mux--get st "pairing-code" ""))
         (pair-uri (mux--get st "pairing-uri" ""))
         (pair-qr (mux--get st "pairing-qr-path" ""))
         (pair-ttl (mux--get st "pairing-ttl" 0))
         (shared-n (mux--get st "shared-count" 0))
         (excl-n (mux--get st "excluded-count" 0))
         (auth-policy (mux--get cfg "auth-policy" "owner-only"))
         (allowlist (mux--get cfg "allowlist" ""))
         (lines '())
         (faces '())
         (qr-line #f))

    (set! *mux-line-actions* '())

    (define (add-line text face)
      (let ((idx (length lines)))
        (set! lines (append lines (list text)))
        (when face
          (set! faces (append faces (list (list idx face)))))
        idx))

    ;; Header
    (add-line "Macros Buffer Multiplexer" "magit-section-heading")
    (add-line
      (cond
        (listening
         "  [p] pair (QR)   [a] attach   [f] focus   [x] stop   [c] menu   [g] refresh   [q] quit")
        (active
         "  [a] attach   [f] focus   [x] stop   [c] menu   [g] refresh   [q] quit")
        (else
         "  [s] start hosting   [t] switch transport   [a] attach   [f] focus   [c] menu   [q] quit"))
      "comment")
    (when (not (equal? focused-host ""))
      (add-line (string-append "  Remote-Focused Mode: " focused-host
                               "  (C-x b / C-x C-f / ibuffer scoped to " focused-host
                               " — press [f] to exit to hybrid)")
                "magit-label-new"))
    (add-line "" #f)

    ;; Section 1: This Session (Host)
    (add-line "This Session (Host)" "magit-section-heading")
    (cond
      ((not active)
       (add-line (string-append "  Status:      Stopped") "comment")
       (add-line (string-append "  Transport:   "
                                (if is-tailscale
                                    "tailscale  (browser login + automatic HTTPS)"
                                    "local-https  (self-signed TLS + pairing code)"))
                 #f)
       (when (not (equal? host-name ""))
         (add-line (string-append "  Device:      " host-name) #f))
       (add-line "  Actions:     [s] start hosting   [t] switch transport" "comment"))
      ((equal? state "connecting")
       (add-line "  Status:      Connecting to Tailscale… (waiting for control plane)" "diagnostic-warning")
       (add-line "  Actions:     [x] cancel" "comment"))
      ((equal? state "needs-auth")
       (add-line "  Status:      Waiting for Tailscale browser approval…" "diagnostic-warning")
       (add-line (string-append "  Approve:     " auth-url) "magit-branch")
       (add-line "  Note:        Approve in your browser; *mux* is waiting and will continue automatically." "comment")
       (add-line "  Actions:     [o] open approval URL   [x] cancel" "comment"))
      ((equal? state "needs-https")
       (add-line "  Status:      Enable HTTPS Certificates in Tailscale Admin Console" "diagnostic-warning")
       (add-line (string-append "  Admin URL:   " auth-url) "magit-branch")
       (add-line "  Actions:     [o] open Admin DNS settings   [x] stop" "comment"))
      ((or (equal? state "provisioning") (equal? state "starting"))
       (add-line "  Status:      Provisioning HTTPS certificate (waiting for Let's Encrypt DNS-01…)" "diagnostic-warning")
       (when (not (equal? fqdn ""))
         (add-line (string-append "  FQDN:        " fqdn) #f))
       (add-line "  Note:        First-time cert setup takes ~30–60s; *mux* is waiting and will go live automatically." "comment")
       (add-line "  Actions:     [x] cancel" "comment"))
      ((equal? state "error")
       (add-line (string-append "  Status:      Error: " url) "diagnostic-error")
       (add-line "  Actions:     [s] retry   [t] switch transport   [x] stop" "comment"))
      (else
       (add-line (string-append "  Status:      Listening  (" transport ")") "magit-label-new")
       (when (not (equal? host-name ""))
         (add-line (string-append "  Device:      " host-name) #f))
       (when (and is-tailscale (not (equal? fqdn "")))
         (add-line (string-append "  FQDN:        " fqdn) #f))
       (when (and is-tailscale (not (equal? tailnet-ip "")))
         (add-line (string-append "  Tailnet IP:  " tailnet-ip) #f))
       (add-line (string-append "  Endpoint:    " url) "magit-branch")
       (when (and (not is-tailscale) (not (equal? fp "")))
         (add-line (string-append "  Fingerprint: " (mux--short-fp fp)) "comment"))
       (add-line "  Actions:     [p] pair (QR)   [x] stop hosting" "comment")))
    (add-line "" #f)

    ;; Host-only sections (Pairing & Connected Clients while listening; Access &
    ;; Sharing whenever hosting is active) so idle/waiting screens stay clean.
    (when active
      (when listening
        ;; Section 2: Pairing (5-min single-use code + crisp inline PNG QR)
        (add-line "Pairing" "magit-section-heading")
        (if (not (equal? pair-code ""))
            (begin
              (add-line (string-append "  Code:        " pair-code
                                       "  (single-use, expires in " (int->string pair-ttl) "s)")
                        "magit-label-new")
              (add-line (string-append "  URI:         " pair-uri) "magit-branch")
              (set! qr-line (add-line "  QR Code:     [y] copy URI   [r] revoke" "comment")))
            (add-line "  Press [p] to generate a 5-min pairing code + QR (auto-copies URI)." "comment"))
        (add-line "" #f))

      ;; Section 3: Access & Sharing
      (add-line "Access & Sharing" "magit-section-heading")
      (if is-tailscale
          (begin
            (add-line (string-append "  Policy:      " auth-policy
                                     (cond
                                       ((and (equal? auth-policy "owner-only")
                                             (not (equal? owner-login "")))
                                        (string-append "  (only " owner-login " — other tailnet users blocked)"))
                                       ((equal? auth-policy "owner-only")
                                        "  (only your Tailscale user — other tailnet users blocked)")
                                       (else "")))
                      #f)
            (when (not (equal? allowlist ""))
              (add-line (string-append "  Allowlist:   " allowlist) #f)))
          (add-line "  Auth:        Bearer token (granted via single-use pairing code)" #f))
      (add-line (string-append "  Buffers:     " (int->string shared-n) " shared, "
                               (int->string excl-n) " private/excluded")
                #f)
      (add-line
        (if is-tailscale
            "  Actions:     [A] cycle policy   [L] allowlist   [S] share buffer   [H] hide buffer"
            "  Actions:     [S] share buffer   [H] hide buffer")
        "comment")
      (add-line "" #f)

      (when listening
        ;; Section 4: Connected Clients
        (add-line (string-append "Connected Clients (" (int->string (length clients)) ")")
                  "magit-section-heading")
        (if (null? clients)
            (add-line "  (none)" "comment")
            (for-each
              (lambda (cl)
                (let* ((cid (nth cl 0))
                       (who (nth cl 1))
                       (dev (nth cl 2))
                       (acc (nth cl 3))
                       (row (add-line (string-append "  #" (int->string cid) "  " who
                                                     "  (" dev ")  [" acc "]   [K] kick")
                                      #f)))
                  (mux--record-action! row 'client cid)))
              clients))
        (add-line "" #f)))

    ;; Section 5: Connected & Saved Remote Hosts
    (add-line (string-append "Remote Hosts (" (int->string (length connected)) " connected, "
                             (int->string (length saved)) " saved)")
              "magit-section-heading")
    (for-each
      (lambda (h)
        (let* ((alias (nth h 0))
               (hurl (nth h 1))
               (is-up (nth h 2))
               (nbuf (nth h 4))
               (err (nth h 5))
               (is-focused (equal? alias focused-host))
               (focus-hint (if is-focused "[f] unfocus" "[f] focus"))
               (badge (if is-focused " [FOCUSED]" ""))
               (status (cond (is-up (string-append "connected, " (int->string nbuf) " buffers — [RET] buffers  " focus-hint "  [d] disconnect  [D] forget"))
                             ((equal? err "") "connecting…")
                             (else (string-append "reconnecting: " err))))
               (row (add-line (string-append "  * " alias badge "  " hurl "  (" status ")")
                              (if is-up "magit-label-new" "diagnostic-warning"))))
          (mux--record-action! row 'connected alias)))
      connected)
    (for-each
      (lambda (h)
        (let* ((alias (nth h 0))
               (hurl (nth h 1))
               (already (any? (lambda (c) (equal? (nth c 0) alias)) connected)))
          (when (not already)
            (let ((row (add-line (string-append "    " alias "  " hurl "  (saved — [RET] connect, [D] forget)")
                                 "comment")))
              (mux--record-action! row 'saved h)))))
      saved)
    (when (and (null? connected) (null? saved))
      (add-line "  No remote hosts yet. Press [a] to paste a macros+pair:// URI or host URL." "comment"))

    ;; Render into *mux* (clears stale inline images) and attach crisp PNG QR if active.
    (let ((text (string-join lines "\n")))
      (if quiet?
          (render-buffer-quiet "*mux*" "mux-mode" text faces)
          (render-buffer "*mux*" "mux-mode" text faces))
      (when (and qr-line (not (equal? pair-qr "")))
        (set-line-image qr-line pair-qr 220)))))

;; --- Commands & interactive actions -----------------------------------------

(define-command (mux)
  (mux--render #f))

(define (mux-refresh)
  (mux--render #f))

;; Called asynchronously by Rust whenever host/client/pairing state changes.
(define (mux-refresh-if-open)
  (when (buffer-live? "*mux*")
    (mux--render (not (equal? (current-buffer) "*mux*")))))

(define-command (mux-start)
  (let* ((cfg (mux-config))
         (tr (mux--get cfg "transport" "tailscale")))
    (mux-host-start tr)))

(define-command (mux-stop)
  (mux-host-stop))

(define-command (mux-toggle-transport)
  (let* ((cfg (mux-config))
         (cur (mux--get cfg "transport" "tailscale"))
         (next (if (equal? cur "tailscale") "local-https" "tailscale")))
    (mux-set-config "transport" next)
    (message (string-append "mux transport set to " next " (press [s] to start)"))))

(define-command (mux-open-auth-url)
  (let* ((st (mux-host-status))
         (url (mux--get st "auth-url" "")))
    (if (equal? url "")
        (message "No pending Tailscale login or admin URL")
        (begin
          (open-url url)
          (message (string-append "Opened " url))))))

(define-command (mux-pair-create)
  (mux-host-create-pairing))

(define-command (mux-pair-revoke)
  (mux-host-revoke-pairing))

(define-command (mux-pair-copy)
  (let* ((st (mux-host-status))
         (uri (mux--get st "pairing-uri" "")))
    (if (equal? uri "")
        (message "No active pairing URI (press [p] to generate one)")
        (begin
          (clipboard-set uri)
          (message "Copied pairing URI to clipboard")))))

(define (mux--attach-callback input)
  (let ((trimmed (trim input)))
    (when (not (equal? trimmed ""))
      (if (starts-with? trimmed "macros+pair://")
          (mux-pair trimmed #f)
          (read-passwd "Bearer token (leave empty for Tailnet auth): "
                       (lambda (tok)
                         (let ((token (trim tok)))
                           (mux-connect "" trimmed
                                        (if (equal? token "") #f token)
                                        #f))))))))

(define-command (mux-attach)
  (read-string "Mux host URL or macros+pair:// URI: " 'mux--attach-callback))

(define-command (mux-cycle-policy)
  (let* ((cfg (mux-config))
         (cur (mux--get cfg "auth-policy" "owner-only"))
         (next (cond ((equal? cur "owner-only") "tailnet-allowlist")
                     ((equal? cur "tailnet-allowlist") "token")
                     (else "owner-only"))))
    (mux-host-set-auth-policy next)))

(define (mux--allowlist-callback csv)
  (mux-host-set-allowlist (trim csv)))

(define-command (mux-edit-allowlist)
  (read-string "Allowlist CSV (user@ex.com,peer@ex.com:ro): " 'mux--allowlist-callback))

(define (mux--share-buffer-callback name)
  (when (not (equal? name ""))
    (mux-host-set-buffer-shared name #t)))

(define-command (mux-share-buffer)
  (helm (list (list "Share buffer" (buffer-names) 'mux--share-buffer-callback))))

(define (mux--hide-buffer-callback name)
  (when (not (equal? name ""))
    (mux-host-set-buffer-shared name #f)))

(define-command (mux-hide-buffer)
  (helm (list (list "Hide buffer from mux" (buffer-names) 'mux--hide-buffer-callback))))

;; Remote prompt callback used by Rust when a remote Special buffer opens a prompt.
(define (mux--prompt-answer val)
  (mux-prompt-answer val))

;; Row-aware actions in *mux*
(define (mux-ret)
  (let ((act (mux--action-at-line (buffer-line))))
    (cond
      ((not act) (mux-refresh))
      ((equal? (nth act 1) 'connected)
       ;; Open Helm buffer picker scoped to this host's remote buffers!
       (helm-remote-buffers-for (nth act 2)))
      ((equal? (nth act 1) 'saved)
       (let* ((h (nth act 2))
              (alias (nth h 0))
              (url (nth h 1))
              (fp (nth h 2)))
         (mux-connect alias url #f fp)))
      (else (mux-refresh)))))

;; Remote-focused mode toggle commands (usable from *mux* or via M-x anywhere).
(define (mux--focus-pick-callback alias)
  (when (not (equal? alias ""))
    (mux-focus-host alias)))

(define-command (mux-toggle-focus)
  (let ((cur (mux-focused-host)))
    (if (not (equal? cur ""))
        (mux-focus-host "")
        (let* ((buf-host (mux-remote-buffer-host (current-buffer)))
               (hosts (mux-connected-hosts))
               (buf-host-live (and (not (equal? buf-host ""))
                                   (any? (lambda (h) (equal? (nth h 0) buf-host)) hosts))))
          (cond
            (buf-host-live (mux-focus-host buf-host))
            ((null? hosts) (message "No connected remote hosts to focus (press [a] in *mux* to attach)"))
            ((null? (cdr hosts)) (mux-focus-host (nth (car hosts) 0)))
            (else (helm (list (list "Focus remote host"
                                    (map (lambda (h) (nth h 0)) hosts)
                                    'mux--focus-pick-callback)))))))))

(define-command (mux-unfocus)
  (mux-focus-host ""))

(define (mux-focus-at-point)
  (let ((act (mux--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'connected))
        (let ((alias (nth act 2)))
          (if (equal? alias (mux-focused-host))
              (mux-focus-host "")
              (mux-focus-host alias)))
        (mux-toggle-focus))))

(define (mux-kick-at-point)
  (let ((act (mux--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'client))
        (mux-host-kick-client (nth act 2))
        (message "Move point to a connected client line to kick"))))

(define (mux-disconnect-at-point)
  (let ((act (mux--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'connected))
        (mux-disconnect (nth act 2))
        (message "Move point to a connected host line to disconnect"))))

(define (mux-forget-at-point)
  (let ((act (mux--action-at-line (buffer-line))))
    (cond
      ((and act (equal? (nth act 1) 'saved))
       (mux-remove-saved-host (nth (nth act 2) 0)))
      ((and act (equal? (nth act 1) 'connected))
       (mux-disconnect (nth act 2))
       (mux-remove-saved-host (nth act 2)))
      (else (message "Move point to a host line to forget")))))

;; Magit-style transient dispatch menu (c or ?)
(define-command (mux-dispatch)
  (transient "Mux"
    (list
      (list "Host"
            (list "s" "Start / Setup"      'mux-start)
            (list "x" "Stop hosting"       'mux-stop)
            (list "t" "Toggle transport"   'mux-toggle-transport)
            (list "o" "Open login URL"     'mux-open-auth-url))
      (list "Pairing"
            (list "p" "Pair (code + QR)"   'mux-pair-create)
            (list "y" "Copy pair URI"      'mux-pair-copy)
            (list "r" "Revoke code"        'mux-pair-revoke)
            (list "a" "Attach / Pair host" 'mux-attach)
            (list "f" "Toggle remote focus" 'mux-toggle-focus))
      (list "Access"
            (list "shift-a" "Cycle policy" 'mux-cycle-policy)
            (list "shift-l" "Allowlist"    'mux-edit-allowlist)
            (list "shift-s" "Share buffer" 'mux-share-buffer)
            (list "shift-h" "Hide buffer"  'mux-hide-buffer)
            (list "shift-k" "Kick client"  'mux-kick-at-point)))))

;; Disable gutter line numbers in *mux* (consistent with other special modes).
(set-option "line-numbers:mux-mode" "false")

;; Keybindings in *mux*
;; Note: `j`/`k` and `n` stay free for cursor motion (matching `*evil-collection-modes*`),
;; while destructive client kick lives on `K` (`shift-k`).
(define-key "mux-mode" "g"       'mux-refresh)
(define-key "mux-mode" "q"       'kill-buffer)
(define-key "mux-mode" "s"       'mux-start)
(define-key "mux-mode" "x"       'mux-stop)
(define-key "mux-mode" "t"       'mux-toggle-transport)
(define-key "mux-mode" "o"       'mux-open-auth-url)
(define-key "mux-mode" "p"       'mux-pair-create)
(define-key "mux-mode" "y"       'mux-pair-copy)
(define-key "mux-mode" "r"       'mux-pair-revoke)
(define-key "mux-mode" "a"       'mux-attach)
(define-key "mux-mode" "shift-a" 'mux-cycle-policy)
(define-key "mux-mode" "shift-l" 'mux-edit-allowlist)
(define-key "mux-mode" "shift-s" 'mux-share-buffer)
(define-key "mux-mode" "shift-h" 'mux-hide-buffer)
(define-key "mux-mode" "shift-k" 'mux-kick-at-point)
(define-key "mux-mode" "d"       'mux-disconnect-at-point)
(define-key "mux-mode" "shift-d" 'mux-forget-at-point)
(define-key "mux-mode" "f"       'mux-focus-at-point)
(define-key "mux-mode" "c"       'mux-dispatch)
(define-key "mux-mode" "?"       'mux-dispatch)
(define-key "mux-mode" "enter"   'mux-ret)
(define-key "mux-mode" "n"       'next-line)
(define-key "mux-mode" "j"       'next-line)
(define-key "mux-mode" "k"       'previous-line)
