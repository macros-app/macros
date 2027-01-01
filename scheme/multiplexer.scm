;; requires: core fundamental helm

;; Buffer Multiplexer (*multiplexer*) — Magit-style dashboard for sharing this Macros
;; session over HTTPS (Tailscale device via browser login or Local HTTPS),
;; pairing other Macros instances with a 5-minute code + crisp inline PNG QR
;; code, managing access control & connected clients, and connecting to remote
;; hosts whose buffers appear as `host:name` in `list-buffers` and `ibuffer`.

;; --- helpers ----------------------------------------------------------------

(define (multiplexer--get alist key default)
  (let loop ((xs alist))
    (cond ((null? xs) default)
          ((equal? (car (car xs)) key) (car (cdr (car xs))))
          (else (loop (cdr xs))))))

(define (multiplexer--short-fp fp)
  (let ((n (string-length fp)))
    (if (> n 16)
        (string-append (substring fp 0 8) "…" (substring fp (- n 8) n))
        fp)))

;; Line -> action metadata recorded on each render so RET / K / d / D act on
;; the row under point (client row, saved-host row, or connected-host row).
(define *multiplexer-line-actions* '())

(define (multiplexer--record-action! line tag payload)
  (set! *multiplexer-line-actions* (cons (list line tag payload) *multiplexer-line-actions*)))

(define (multiplexer--action-at-line line)
  (if (not (equal? (current-buffer) "*multiplexer*"))
      #f
      (let loop ((xs *multiplexer-line-actions*))
        (cond ((null? xs) #f)
              ((equal? (car (car xs)) line) (car xs))
              (else (loop (cdr xs)))))))

;; --- *multiplexer* dashboard renderer -----------------------------------------------

(define (multiplexer--render-header add-line active listening focused-host)
  (add-line "Macros Buffer Multiplexer" "magit-section-heading")
  (add-line
    (cond
      (listening
       "  [p] pair (QR)   [a] attach   [f] focus   [x] stop   [c] menu   [g] refresh   [q] quit")
      (active
       "  [a] attach   [f] focus   [x] stop   [c] menu   [g] refresh   [q] quit")
      (else
       "  [s] start hosting   [t] switch transport   [a] attach   [f] focus   [c] menu   [g] refresh   [q] quit"))
    "comment")
  (when (not (equal? focused-host ""))
    (add-line (string-append "  Remote-Focused Mode: " focused-host
                             "  (C-x b / C-x C-f / ibuffer scoped to " focused-host
                             " — press [f] to exit to hybrid)")
              "magit-label-new"))
  (add-line "" #f))

(define (multiplexer--render-host add-line active state transport is-tailscale
                                  host-name url auth-url tailnet-ip fqdn fp)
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
     (add-line "  Note:        Approve in your browser; *multiplexer* is waiting and will continue automatically." "comment")
     (add-line "  Actions:     [o] open approval URL   [x] cancel" "comment"))
    ((equal? state "needs-https")
     (add-line "  Status:      Enable HTTPS Certificates in Tailscale Admin Console" "diagnostic-warning")
     (add-line (string-append "  Admin URL:   " auth-url) "magit-branch")
     (add-line "  Actions:     [o] open Admin DNS settings   [x] stop" "comment"))
    ((or (equal? state "provisioning") (equal? state "starting"))
     (add-line "  Status:      Provisioning HTTPS certificate (waiting for Let's Encrypt DNS-01…)" "diagnostic-warning")
     (when (not (equal? fqdn ""))
       (add-line (string-append "  FQDN:        " fqdn) #f))
     (add-line "  Note:        First-time cert setup takes ~30–60s; *multiplexer* is waiting and will go live automatically." "comment")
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
       (add-line (string-append "  Fingerprint: " (multiplexer--short-fp fp)) "comment"))
     (add-line "  Actions:     [p] pair (QR)   [x] stop hosting" "comment")))
  (add-line "" #f))

;; Render the Pairing section and return the line index for the inline QR image, or #f.
(define (multiplexer--render-pairing add-line pair-code pair-uri pair-ttl)
  (add-line "Pairing" "magit-section-heading")
  (let ((qr-line
         (if (not (equal? pair-code ""))
             (begin
               (add-line (string-append "  Code:        " pair-code
                                        "  (single-use, expires in " (int->string pair-ttl) "s)")
                         "magit-label-new")
               (add-line (string-append "  URI:         " pair-uri) "magit-branch")
               (add-line "  QR Code:     [y] copy URI   [r] revoke" "comment"))
             (begin
               (add-line "  Press [p] to generate a 5-min pairing code + QR (auto-copies URI)." "comment")
               #f))))
    (add-line "" #f)
    qr-line))

(define (multiplexer--render-access add-line is-tailscale auth-policy owner-login allowlist shared-n excl-n)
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
  (add-line "" #f))

(define (multiplexer--render-clients add-line clients)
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
            (multiplexer--record-action! row 'client cid)))
        clients))
  (add-line "" #f))

(define (multiplexer--render-paired-devices add-line paired-devices)
  (add-line (string-append "Paired Devices (" (int->string (length paired-devices)) ")")
            "magit-section-heading")
  (if (null? paired-devices)
      (add-line "  (none)" "comment")
      (for-each
        (lambda (dev)
          (let* ((did (nth dev 0))
                 (dname (nth dev 1))
                 (dacc (nth dev 2))
                 (short-id (if (> (string-length did) 8) (substring did 0 8) did))
                 (row (add-line (string-append "  " dname "  [" dacc "]  id:" short-id "   [R] revoke")
                                #f)))
            (multiplexer--record-action! row 'paired-token did)))
        paired-devices))
  (add-line "" #f))

(define (multiplexer--render-remote-hosts add-line connected saved focused-host)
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
        (multiplexer--record-action! row 'connected alias)))
    connected)
  (for-each
    (lambda (h)
      (let* ((alias (nth h 0))
             (hurl (nth h 1))
             (already (any? (lambda (c) (equal? (nth c 0) alias)) connected)))
        (when (not already)
          (let ((row (add-line (string-append "    " alias "  " hurl "  (saved — [RET] connect, [D] forget)")
                               "comment")))
            (multiplexer--record-action! row 'saved h)))))
    saved)
  (when (and (null? connected) (null? saved))
    (add-line "  No remote hosts yet. Press [a] to paste a macros+pair:// URI or host URL." "comment")))

(define (multiplexer--render quiet?)
  (let* ((st (multiplexer-host-status))
         (cfg (multiplexer-config))
         (connected (multiplexer-connected-hosts))
         (saved (multiplexer-saved-hosts))
         (focused-host (multiplexer-focused-host))
         (active (multiplexer--get st "active" #f))
         (raw-host-name (multiplexer--get st "host-name" ""))
         (host-name (if (equal? raw-host-name "")
                        (multiplexer--get cfg "device-name" "")
                        raw-host-name))
         (transport (if active (multiplexer--get st "transport" "local-https")
                        (multiplexer--get cfg "transport" "tailscale")))
         (is-tailscale (equal? transport "tailscale"))
         (state (multiplexer--get st "state" "stopped"))
         (listening (and active (equal? state "listening")))
         (paired-devices (multiplexer--get st "paired-devices" '()))
         (pair-qr (multiplexer--get st "pairing-qr-path" ""))
         (lines '())
         (line-count 0)
         (faces '())
         (qr-line #f))

    (set! *multiplexer-line-actions* '())

    (define (add-line text face)
      (let ((idx line-count))
        (set! lines (cons text lines))
        (set! line-count (+ line-count 1))
        (when face
          (set! faces (cons (list idx face) faces)))
        idx))

    (multiplexer--render-header add-line active listening focused-host)
    (multiplexer--render-host
      add-line active state transport is-tailscale host-name
      (multiplexer--get st "url" "")
      (multiplexer--get st "auth-url" "")
      (multiplexer--get st "tailnet-ip" "")
      (multiplexer--get st "fqdn" "")
      (multiplexer--get st "fingerprint" ""))

    (when active
      (when listening
        (set! qr-line
              (multiplexer--render-pairing
                add-line
                (multiplexer--get st "pairing-code" "")
                (multiplexer--get st "pairing-uri" "")
                (multiplexer--get st "pairing-ttl" 0))))
      (multiplexer--render-access
        add-line is-tailscale
        (multiplexer--get cfg "auth-policy" "owner-only")
        (multiplexer--get st "owner-login" "")
        (multiplexer--get cfg "allowlist" "")
        (multiplexer--get st "shared-count" 0)
        (multiplexer--get st "excluded-count" 0))
      (when listening
        (multiplexer--render-clients add-line (multiplexer--get st "clients" '()))))

    (when (or active (not (null? paired-devices)))
      (multiplexer--render-paired-devices add-line paired-devices))

    (multiplexer--render-remote-hosts add-line connected saved focused-host)

    ;; Render into *multiplexer* (clears stale inline images) and attach crisp PNG QR if active.
    (let ((text (string-join (reverse lines) "\n"))
          (face-list (reverse faces)))
      (if quiet?
          (render-buffer-quiet "*multiplexer*" "multiplexer-mode" text face-list)
          (render-buffer "*multiplexer*" "multiplexer-mode" text face-list))
      (when (and qr-line (not (equal? pair-qr "")))
        (set-line-image qr-line pair-qr 220)))))

;; --- Commands & interactive actions -----------------------------------------

(define-command (multiplexer)
  (multiplexer--render #f))

(define (multiplexer-refresh)
  (multiplexer--render #f))

;; Called asynchronously by Rust whenever host/client/pairing state changes.
(define (multiplexer-refresh-if-open)
  (when (buffer-live? "*multiplexer*")
    (multiplexer--render (not (equal? (current-buffer) "*multiplexer*")))))

(define-command (multiplexer-start)
  (let* ((cfg (multiplexer-config))
         (tr (multiplexer--get cfg "transport" "tailscale")))
    (multiplexer-host-start tr)))

(define-command (multiplexer-stop)
  (multiplexer-host-stop))

(define-command (multiplexer-toggle-transport)
  (let* ((cfg (multiplexer-config))
         (cur (multiplexer--get cfg "transport" "tailscale"))
         (next (if (equal? cur "tailscale") "local-https" "tailscale")))
    (multiplexer-set-config "transport" next)
    (message (string-append "multiplexer transport set to " next " (press [s] to start)"))))

(define-command (multiplexer-open-auth-url)
  (let* ((st (multiplexer-host-status))
         (url (multiplexer--get st "auth-url" "")))
    (if (equal? url "")
        (message "No pending Tailscale login or admin URL")
        (begin
          (open-url url)
          (message (string-append "Opened " url))))))

(define-command (multiplexer-pair-create)
  (multiplexer-host-create-pairing))

(define-command (multiplexer-pair-revoke)
  (multiplexer-host-revoke-pairing))

(define-command (multiplexer-pair-copy)
  (let* ((st (multiplexer-host-status))
         (uri (multiplexer--get st "pairing-uri" "")))
    (if (equal? uri "")
        (message "No active pairing URI (press [p] to generate one)")
        (begin
          (clipboard-set uri)
          (message "Copied pairing URI to clipboard")))))

(define (multiplexer--attach-callback input)
  (let ((trimmed (trim input)))
    (when (not (equal? trimmed ""))
      (if (starts-with? trimmed "macros+pair://")
          (multiplexer-pair trimmed #f)
          (read-passwd "Bearer token (leave empty for Tailnet auth): "
                       (lambda (tok)
                         (let ((token (trim tok)))
                           (multiplexer-connect "" trimmed
                                        (if (equal? token "") #f token)
                                        #f))))))))

(define-command (multiplexer-attach)
  (read-string "Multiplexer host URL or macros+pair:// URI: " 'multiplexer--attach-callback))

(define-command (multiplexer-cycle-policy)
  (let* ((cfg (multiplexer-config))
         (cur (multiplexer--get cfg "auth-policy" "owner-only"))
         (next (cond ((equal? cur "owner-only") "tailnet-allowlist")
                     ((equal? cur "tailnet-allowlist") "token")
                     (else "owner-only"))))
    (multiplexer-host-set-auth-policy next)))

(define (multiplexer--allowlist-callback csv)
  (multiplexer-host-set-allowlist (trim csv)))

(define-command (multiplexer-edit-allowlist)
  (read-string "Allowlist CSV (user@ex.com,peer@ex.com:ro): " 'multiplexer--allowlist-callback))

(define (multiplexer--share-buffer-callback name)
  (when (not (equal? name ""))
    (multiplexer-host-set-buffer-shared name #t)))

(define-command (multiplexer-share-buffer)
  (helm (helm-local-buffer-sources
          (list (list "Share buffer" 'multiplexer--share-buffer-callback)))))

(define (multiplexer--hide-buffer-callback name)
  (when (not (equal? name ""))
    (multiplexer-host-set-buffer-shared name #f)))

(define-command (multiplexer-hide-buffer)
  (helm (helm-local-buffer-sources
          (list (list "Hide buffer from multiplexer" 'multiplexer--hide-buffer-callback)))))

;; Remote prompt callback used by Rust when a remote Special buffer opens a prompt.
(define (multiplexer--prompt-answer val)
  (multiplexer-prompt-answer val))

;; Row-aware actions in *multiplexer*
(define (multiplexer-ret)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (cond
      ((not act) (multiplexer-refresh))
      ((equal? (nth act 1) 'connected)
       ;; Open Helm buffer picker scoped to this host's remote buffers!
       (helm-remote-buffers-for (nth act 2)))
      ((equal? (nth act 1) 'saved)
       (let* ((h (nth act 2))
              (alias (nth h 0))
              (url (nth h 1))
              (fp (nth h 2)))
         (multiplexer-connect alias url #f fp)))
      (else (multiplexer-refresh)))))

;; Remote-focused mode toggle commands (usable from *multiplexer* or via M-x anywhere).
(define (multiplexer--focus-pick-callback alias)
  (when (not (equal? alias ""))
    (multiplexer-focus-host alias)))

(define-command (multiplexer-toggle-focus)
  (let ((cur (multiplexer-focused-host)))
    (if (not (equal? cur ""))
        (multiplexer-focus-host "")
        (let* ((buf-host (multiplexer-remote-buffer-host (current-buffer)))
               (hosts (multiplexer-connected-hosts))
               (buf-host-live (and (not (equal? buf-host ""))
                                   (any? (lambda (h) (equal? (nth h 0) buf-host)) hosts))))
          (cond
            (buf-host-live (multiplexer-focus-host buf-host))
            ((null? hosts) (message "No connected remote hosts to focus (press [a] in *multiplexer* to attach)"))
            ((null? (cdr hosts)) (multiplexer-focus-host (nth (car hosts) 0)))
            (else (helm (list (list "Focus remote host"
                                    (map (lambda (h) (nth h 0)) hosts)
                                    'multiplexer--focus-pick-callback)))))))))

(define-command (multiplexer-unfocus)
  (multiplexer-focus-host ""))

(define (multiplexer-focus-at-point)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'connected))
        (let ((alias (nth act 2)))
          (if (equal? alias (multiplexer-focused-host))
              (multiplexer-focus-host "")
              (multiplexer-focus-host alias)))
        (multiplexer-toggle-focus))))

(define (multiplexer-kick-at-point)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'client))
        (multiplexer-host-kick-client (nth act 2))
        (message "Move point to a connected client line to kick"))))

(define (multiplexer-revoke-token-at-point)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'paired-token))
        (multiplexer-host-revoke-token (nth act 2))
        (message "Move point to a paired device line to revoke"))))

(define (multiplexer-disconnect-at-point)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (if (and act (equal? (nth act 1) 'connected))
        (multiplexer-disconnect (nth act 2))
        (message "Move point to a connected host line to disconnect"))))

(define (multiplexer-forget-at-point)
  (let ((act (multiplexer--action-at-line (buffer-line))))
    (cond
      ((and act (equal? (nth act 1) 'saved))
       (multiplexer-remove-saved-host (nth (nth act 2) 0)))
      ((and act (equal? (nth act 1) 'connected))
       (multiplexer-disconnect (nth act 2))
       (multiplexer-remove-saved-host (nth act 2)))
      (else (message "Move point to a host line to forget")))))

;; Open a new terminal on the remote host at point (in *multiplexer*), or on
;; the focused / active remote host when invoked via M-x multiplexer-term.
(define-command (multiplexer-term)
  (let* ((act (if (equal? (current-buffer) "*multiplexer*")
                  (multiplexer--action-at-line (buffer-line))
                  #f))
         (alias (if (and act (equal? (nth act 1) 'connected))
                    (nth act 2)
                    "")))
    (multiplexer-spawn-terminal alias "")))

;; Magit-style transient dispatch menu (c or ?)
(define-command (multiplexer-dispatch)
  (transient "Multiplexer"
    (list
      (list "Host"
            (list "s" "Start / Setup"      'multiplexer-start)
            (list "x" "Stop hosting"       'multiplexer-stop)
            (list "t" "Toggle transport"   'multiplexer-toggle-transport)
            (list "o" "Open login URL"     'multiplexer-open-auth-url))
      (list "Pairing"
            (list "p" "Pair (code + QR)"   'multiplexer-pair-create)
            (list "y" "Copy pair URI"      'multiplexer-pair-copy)
            (list "r" "Revoke code"        'multiplexer-pair-revoke)
            (list "a" "Attach / Pair host" 'multiplexer-attach)
            (list "f" "Toggle remote focus" 'multiplexer-toggle-focus)
            (list "shift-t" "New remote terminal" 'multiplexer-term))
      (list "Access"
            (list "shift-a" "Cycle policy" 'multiplexer-cycle-policy)
            (list "shift-l" "Allowlist"    'multiplexer-edit-allowlist)
            (list "shift-s" "Share buffer" 'multiplexer-share-buffer)
            (list "shift-h" "Hide buffer"  'multiplexer-hide-buffer)
            (list "shift-k" "Kick client"  'multiplexer-kick-at-point)
            (list "shift-r" "Revoke device" 'multiplexer-revoke-token-at-point)))))

;; Disable gutter line numbers in *multiplexer* (consistent with other special modes).
(set-option "line-numbers:multiplexer-mode" "false")

;; Keybindings in *multiplexer*
;; Note: `j`/`k` and `n` stay free for cursor motion (matching `*evil-collection-modes*`),
;; while destructive client kick lives on `K` (`shift-k`).
(define-key "multiplexer-mode" "g"       'multiplexer-refresh)
(define-key "multiplexer-mode" "q"       'kill-buffer)
(define-key "multiplexer-mode" "s"       'multiplexer-start)
(define-key "multiplexer-mode" "x"       'multiplexer-stop)
(define-key "multiplexer-mode" "t"       'multiplexer-toggle-transport)
(define-key "multiplexer-mode" "o"       'multiplexer-open-auth-url)
(define-key "multiplexer-mode" "p"       'multiplexer-pair-create)
(define-key "multiplexer-mode" "y"       'multiplexer-pair-copy)
(define-key "multiplexer-mode" "r"       'multiplexer-pair-revoke)
(define-key "multiplexer-mode" "a"       'multiplexer-attach)
(define-key "multiplexer-mode" "shift-a" 'multiplexer-cycle-policy)
(define-key "multiplexer-mode" "shift-l" 'multiplexer-edit-allowlist)
(define-key "multiplexer-mode" "shift-s" 'multiplexer-share-buffer)
(define-key "multiplexer-mode" "shift-h" 'multiplexer-hide-buffer)
(define-key "multiplexer-mode" "shift-k" 'multiplexer-kick-at-point)
(define-key "multiplexer-mode" "shift-r" 'multiplexer-revoke-token-at-point)
(define-key "multiplexer-mode" "d"       'multiplexer-disconnect-at-point)
(define-key "multiplexer-mode" "shift-d" 'multiplexer-forget-at-point)
(define-key "multiplexer-mode" "f"       'multiplexer-focus-at-point)
(define-key "multiplexer-mode" "shift-t" 'multiplexer-term)
(define-key "multiplexer-mode" "c"       'multiplexer-dispatch)
(define-key "multiplexer-mode" "?"       'multiplexer-dispatch)
(define-key "multiplexer-mode" "enter"   'multiplexer-ret)
(define-key "multiplexer-mode" "n"       'next-line)
(define-key "multiplexer-mode" "j"       'next-line)
(define-key "multiplexer-mode" "k"       'previous-line)
