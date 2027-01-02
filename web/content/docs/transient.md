---
title: Transient menus
description: Magit-style popup command menus, sticky hydras, and toggleable flags in Scheme.
---

# Transient menus

Transient is Macros' **popup command menu** framework — the Magit / `transient.el` pattern where a single key opens a panel of discoverable actions, switches, and nested submenus at the bottom of the window. The modal popup UI and key dispatch live in Rust; menus, toggleable arguments, and nesting are plain Scheme in `scheme/lib-transient.scm`.

## Where you meet Transient

- **Git (Magit)** — press <kbd>?</kbd> in `*magit*` for the top-level dispatch menu, or <kbd>c</kbd> (Commit), <kbd>b</kbd> (Branch), <kbd>P</kbd> (Push), <kbd>F</kbd> (Pull), <kbd>f</kbd> (Fetch), <kbd>l</kbd> (Log), <kbd>z</kbd> (Stash), and more; see [Git (Magit)](/docs/git).
- **Debugger (DAP)** — <kbd>C-x C-a</kbd> (`dap-hydra`) opens a sticky stepping and breakpoints menu so repeated stepping (<kbd>n</kbd>, <kbd>i</kbd>, <kbd>o</kbd>, <kbd>c</kbd>) keeps the popup open.
- **Grid** — <kbd>?</kbd> / <kbd>C-c ?</kbd> (`grid-dispatch`) lists spreadsheet movement, editing, row/column, and sheet commands; see [Grid](/docs/grid).
- **Web browser (skim), Feeds & Multiplexer** — <kbd>?</kbd> in `*skim*`, `*feeds*`, and `*multiplexer*` buffers opens each mode's command menu.
- **Custom dashboards** — bind <kbd>?</kbd> in any special buffer or AI-built dashboard to expose views, time windows, filters, and refresh actions.

## Session keys & appearance

While a transient menu is open, it is modal:

| Input | Action |
| --- | --- |
| Row key (e.g. <kbd>c</kbd>, <kbd>F</kbd>) | Run that row's command (shifted uppercase letters match directly) |
| Mouse click on a row | Run that row's command |
| <kbd>C-g</kbd> or <kbd>Esc</kbd> | Dismiss the menu without running a command |

Any other key is swallowed while the menu is active so stray keypresses never leak into the underlying buffer.

Like [Helm](/docs/helm), transient menus respect `buffer-bevel`: when `#t` (the default), they render with the same double-beveled card chrome as buffer panes (`buffer-bevel-outer` / `buffer-bevel-inner`); when `#f`, they render flush edge-to-edge with a flat 1px top hairline. When connected to a remote [buffer multiplexer](/docs/multiplexer) host, transient menus opened by remote special buffers render and dispatch transparently on the client.

## Primitives

Macros provides three Scheme primitives for driving transient menus:

| Primitive | Description |
| --- | --- |
| `(transient title rows)` | Open a popup menu. Selecting a row closes the menu first, then invokes its command. Pass `""` as `title` to omit the header row and show only the columns. |
| `(transient-sticky title rows)` | Same layout as `transient`, except selecting a row **keeps the popup open** — ideal for hydras and multi-toggle panels. |
| `(transient-quit)` | Close the currently open transient popup programmatically. |

### Flat vs. multi-column layouts

`rows` accepts two unambiguous shapes:

- **Single column** — a flat list of `(list key label 'command)` items:

```scheme
(define-command (my-quick-menu)
  (transient "Quick actions"
    (list
      (list "r" "Refresh"  'my-refresh)
      (list "f" "Filter…"  'my-filter)
      (list "q" "Close"    'kill-buffer))))
```

- **Multiple titled columns** — a list of `(list column-title row1 row2 ...)` groups:

```scheme
(define-command (telemetry-menu)
  (transient "Telemetry"
    (list
      (list "View"
            (list "l" "Latency density" 'telemetry-view-latency)
            (list "r" "Region bars"     'telemetry-view-regions)
            (list "e" "Events log"      'telemetry-view-events))
      (list "Window"
            (list "1" "Last 1h"         'telemetry-win-1h)
            (list "6" "Last 6h"         'telemetry-win-6h)
            (list "d" "Last 24h"        'telemetry-win-24h))
      (list "Actions"
            (list "g" "Refresh now"     'telemetry-refresh)
            (list "q" "Quit"            'transient-quit)))))
```

Each row's command is a zero-argument command symbol (e.g. `'telemetry-refresh`) or string name — the same convention used by `define-key`.

### Sticky menus (hydras)

Use `transient-sticky` when a user will press several keys in a row before dismissing (for example, stepping through a debugger or toggling several display layers):

```scheme
(define-command (dap-hydra)
  (transient-sticky "Debug"
    (list
      (list "Stepping"
            (list "n" "Next (step over)" 'dap-next)
            (list "i" "Step in"          'dap-step-in)
            (list "o" "Step out"         'dap-step-out)
            (list "c" "Continue"         'dap-continue))
      (list "Exit"
            (list "q" "Close menu"       'transient-quit)))))
```

The popup stays visible after each row command runs until the user presses <kbd>C-g</kbd>, <kbd>Esc</kbd>, or a row bound to `'transient-quit`.

## Toggleable switches (`lib-transient.scm`)

`scheme/lib-transient.scm` adds Magit-style toggleable infix arguments on top of `transient`. Flags live in `*transient-args*`; pressing a switch key toggles its flag and re-opens the popup so its checkbox refreshes:

| Helper | Description |
| --- | --- |
| `(transient-arg-active? flag)` | Return `#t` if `flag` is currently toggled on, else `#f`. |
| `(transient-toggle-arg flag menu-fn)` | Toggle `flag` on or off, then call `(menu-fn)` to re-render the menu with updated labels. |
| `(transient-flag-label flag)` | Format `flag` with a checkbox prefix: `"[*] --force"` when active, `"[ ] --force"` when inactive. |
| `(transient-clear-args prefix)` | Clear all active flags starting with `prefix` (useful for namespaced popups like `"deploy:"`). |
| `(transient-reset-args)` | Clear every active flag in `*transient-args*`. |

### Complete example with switches

```scheme
(define (deploy-toggle-dry-run)
  (transient-toggle-arg "deploy:dry-run" deploy-menu))

(define (deploy-toggle-verbose)
  (transient-toggle-arg "deploy:verbose" deploy-menu))

(define (deploy-run)
  (let ((dry-run? (transient-arg-active? "deploy:dry-run"))
        (verbose? (transient-arg-active? "deploy:verbose")))
    (transient-clear-args "deploy:")
    (message (string-append "Deploying"
                            (if dry-run? " (dry run)" "")
                            (if verbose? " [verbose]" "")))))

(define-command (deploy-menu)
  (transient "Deploy"
    (list
      (list "Switches"
            (list "d" (transient-flag-label "deploy:dry-run") 'deploy-toggle-dry-run)
            (list "v" (transient-flag-label "deploy:verbose") 'deploy-toggle-verbose))
      (list "Actions"
            (list "p" "Push release" 'deploy-run)
            (list "q" "Cancel"       'transient-quit)))))
```

See [Scripting with Scheme](/docs/scripting) for defining commands and mode keymaps, and [Git (Magit)](/docs/git) or `scheme/magit-actions.scm` for larger real-world popups with switches and nested submenus.
