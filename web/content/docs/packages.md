---
title: Packages
description: Install and configure third-party Scheme extensions from Settings → Plugins or declaratively in init.scm with package-install.
---

# Packages

Macros supports installing third-party Scheme extensions two ways:

1. **Settings › Plugins** (<kbd>Cmd-,</kbd> on macOS / <kbd>Ctrl-,</kbd> on Windows and Linux, or **Macros › Plugins…**) — a native GUI to clone any git URL (with optional ref/tag), add a local plugin folder via a directory picker, toggle plugins on/off, update, reload, remove, and configure plugin options (including linking `"secret"` options directly to [Passwords & secrets](/docs/secrets)).
2. **`package-install` / `package-install-local` in `init.scm`** — a declarative git-based package manager. Point it at a repository (or local working tree) and Macros clones it into your config directory on first launch, optionally pins it to a commit or tag, and loads its entry file. Later launches skip the clone and just load, so startup stays fast and works offline.

It builds on existing primitives (git via `call-process`, the file predicates, and Scheme's `load`), so there's nothing to enable — `package-install` and `package-install-local` are available in your `init.scm`.

## Installing a package

The minimal form is just a URL:

```scheme
;; Clone to <config-dir>/packages/macros-rainbow on first run, then load its
;; entry file — macros-rainbow.scm, the default (= the package name).
(package-install "https://github.com/user/macros-rainbow")
```

Packages live under your config directory — `~/.config/macros/packages/` (or `$XDG_CONFIG_HOME/macros/packages`, `%APPDATA%/macros/packages` on Windows). The exact path is available from Scheme as `(packages-directory)`.

## Official packages

These live under [github.com/macros-app](https://github.com/macros-app). Each repo's entry file carries a `macros-` prefix, so pass `'name` to match it:

| Package | What it is | Launch |
| --- | --- | --- |
| [agent-shell](https://github.com/macros-app/agent-shell) | ACP chat client and agent; the transcript is an Org buffer | <kbd>M-x</kbd> `agent-shell` |
| [email-client](https://github.com/macros-app/email-client) | mu4e-style mail client: Gmail via OAuth, or IMAP/SMTP | <kbd>M-x</kbd> `email` |
| [feeds](https://github.com/macros-app/feeds) | elfeed-style RSS/Atom reader | <kbd>M-x</kbd> `feeds` |
| [k8s-dashboard](https://github.com/macros-app/k8s-dashboard) | Magit-style `kubectl` dashboard | <kbd>M-x</kbd> `k8s-dashboard` |
| [psql-dashboard](https://github.com/macros-app/psql-dashboard) | PostgreSQL dashboard with a SQL query pane | <kbd>M-x</kbd> `psql-dashboard` |

```scheme
(package-install "https://github.com/macros-app/agent-shell"    'name "macros-agent-shell")
(package-install "https://github.com/macros-app/email-client"   'name "macros-email-client")
(package-install "https://github.com/macros-app/feeds"          'name "macros-feeds")
(package-install "https://github.com/macros-app/k8s-dashboard"  'name "macros-k8s")
(package-install "https://github.com/macros-app/psql-dashboard" 'name "macros-psql-dashboard")
```

Each README covers setup (agent-shell needs `MACROS_AGENT` set before it loads; email-client needs a login). See the [example config](/docs/example-config) for agent-shell and k8s-dashboard in context.

## Pinning a version

Track a specific commit, tag, or branch with `'ref`. **Pinning is recommended** — it makes your config reproducible and keeps an upstream change from silently altering your editor:

```scheme
(package-install "https://github.com/user/macros-rainbow"
  'ref "v0.3.1")            ; commit, tag, or branch, checked out after clone
```

The clone happens only when the package directory is absent, so only the *first* launch touches the network. A pinned `'ref` is re-checked-out on every launch, so editing it in `init.scm` re-pins on the next start.

## Options

`package-install` takes a URL followed by quoted-symbol options (the same style as `lsp-language`):

| Option | Meaning |
| --- | --- |
| `'name` | Install name and clone-directory name. Defaults to the repo name derived from the URL (last path segment, minus `.git`). |
| `'ref` | Commit, tag, or branch to check out after cloning. |
| `'entry` | File to load, relative to the repo root. Defaults to `"<name>.scm"`. |
| `'depends` | List of package names that must already be installed earlier in `init.scm`. |
| `'config` | A `(lambda () …)` run *after* the entry loads — put your settings here. |

### A custom entry file

```scheme
(package-install "https://github.com/user/macros-bigmode"
  'ref   "a1b2c3d"
  'entry "init.scm")       ; load this instead of <name>.scm
```

### Configuring a package after it loads

The `'config` thunk runs once the entry file has loaded, so any commands or
options the package defines are available:

```scheme
(package-install "https://github.com/user/macros-snippets"
  'ref    "v1.0"
  'config (lambda ()
            (define-key "prog" "ctrl-c ctrl-s" 'snippet-expand)
            (set-option "snippet-dir" "~/.snippets")))
```

Note that the entry file **and** `'config` run on **every launch**, not just the
first install — only the git clone is once-only. They configure the live editor,
which starts fresh each session, so keep them idempotent (defining commands,
binding keys, and setting options all re-run cleanly).

### Dependencies

`'depends` enforces **ordering**: each named package must have been installed by an earlier `package-install` in your `init.scm`. Nothing is auto-fetched — if a dependency is missing, the package is skipped with a message rather than installed implicitly. Declare dependencies first:

```scheme
;; Declare the dependency first…
(package-install "https://github.com/user/macros-lib-async"
  'name "async")

;; …then the package that needs it. `async` is guaranteed loaded before
;; macros-http's entry and config run.
(package-install "https://github.com/user/macros-http"
  'ref     "v2.1.0"
  'depends '("async")
  'config  (lambda () (set-option "http-timeout" "30")))
```

### Local packages (development workflow)

When developing a package locally, use `package-install-local` (or **Add Local Folder…** in **Settings › Plugins**) to load straight from a working tree with no git clone:

```scheme
(package-install-local "~/src/macros-foo"
  'name    "macros-foo"
  'entry   "macros-foo.scm"
  'depends '("async")
  'config  (lambda () (set-option "foo-enabled" #t)))
```

`package-install-local` expands a leading `~/`, accepts `'name`, `'entry`, `'depends`, and `'config` (no `'ref`), and registers the directory with `(register-macros-scheme-dir dir)` so `.scm` files inside the repo automatically open in `macros-steel-mode` with the built-in `macros-scheme` LSP.

## Managing installed packages

In **Settings › Plugins**, each installed plugin has an enable/disable toggle (disabling an already-loaded plugin notes *"Restart to unload"*), **Update**, **Reload**, and **Remove** buttons, plus GUI controls for every option the plugin declares (including `init.scm`-loaded packages under **Plugin Options from init.scm**).

From <kbd>M-x</kbd>:

| Command | What it does |
| --- | --- |
| `M-x package-list` | Echo the installed packages. |
| `M-x package-update` | Fast-forward every installed package to its upstream and report. |

`package-update` advances branch-tracking installs; a package pinned to a commit or tag is re-pinned from your `init.scm` on the next launch, and a pinned checkout that can't fast-forward is reported as failed and left untouched.

To **remove** an `init.scm`-managed package, delete its directory under `(packages-directory)` and remove its `package-install` line from `init.scm`.

## Creating a package

A package is a git repository (or local folder) containing Scheme that uses the editor's scripting API. There's no build step, and a manifest is **optional**.

### Layout, entry point, and optional `plugin.json`

Without a manifest, the **default entry point is `<name>.scm` at the repo root**, where `<name>` is the package name (derived from the repo URL minus `.git`, or the `'name` override):

```
macros-foo/
  plugin.json         ← optional manifest (metadata, dependencies, GUI options, icons)
  macros-foo.scm      ← loaded by default
  assets/
    foo.png           ← optional raster icon(s)
  README.md
```

An optional **`plugin.json`** at the repo root integrates your plugin deeply with **Settings › Plugins**:

```json
{
  "schema_version": 1,
  "id": "macros-foo",
  "name": "Macros Foo",
  "version": "0.1.0",
  "description": "Example plugin with typed Settings UI options and a custom tab icon.",
  "author": "you",
  "entry": "macros-foo.scm",
  "icon": "foo",
  "depends": [],
  "binaries": [
    "kubectl",
    {
      "name": "helm",
      "optional": true,
      "description": "Manage Helm releases",
      "install_hint": "brew install helm",
      "option": "foo-helm-path",
      "platforms": ["macos", "linux"]
    }
  ],
  "options": [
    {
      "key": "foo-timeout",
      "label": "Request timeout (s)",
      "description": "How long to wait before aborting.",
      "type": "int",
      "default": 30,
      "min": 1,
      "max": 300,
      "step": 1,
      "section": "Connection"
    },
    {
      "key": "foo-token",
      "label": "API token",
      "type": "secret"
    }
  ],
  "icons": [
    {
      "name": "foo",
      "path": "assets/foo.png",
      "light": "assets/foo-light.png",
      "squircle": true,
      "modes": ["foo-mode"],
      "buffers": ["*foo*", "*foo-*"],
      "buffer_prefixes": ["*foo:"],
      "extensions": ["foo"],
      "tier": "primary"
    }
  ]
}
```

Supported option `type` values are `"bool"`, `"int"`, `"float"`, `"string"`, `"enum"` (with `"choices"`), and `"secret"` (links directly to an `authinfo.gpg` entry in **Settings › Secrets**). Dependencies in `depends` are loaded in topological order.

### Declaring local binary dependencies in `plugin.json`

Plugins that shell out to external CLI tools can declare them in `binaries` so **Settings › Plugins** shows whether each executable is available on `PATH` and flags missing required tools with a warning badge (missing binaries never prevent a plugin from loading).

Each entry in `binaries` can be either a bare executable name string (treated as required) or an object:

| Field | Required | Meaning |
| --- | --- | --- |
| `name` | yes | Executable name or path to look up on `PATH`. |
| `optional` | no | Set `true` (or `"required": false`) for optional helpers; defaults to `false` (required). |
| `description` | no | Short explanation of why the plugin uses this binary. |
| `install_hint` | no | Install command or guidance shown when the binary is not found. |
| `option` | no | Plugin option key whose configured string value overrides `name` when probing. |
| `platforms` | no | Restrict the check to specific OSes (`"macos"`, `"linux"`, `"windows"`). Omit for all platforms. |

### Declaring options & reacting to changes from Scheme

You can also declare typed options dynamically from Scheme with **`define-option`** — they render in **Settings › Plugins** alongside (and taking precedence over) `plugin.json` options, even when the package is loaded from `init.scm`:

```scheme
(define-option "foo-timeout"
  'plugin "macros-foo"
  'label "Request timeout (s)"
  'description "How long to wait before aborting."
  'type "int"
  'default 30
  'min 1
  'max 300)

;; React immediately when an option changes in Settings or via set-option.
;; The callback receives one argument: the option's updated value.
(add-option-watcher "foo-timeout"
  (lambda (val) (message (string-append "foo-timeout -> " (to-string val)))))
```

`(add-option-watcher "*" callback)` invokes `callback` with the updated value whenever any option changes.

### Custom icons & tab visibility tiers

Plugins can bundle raster icons (PNG, WebP, JPEG, or GIF; up to 4 MiB and 4096×4096 px) for title-bar tabs, buffer title headers, the buffer switcher, `new-buffer-menu`, and the plugin card in **Settings › Plugins**.

#### Declarative icons in `plugin.json`

- **`icon`** — optional primary icon shown on the plugin's card in **Settings › Plugins**. Accepts a built-in icon name, a name declared in `icons`, or a relative image path inside the plugin directory.
- **`icons`** — array of custom icon entries, automatically registered when the plugin loads and unregistered if the plugin is disabled or removed in **Settings › Plugins**. All image paths must be relative to the plugin directory (absolute paths and `..` / escaping symlinks are rejected).

| `plugin.json` field | `define-icon` option | Meaning |
| --- | --- | --- |
| `name` | positional `NAME` | Case-insensitive icon name (usable in `manifest.icon`, `set-buffer-icon`, and `new-buffer-menu`). |
| `path` | positional `PATH` | Primary (and dark-theme) raster image path. |
| `light` | `'light` | Optional light-theme image variant. |
| `squircle` | `'squircle` | Apply the native 256×256 superellipse squircle mask (default `true` / `#t`). |
| `modes` | `'modes` | Major or special mode names that automatically display this icon. |
| `buffers` | `'buffers` | Buffer names or `*prefix-*` patterns matched automatically. |
| `buffer_prefixes` | `'buffer-prefixes` | Case-insensitive buffer name prefixes matched automatically. |
| `extensions` | `'extensions` | File extensions (with or without a leading `.`) matched automatically. |
| `tier` | `'tier` | Optional title-bar tab visibility tier for matching buffers: `"primary"` (standalone tab — the default for custom plugin modes), `"companion"` (auxiliary pane), or `"internal"` (hidden from standalone tabs; listed under the switcher's collapsible Special section). |

#### Registering & overriding icons from Scheme

Packages loaded via `init.scm` (or wanting dynamic control) can register icons and set per-buffer or per-mode overrides directly in Scheme. Custom-mode special buffers default to `"primary"` so plugin dashboards appear in the title bar automatically; use `define-mode-tab-tier` or `set-buffer-tab-tier` to opt auxiliary panes down to `"companion"` or `"internal"`. Relative paths passed to `define-icon` resolve against `*package-directory*` while the plugin loads:

```scheme
(define-icon "foo" "assets/foo.png"
  'light           "assets/foo-light.png"
  'squircle        #t
  'modes           '("foo-mode")
  'buffers         '("*foo*" "*foo-*")
  'buffer-prefixes '("*foo:")
  'extensions      '("foo")
  'tier            'primary)

;; Per-mode tier override (no custom icon required; pass "" to clear):
(define-mode-tab-tier "foo-log-mode" "companion")

;; Per-buffer overrides (pass "" to clear and resume automatic detection):
(set-buffer-icon "foo")           ; any built-in or custom icon name
(set-buffer-tab-tier "companion") ; "primary", "companion", or "internal"

;; Remove a registered custom icon or list all available icon names:
(undefine-icon "foo")
(tab-icon-names)
```

Custom icon names can also be referenced in `new-buffer-menu` entries alongside built-in names:

```scheme
(set-option "new-buffer-menu"
  (append (default-new-buffer-menu)
          (list 'separator
                (list "Foo Dashboard" "foo" 'foo-open))))
```

### What you can do in the entry

A minimal entry file:

```scheme
;; macros-foo.scm — define a command and bind it. define-command defines the
;; command AND makes it M-x-discoverable in one form.
(define-command (foo-hello)
  (message "Hello from macros-foo!"))
(define-key "fundamental" "ctrl-c f" 'foo-hello) ; optional default binding
```

The entry is `load`ed into the **shared global engine**, so it has the same API your `init.scm` does — `define-key`, `set-option`, `set-face`, `add-hook`, `register-command`, the buffer/point read bridges, `call-process`, tree-sitter and LSP requests, and everything else in the [Scripting](/docs/scripting) reference. Writing a package is writing config that happens to live in someone else's repo.

A few conventions that make a package well-behaved:

- **Namespace your globals.** Top-level `(define …)` land in the one shared global scope, so prefix your identifiers (`foo-…`, and `foo--…` for internals) to avoid colliding with the editor or other packages.
- **Register interactive commands** with `register-command` so they appear in `M-x`.
- **Document with a `;;` comment** immediately above each `(define …)` — the editor scrapes it when your package loads, so your functions and variables get help text for free and become findable through `describe-function`, `apropos`, and the live `helm-apropos` search (<kbd>C-h C-a</kbd>), whose <kbd>Enter</kbd> jumps straight to your source. See [Getting help](/docs/getting-help).
- **Stay idempotent.** Your entry (and the user's `'config` thunk) runs on *every* launch, not just install — see [Configuring a package after it loads](#configuring-a-package-after-it-loads). Defining commands, binding keys, and setting options are all naturally re-runnable; avoid one-time side effects like appending to a file.
- **Never prompt for passwords or keep them in options.** Ask the [secrets store](/docs/secrets) with `secret-get` / `secret-lookup`, let users point your options at it with `(secret-get …)` references (gate commands with `option-ensure`), and pass secrets to subprocesses through the environment (`call-process-env`), never argv.
- **Don't bind keys in `"fundamental"` aggressively** — prefer a mode keymap or leave bindings to the user's `'config`, so installing your package doesn't clobber their keys.

### Multi-file packages

Scheme's `load` resolves relative paths against the process working directory, **not** the entry file — so `(load "helper.scm")` from your entry will not reliably find a sibling. Use `*package-directory*`, which is bound to your package's own directory while the entry loads. Capture it at load time:

```scheme
;; macros-foo.scm
(define foo-dir *package-directory*)          ; capture immediately
(load (path-join foo-dir "helper.scm"))       ; now resolves correctly
(load (path-join foo-dir "commands.scm"))
```

Read `*package-directory*` only during loading (capture it into a local like `foo-dir` above). Don't read it later from inside a command — by then it holds whichever package loaded last.

### Publishing

Push to any git host the user's `git` can clone. **Tag releases** (`v1.0.0`, …) so users can pin a stable version with `'ref`; without a tag they can still pin a commit SHA or track a branch. The `macros-` repo prefix is conventional but not required.

## How loading is isolated

Each package's entry file (and its `'config` thunk) is loaded inside an error
handler, so a single broken package reports its error to `*Messages*` rather
than aborting the rest of your `init.scm`. A package is only marked loaded — and
thus visible to a later `'depends` — once its entry loads without error.

## A note on trust

`package-install` runs code from a URL, exactly like any package manager. Install
from sources you trust, and prefer pinning a `'ref` so you know exactly which
commit you're running.
