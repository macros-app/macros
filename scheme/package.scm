;; requires: core

;; A tiny git-based package manager. `package-install` clones a repo into
;; `(packages-directory)` (<config-dir>/packages) on first launch, optionally pins
;; it to a commit/tag, then `load`s its entry file — so a user's init.scm can pull
;; in third-party Steel extensions. Subsequent launches skip the clone and just
;; load (fast, offline). Loaded as a bundled startup script, before the user's
;; init.scm, so `package-install` is defined by the time the config runs.
;;
;; For a package you're developing locally, `package-install-local` loads it in
;; place from a working-tree directory — no clone, no copy, edits live on restart.
;;
;; Builds entirely on existing primitives: `call-process-full` (git), the file
;; predicates, and Steel's native `load`. No Rust command of its own.

;; Fetch the value following `key` in a quoted-symbol plist (the `lsp-language`
;; convention), or #f if absent. e.g. (pkg--opt '('ref "v1" 'entry "x.scm") 'ref).
(define (pkg--opt opts key) (plist-get opts key))

;; Derive a package name from its git URL: the final path segment with any
;; trailing slash and ".git" suffix removed.
;;   "https://github.com/u/macros-foo.git" -> "macros-foo"
(define (pkg--name-from-url url)
  (let* ((trimmed (if (ends-with? url "/")
                      (substring url 0 (- (string-length url) 1))
                      url))
         (base    (basename trimmed)))
    (if (ends-with? base ".git")
        (substring base 0 (- (string-length base) 4))
        base)))

;; Names of packages successfully loaded this session — the registry `'depends`
;; checks against (declaration-order dependency: a dep must have been installed
;; earlier in init.scm).
(define *packages-loaded* '())
(define (package-loaded? name) (if (member name *packages-loaded*) #t #f))

;; The directory of the package currently being loaded — bound just before its
;; entry file runs, so a multi-file package can find its own siblings (Steel's
;; `load` resolves relative paths against the process cwd, not the entry file).
;; Capture it into a package-local binding AT LOAD TIME:
;;   (define my-dir *package-directory*)
;;   (load (path-join my-dir "helper.scm"))
;; It is only meaningful while a package loads; don't read it later (e.g. inside a
;; command), where it will hold whichever package loaded last.
(define *package-directory* "")

;; Normalize a string/symbol or list of strings/symbols to a list of strings.
(define (pkg--string-list v)
  (let ((to-str (lambda (x)
                  (cond ((string? x) x)
                        ((symbol? x) (symbol->string x))
                        (else "")))))
    (cond ((not v) '())
          ((null? v) '())
          ((list? v) (filter (lambda (s) (not (equal? s ""))) (map to-str v)))
          (else
           (let ((s (to-str v)))
             (if (equal? s "") '() (list s)))))))

;; Resolve a plugin asset path: absolute paths and `~/...` expand directly;
;; relative paths resolve against `*package-directory*` when loading a plugin.
(define (pkg--resolve-asset-path path)
  (cond
    ((equal? path "") "")
    ((or (starts-with? path "/")
         (starts-with? path "~/")
         (and (> (string-length path) 1)
              (equal? (substring path 1 2) ":")))
     (expand-file-name path))
    ((not (equal? *package-directory* ""))
     (path-join *package-directory* path))
    (else (expand-file-name path))))

;; (define-icon NAME PATH 'option value …) — register a custom raster icon
;; (PNG, WebP, JPEG, or GIF) for title-bar tabs, buffer title headers, the
;; buffer switcher, and `new-buffer-menu`.
;;
;; Options (all optional, quoted symbols):
;;   'light           PATH        light-theme image variant
;;   'squircle        BOOL        apply native superellipse squircle mask (default #t)
;;   'modes           LIST        major/special mode names matched by this icon
;;   'buffers         LIST        buffer names or `*prefix-*` patterns matched
;;   'buffer-prefixes LIST        case-insensitive buffer name prefixes matched
;;   'extensions      LIST        file extensions (e.g. '("kube" "k8s.yaml")) matched
;;   'tier            SYMBOL|STR  tab visibility tier: 'primary, 'companion, or 'internal
;;
;; Relative paths resolve against `*package-directory*` while a plugin loads:
;;   (define-icon "k8s" "assets/k8s.png"
;;     'light   "assets/k8s-light.png"
;;     'modes   '("k8s-mode")
;;     'buffers '("*k8s*" "*k8s-*")
;;     'tier    'primary)
(define (define-icon name path . opts)
  (let* ((icon-name  (cond ((symbol? name) (symbol->string name))
                           ((string? name) name)
                           (else "")))
         (resolved   (pkg--resolve-asset-path path))
         (light-raw  (or (plist-get opts 'light) ""))
         (light-path (if (equal? light-raw "") "" (pkg--resolve-asset-path light-raw)))
         (squircle   (if (plist-has? opts 'squircle)
                         (if (plist-get opts 'squircle) #t #f)
                         #t))
         (modes      (pkg--string-list (plist-get opts 'modes)))
         (buffers    (pkg--string-list (plist-get opts 'buffers)))
         (prefixes   (pkg--string-list (plist-get opts 'buffer-prefixes)))
         (extensions (pkg--string-list (plist-get opts 'extensions)))
         (tier-raw   (plist-get opts 'tier))
         (tier       (cond ((string? tier-raw) tier-raw)
                           ((symbol? tier-raw) (symbol->string tier-raw))
                           (else ""))))
    (register-tab-icon icon-name resolved light-path squircle
                       modes buffers prefixes extensions tier)))

;; A readable one-liner for an error raised during package load.
(define (pkg--error->string err)
  (if (error-object? err) (error-object-message err) "unknown error"))

;; Run `git args`, returning #t on success. On failure, echo git's first stderr
;; line (tagged with `what`, e.g. "clone") and return #f — the caller decides
;; whether to continue.
(define (pkg--git args what)
  (let* ((result (call-process-full "git" args ""))
         (code   (car result))
         (stderr (car (cdr (cdr result)))))
    (if (equal? code "0")
        #t
        (begin
          (message (string-append "package: git " what " failed — "
                                  (let ((lines (non-empty-lines stderr)))
                                    (if (null? lines) "(no output)" (car lines)))))
          #f))))

;; The installed package directories (immediate subdirs of the packages dir).
(define (pkg--installed-dirs)
  (let ((root (packages-directory)))
    (if (file-directory? root)
        (filter file-directory? (list-directory root))
        '())))

;; Load a package's entry file and run its `config` thunk, isolating any error so
;; one broken package can't abort the rest of init.scm. The package is marked
;; loaded only on success, so dependents using `'depends` see an accurate state.
(define (pkg--load name dir entry config)
  (let ((entry-path (path-join dir entry)))
    (cond
      ((not (file-directory? dir))
       (message (string-append "package: " name " — clone failed, not loaded")))
      ((not (file-exists? entry-path))
       (message (string-append "package: " name " — entry not found: " entry)))
      (else
       (let ((prev *package-directory*))
         (with-handler
           (lambda (err)
             (set! *package-directory* prev)
             (message (string-append "package: " name " — load error: "
                                     (pkg--error->string err))))
           (set! *package-directory* dir)   ; entry may read this to find siblings
           (load entry-path)
           (when config (config))
           (pkg--index-docs dir)            ; make its commented defs discoverable
           (set! *packages-loaded* (cons name *packages-loaded*))
           (set! *package-directory* prev)
           (message (string-append "package: " name " ready"))))))))

;; Feed a freshly loaded package's `;;`-documented defines into the doc index, so
;; `helm-apropos` / `describe-function` find and jump to them just like built-ins.
;; Indexes the entry plus any top-level `.scm` siblings in `dir` (covers flat
;; packages; sources the entry pulls in from subdirectories are not walked).
;; `index-doc-file` upserts by name, so re-loading a package never grows the index.
(define (pkg--index-docs dir)
  (for-each (lambda (path) (when (ends-with? path ".scm") (index-doc-file path)))
            (list-directory dir)))

;; (package-install URL 'option value …) — install and load a git package.
;;
;; Options (all optional, quoted symbols like `lsp-language`):
;;   'name    NAME    install/registry name + clone dir (default: derived from URL)
;;   'ref     REF     commit, tag, or branch to check out after clone (pin it!)
;;   'entry   FILE    file to load, relative to the repo (default: "<name>.scm")
;;   'depends (NAMES) packages that must already be installed earlier in init.scm;
;;                    if any is missing this package is skipped (ordering only —
;;                    nothing is auto-fetched)
;;   'config  THUNK   a (lambda () …) run AFTER the entry loads, for your settings
;;
;; The repo is cloned only when its directory is absent (so only the first launch
;; touches the network); a pinned 'ref is re-checked-out every launch, so editing
;; it in init.scm re-pins on the next start. Example:
;;
;;   (package-install "https://github.com/u/macros-http"
;;     'ref     "v2.1.0"
;;     'depends '("async")
;;     'config  (lambda () (set-option "http-timeout" "30")))
(define (package-install url . opts)
  (let* ((name    (or (pkg--opt opts 'name) (pkg--name-from-url url)))
         (ref     (pkg--opt opts 'ref))
         (entry   (or (pkg--opt opts 'entry) (string-append name ".scm")))
         (deps    (or (pkg--opt opts 'depends) '()))
         (config  (pkg--opt opts 'config))
         (dir     (path-join (packages-directory) name))
         (missing (filter (lambda (d) (not (package-loaded? d))) deps)))
    (cond
      ;; A declared dependency hasn't loaded yet — skip (deps must come first).
      ((not (null? missing))
       (message (string-append "package: " name " skipped — install these first: "
                               (string-join missing ", "))))
      (else
       (let ((ok #t))
         (when (not (file-directory? dir))
           (message (string-append "package: cloning " name " …"))
           (set! ok (pkg--git (list "clone" "--quiet" url dir) "clone")))
         (when (and ok ref (file-directory? dir))
           (set! ok (pkg--git (list "-C" dir "checkout" "--quiet" ref) "checkout")))
         (when ok
           (pkg--load name dir entry config)))))))

;; (package-install-local DIR 'option value …) — load a package from a local
;; directory IN PLACE, without cloning or copying. This is the workflow for
;; developing a package: point at its working tree, edit the source, and restart
;; the editor (or re-`load` the entry) to pick up changes — no `package-update`
;; round-trip, no stale clone in the packages dir.
;;
;; DIR is the path to the package's working tree. A leading `~/` is expanded to
;; $HOME; otherwise pass an absolute path (or build one with
;; `(path-join (current-directory) "…")`). Accepts the same
;; 'name / 'entry / 'depends / 'config options as `package-install`; 'ref is
;; intentionally unsupported — your working tree loads exactly as-is.
;;
;;   (package-install-local "~/dev/macros-foo"
;;     'config (lambda () (set-option "foo-mode" "on")))

;; Files under a locally-developed package are this editor's OWN extension code,
;; so they should open in the editor-aware `macros-steel` mode + `macros-scheme`
;; LSP (seeded with the editor API), not the vanilla `scheme` server where
;; `append-to-buffer` and friends read as "unknown function". Path auto-detection
;; otherwise covers only `*.macros.scm` and the config dir — a local working tree
;; is neither — so register each dir with the Rust path check (`is_macros_scheme_path`),
;; which `make-document` consults to pick BOTH the mode and the language on open.
(define (package-install-local dir . opts)
  (let* ((dir     (expand-file-name dir))   ; "~/" -> $HOME so init.scm can use it
         (name    (or (pkg--opt opts 'name) (basename dir)))
         (entry   (or (pkg--opt opts 'entry) (string-append name ".scm")))
         (deps    (or (pkg--opt opts 'depends) '()))
         (config  (pkg--opt opts 'config))
         (missing (filter (lambda (d) (not (package-loaded? d))) deps)))
    (cond
      ;; A declared dependency hasn't loaded yet — skip (deps must come first).
      ((not (null? missing))
       (message (string-append "package: " name " skipped — install these first: "
                               (string-join missing ", "))))
      ;; No clone happens here, so give a clearer message than pkg--load's
      ;; clone-oriented one when the path is wrong.
      ((not (file-directory? dir))
       (message (string-append "package: " name " — local dir not found: " dir)))
      (else
       (register-macros-scheme-dir dir)   ; *.scm here → macros-steel mode + macros-scheme LSP
       (pkg--load name dir entry config)))))

;; M-x package-list — echo the installed packages (dirs under *packages-directory*).
(define (package-list)
  (let ((names (map basename (pkg--installed-dirs))))
    (message (if (null? names)
                 "package: none installed"
                 (string-append "packages: " (string-join (sort-strings names) ", "))))))
(register-command 'package-list)

;; M-x package-update — fast-forward every installed package to its upstream and
;; report. Packages pinned to a commit/tag ('ref) are re-pinned from init.scm on
;; the next launch, so this mainly advances branch-tracking installs; a detached
;; pin that can't fast-forward is simply reported as failed and left untouched.
(define (package-update)
  (for-each
   (lambda (dir)
     (let ((name (basename dir)))
       (when (pkg--git (list "-C" dir "pull" "--ff-only" "--quiet") "pull")
         (message (string-append "package: " name " updated")))))
   (pkg--installed-dirs))
  (message "package-update: done"))
(register-command 'package-update)
