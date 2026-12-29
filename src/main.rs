// Windows: link as a GUI-subsystem app so launching it (Start menu, Explorer)
// doesn't open a console window alongside the editor. Debug builds keep the
// console so `eprintln!` / panics stay visible during development. Child
// processes are spawned with `util::HideConsole` so they don't each pop up a
// console of their own.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod about_window;
mod analyze;
mod anvil;
mod assets;
mod authinfo;
mod buffer;
mod cli_install;
mod dap;
mod diff;
mod editor;
mod element;
mod filelock;
mod git;
mod glass;
mod grid_fn;
mod gui_settings;
mod hexview;
mod json_format;
mod jsonrpc;
mod launch;
mod lsp;
mod lsp_catalog;
mod mcp;
mod menus;
mod mode;
mod multiplexer;
mod notify;
mod plugins;
mod process;
mod prose;
mod rect;
mod remote;
mod runtime;
mod save;
mod script;
mod secure_input;
mod server;
mod settings;
mod settings_window;
mod sexp;
mod spell;
mod tab_icons;
mod terminal;
mod terminal_name;
mod textplot;
mod theme;
mod transport;
mod update;
mod util;
mod workspace;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{
    App, Bounds, MenuItem, WindowBounds, WindowHandle, WindowOptions, prelude::*, px, size,
};

/// How long the user's `init.scm` may run before it is interrupted. Startup
/// waits on it from the UI thread, so a loop in the config would otherwise hang
/// the editor for good. Generous: a first launch may `package-install`, which
/// clones synchronously.
const USER_CONFIG_TIMEOUT: Duration = Duration::from_secs(120);

use workspace::Workspace;

/// Open a fresh editor window and drive it through the same hidden-until-themed
/// reveal dance as the first one. Each window owns an independent Steel engine
/// (it lives on the `Editor`), so every new window must re-run the startup +
/// user config to get keymaps, theme, options, and any `(evil-mode)`. Only the
/// first window runs the launch-time update check (`run_update_check`).
fn open_workspace_window(cx: &mut App, run_update_check: bool) -> WindowHandle<Workspace> {
    let bounds = Bounds::centered(None, size(px(900.0), px(640.0)), cx);
    let initial_backdrop = cx
        .try_global::<settings::Settings>()
        .map(|s| glass::uses_window_backdrop(s.liquid_glass(), s.title_bar_opacity()))
        .unwrap_or(true);
    let mut window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // The window/title-bar name.
        // `appears_transparent` hides the system-drawn title bar so
        // we can paint our own strip in the theme's color (see
        // `Workspace::render`). On macOS we also set `app_owns_titlebar_drag`
        // so AppKit doesn't intercept drags over interactive title-bar
        // controls (such as press-and-hold on `+`, buffer tabs, or the
        // workspace switcher); `Workspace::render` handles empty-space
        // dragging via `window.start_window_move()` and double-click via
        // `window.titlebar_double_click()`.
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Macros".into()),
            appears_transparent: true,
            // Vertically center the 12px macOS traffic lights inside
            // the 40px custom title bar (`(40 - 12) / 2 = 14`).
            traffic_light_position: Some(gpui::point(px(15.), px(17.))),
        }),
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        // Linux ignores `appears_transparent`; the equivalent is asking
        // to draw our own decorations. `Workspace::render` then paints
        // the title bar, caption buttons, and resize border, and falls
        // back to a bare strip when the compositor insists on drawing
        // its own (e.g. X11 with no compositing manager).
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        window_decorations: Some(gpui::WindowDecorations::Client),
        // Matches `StartupWMClass` and the `.desktop` file name, so the
        // dock shows our icon and groups the window with its launcher
        // (Wayland `app_id` / X11 `WM_CLASS`). No-op on macOS/Windows.
        app_id: Some("macros".into()),
        // Open hidden so the runtime + user config (which set the
        // theme via `load-theme`) run before the window is ever
        // presented. Otherwise the first frame paints with the dark
        // bootstrap palette and then visibly "blinks" to the user's
        // theme. We reveal the window with `reveal_window()` once
        // theming is applied — the same trick Zed uses to avoid a
        // flash-of-unstyled-window.
        show: false,
        ..Default::default()
    };
    glass::configure_window_options(&mut window_options, initial_backdrop);
    let window = cx
        .open_window(window_options, |_, cx| {
            let editor = cx.new(editor::Editor::new);
            cx.new(|cx| Workspace::new(editor, cx))
        })
        .unwrap();

    // The window is opened hidden (`show: false`); it's revealed only once
    // the embedded runtime + the user's init.scm have applied their theme,
    // so the user never sees the dark bootstrap palette blink to their
    // configured theme.
    //
    // Reveal is a race between two tasks, guarded so it happens exactly once:
    //   (a) config finishes evaluating — the normal path, no flash; or
    //   (b) a watchdog timer elapses — a backstop so a slow/broken init.scm
    //       (or any error on the setup path) can never leave the window
    //       hidden forever; we show it even if that means a brief restyle.
    // Both run as foreground tasks so the run loop stays live between eval
    // stages. A single eval call that hangs internally (e.g. an infinite
    // loop in init.scm) still can't be preempted — the watchdog can only
    // fire at an `.await` point — which is the same way Emacs hangs on a bad
    // init.el.
    const WATCHDOG: Duration = Duration::from_millis(1500);
    let revealed = Arc::new(AtomicBool::new(false));

    window
        .update(cx, |workspace, window, cx| {
            workspace.focus_editor(window, cx);

            // The OS title-bar close button: intercept it so unsaved buffers
            // get the same save/cancel prompt as C-x C-c.
            let ws = cx.entity();
            window.on_window_should_close(cx, move |_window, cx| {
                ws.update(cx, |workspace, cx| workspace.should_close_window(cx))
            });

            // (b) Backstop: reveal after WATCHDOG regardless of config state.
            let guard = revealed.clone();
            cx.spawn_in(window, async move |_workspace, cx| {
                cx.background_executor().timer(WATCHDOG).await;
                if !guard.swap(true, Ordering::SeqCst) {
                    cx.update(|window, _| reveal_window(window)).ok();
                }
            })
            .detach();

            // (a) Normal path: evaluate config, then reveal the already-
            // themed window. The yields between stages keep the run loop
            // alive so the watchdog above can still fire if a stage drags.
            let guard = revealed.clone();
            cx.spawn_in(window, async move |workspace, cx| {
                // Embedded runtime (keymaps, default theme, options).
                for source in runtime::startup_scripts() {
                    workspace.update(cx, |w, cx| w.eval(source, cx)).ok();
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                }
                // Snapshot the built-in defaults (Rust OPTIONS + scheme/init.scm)
                // before GUI settings or init.scm modify anything, so the
                // Settings GUI's "Reset" restores Macros' true shipped defaults.
                cx.update(|_, cx| {
                    let already_captured = !cx
                        .global::<gui_settings::GuiSettingsState>()
                        .builtin_options
                        .is_empty();
                    if !already_captured {
                        let builtin_options = cx.global::<settings::Settings>().snapshot();
                        let builtin_theme = cx
                            .global::<theme::Theme>()
                            .active_name()
                            .unwrap_or("macros-dark")
                            .to_string();
                        let saved = gui_settings::load();
                        cx.update_global::<gui_settings::GuiSettingsState, _>(|state, _| {
                            state.builtin_options = builtin_options;
                            state.builtin_theme = builtin_theme;
                            state.saved = saved;
                        });
                    }
                })
                .ok();
                // GUI settings (`settings.json`): runs after built-in defaults
                // and before the user's `init.scm`, so `init.scm` can override
                // anything set in the Settings window.
                let (gui_saved, system_is_dark) = cx
                    .update(|window, cx| {
                        (
                            cx.global::<gui_settings::GuiSettingsState>().saved.clone(),
                            gui_settings::is_dark_appearance(window.appearance()),
                        )
                    })
                    .unwrap_or((gui_settings::GuiSettings::default(), true));
                if !gui_saved.is_empty() {
                    workspace
                        .update(cx, |w, cx| {
                            w.apply_gui_settings(&gui_saved, system_is_dark, cx)
                        })
                        .ok();
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                }
                // User config (overrides everything; may `(include …)` /
                // `(package-install …)`).
                if let Some((dir, source)) = runtime::user_config() {
                    let prelude = runtime::include_prelude(&dir);
                    workspace.update(cx, |w, cx| w.eval(&prelude, cx)).ok();
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                    workspace
                        .update(cx, |w, cx| {
                            w.eval_user_config(&source, USER_CONFIG_TIMEOUT, cx)
                        })
                        .ok();
                }

                // Emacs `after-init-hook`: session restore (desktop + savehist)
                // runs here — after the user's init.scm could opt out, and
                // synchronously, so the restored windows are in place before
                // keys are let through and before the reveal.
                workspace.update(cx, |w, cx| w.run_after_init(cx)).ok();

                // Files the launch asked for (command line / Finder), opened
                // after session restore so a restored desktop can't bury them.
                // Only the first window drains; later ones find it empty.
                let files = launch::take_startup();
                if !files.is_empty() {
                    workspace.update(cx, |w, cx| w.visit_files(&files, cx)).ok();
                }
                let attach_target = launch::take_multiplexer_attach();
                let is_attach_launch = attach_target.is_some();
                if let Some(target) = attach_target {
                    workspace
                        .update(cx, |w, cx| w.multiplexer_attach(&target, cx))
                        .ok();
                }

                // Config (incl. any `(evil-mode)`) is fully applied: let
                // plain keystrokes through again. Done before the reveal so
                // the very first key the user can press is already modal.
                workspace.update(cx, |w, cx| w.mark_config_loaded(cx)).ok();

                // The edit server (`macros --client`), once per process: the
                // user's init.scm has had its say on the `server` option.
                if run_update_check {
                    workspace.update(cx, |w, cx| w.start_edit_server(cx)).ok();
                    if !is_attach_launch {
                        workspace
                            .update(cx, |w, cx| w.multiplexer_auto_startup(cx))
                            .ok();
                    }
                }

                // Surface the dyld-hijack tripwire in the echo area too —
                // stderr is invisible for Finder/dock launches, and this
                // failure mode otherwise presents as a random paint crash.
                #[cfg(target_os = "macos")]
                if let Some(warning) = dyld_hijack_warning() {
                    let scheme = format!(
                        "(message \"{}\")",
                        warning.replace('\\', " ").replace('"', "'")
                    );
                    workspace.update(cx, |w, cx| w.eval(&scheme, cx)).ok();
                }

                // Theme is applied — reveal the styled window (unless the
                // watchdog already did).
                if !guard.swap(true, Ordering::SeqCst) {
                    cx.update(|window, _| reveal_window(window)).ok();
                }

                // Only now run the initial buffer's mode hooks (steel-mode's
                // `enable-lsp` → Steel engine / LSP). Deferred past the reveal
                // so the first frame paints before that work begins.
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                workspace.update(cx, |w, cx| w.run_startup_hooks(cx)).ok();
            })
            .detach();

            // Update lifecycle (relocation prompt / once-a-day check):
            // see `Workspace::spawn_update_check`. First window only.
            if run_update_check {
                workspace::Workspace::spawn_update_check(window, cx);
            }
        })
        .unwrap();

    window
}

/// REVIEW:
/// ---
/// Reveal a window that was opened with `show: false`: map it and bring it
/// to the front.
///
/// On macOS [`Window::activate`] shows *and* focuses a hidden window, so
/// activating alone was enough. On Linux it is not: the Wayland backend's
/// `activate` only requests an xdg-activation token for the surface — and
/// gpui-ce documents that the window must be shown first — while the X11
/// backend sends `_NET_ACTIVE_WINDOW`, which most WMs only honor for an
/// already-mapped window. Either way a never-mapped window stays invisible
/// forever, so `set_visible(true)` (MapWindow / surface map) must come
/// first. On Wayland the compositor usually focuses the freshly mapped
/// toplevel on its own; the token request after it is harmless best-effort.
/// (App-level `cx.activate()` is a separate no-op on Linux — "activate is
/// not implemented" — and is not a substitute either.)
/// ---
/// We can likely get rid of this in the future.
fn reveal_window(window: &mut gpui::Window) {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    window.set_visible(true);
    window.activate();
}

/// The DYLD_LIBRARY_PATH hijack warning text, when the environment carries
/// third-party library dirs that shadow system frameworks' dependents — the
/// known crash vector is Homebrew's libpng vs ImageIO during emoji
/// rasterization. `None` when the environment is clean.
#[cfg(target_os = "macos")]
fn dyld_hijack_warning() -> Option<String> {
    let v = std::env::var("DYLD_LIBRARY_PATH").ok()?;
    if v.split(':')
        .any(|p| p.contains("/homebrew") || p == "/usr/local/lib")
    {
        Some(format!(
            "DYLD_LIBRARY_PATH includes third-party library dirs ({v}) — these \
             shadow Apple's ImageIO codecs and crash emoji rendering (SIGBUS in \
             PNGReadPlugin). Remove the export from your shell config, or use \
             DYLD_FALLBACK_LIBRARY_PATH instead."
        ))
    } else {
        None
    }
}

fn main() {
    // Internal spell-helper mode, run as a child process by src/spell.rs:
    // `--spell-suggest <word>` prints correction candidates one per line;
    // `--spell-learn <word>` adds a word to the OS user dictionary. The
    // synchronous NSSpellChecker calls behind these work in a plain process
    // but wedge permanently inside the running app (see src/spell.rs), so
    // the app shells out to itself. Exits before any UI setup.
    {
        let mut args = std::env::args().skip(1);
        match (args.next(), args.next()) {
            (Some(flag), Some(word)) if flag == "--spell-suggest" => {
                for s in spell::guesses(&word) {
                    println!("{s}");
                }
                return;
            }
            (Some(flag), Some(word)) if flag == "--spell-learn" => {
                spell::learn(&word);
                return;
            }
            _ => {}
        }
    }

    // `macros --install-cli` / `macros --uninstall-cli`: register or remove
    // the `macros` command on the user's `PATH`, before any GUI startup.
    if std::env::args().nth(1).as_deref() == Some("--install-cli") {
        std::process::exit(cli_install::run_install_cli(false));
    }
    if std::env::args().nth(1).as_deref() == Some("--uninstall-cli") {
        std::process::exit(cli_install::run_install_cli(true));
    }

    // `macros --client FILE…` (emacsclient): hand the files to the running
    // editor's edit server and exit, before any of the GUI startup below.
    if std::env::args().nth(1).as_deref() == Some("--client") {
        std::process::exit(server::run_client(std::env::args().skip(2).collect()));
    }

    // `macros --multiplexer-list <url-or-alias>` — list remote buffers in `host:name` format.
    if std::env::args().nth(1).as_deref() == Some("--multiplexer-list") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(multiplexer::cli::run_multiplexer_list(&rest));
    }

    // `macros --serve [OPTIONS] [FILE...]` — headless buffer multiplexer daemon
    // (no GPUI / OS window required).
    if std::env::args().nth(1).as_deref() == Some("--serve") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(multiplexer::daemon::run_serve(&rest));
    }

    // Single-instance handoff: when Macros is already open (and `--new-window`
    // / multiplexer flags weren't passed), forward files to the running editor
    // — or, with no files, focus it and start a new tab group (or open a new
    // buffer in the current tab group when invoked from a Macros terminal).
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = server::try_handoff_to_running(&argv) {
        std::process::exit(code);
    }

    // When invoked through the Windows console shim (`macros.com`) and no
    // running instance handled the command, detach the GUI process so the
    // terminal prompt returns immediately — unless `-w`/`--wait` explicitly
    // asked to wait until Macros exits.
    if server::should_detach_from_cli_shim(&argv) {
        std::process::exit(server::spawn_detached_gui(&argv));
    }

    // Recover the login shell's PATH before anything else — GUI launches on
    // macOS/Linux don't inherit it, which otherwise hides LSP servers and other
    // tools from every subprocess we spawn. Must run before any threads start.
    runtime::import_shell_env();

    // dyld hijack tripwire (macOS): a globally exported DYLD_LIBRARY_PATH
    // pointing at Homebrew substitutes Homebrew's libpng/libtiff/… for the
    // copies Apple's ImageIO expects (dyld overrides by LEAF NAME), and the
    // first color-emoji glyph the editor rasterizes then dies with SIGBUS at
    // a poisoned pointer inside PNGReadPlugin — a crash that looks like ours
    // but is entirely environmental. dyld consumed the variable before main,
    // so it can't be undone here; it CAN be named loudly instead of the app
    // dying mysteriously mid-paint. (Fix: remove the export from the shell
    // config; DYLD_FALLBACK_LIBRARY_PATH is the safe variant if a tool needs
    // Homebrew's libs.)
    #[cfg(target_os = "macos")]
    if let Some(warning) = dyld_hijack_warning() {
        eprintln!("macros: {warning}");
    }

    // Files to open: command-line paths now, and on macOS Finder opens, which
    // arrive as open-URL events — possibly before the first window exists, so
    // they're forwarded into the app through a channel (see src/launch.rs).
    let multiplexer_cli = multiplexer::cli::parse_gui_args(&argv);
    launch::set_multiplexer_cli(
        multiplexer_cli.attach,
        multiplexer_cli.multiplexer_name,
        multiplexer_cli.ephemeral,
    );
    launch::queue(multiplexer_cli.remaining_files);
    let (open_tx, open_rx) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
    // Edit-server requests (`macros --client`), from the server's threads.
    let (client_tx, client_rx) = futures::channel::mpsc::unbounded::<server::Incoming>();
    server::set_dispatch(Arc::new(move |incoming| {
        client_tx.unbounded_send(incoming).ok();
    }));

    // gpui-ce splits platform construction into gpui_platform (Application::new
    // no longer exists); `application()` picks the OS backend, and the
    // `font-kit` feature we enable is what makes macOS rasterize glyphs.
    let app = gpui_platform::application().with_assets(assets::Assets);

    app.on_open_urls(move |urls| {
        let paths: Vec<PathBuf> = urls
            .iter()
            .filter_map(|url| launch::path_from_file_url(url))
            .collect();
        if !paths.is_empty() {
            open_tx.unbounded_send(paths).ok();
        }
    });

    // Clicking the dock icon (macOS) with every window closed opens a fresh
    // one; otherwise just bring the app forward. Registered on the builder —
    // `on_reopen` lives on `Application`, not the in-run `App`.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_workspace_window(cx, false);
        }
        cx.activate(true);
    });

    app.run(|cx: &mut App| {
        // gpui-ce-macos 0.3.0 runs this callback from `did_finish_launching`
        // while still holding its platform mutex (the guard is a temporary of
        // the `if let` scrutinee that invokes us), so the first platform call
        // that locks it (`set_menus` in `start_app`) deadlocks the app at launch.
        // Do the real startup on a foreground task instead: it runs on the
        // next main-loop turn, after the callback has returned and the lock
        // is released. Remove once gpui-ce drops the guard before the call.
        cx.spawn(async move |cx| cx.update(move |cx: &mut App| start_app(cx, open_rx, client_rx)))
            .detach();
    });
}

/// Application startup: fonts, globals, key bindings, menus and the first
/// window. Runs on the main thread just after launch (see `main`).
fn start_app(
    cx: &mut App,
    mut open_rx: futures::channel::mpsc::UnboundedReceiver<Vec<PathBuf>>,
    mut client_rx: futures::channel::mpsc::UnboundedReceiver<server::Incoming>,
) {
    // gpui ships no usable default font for the text system — fonts must be
    // loaded explicitly or glyphs won't rasterize. Bundle Lilex (a mono,
    // ideal for a code editor), the text-chart glyph font, and Symbols Nerd
    // Font Mono as a built-in fallback for Nerd Font / Powerline glyphs.
    cx.text_system()
        .add_fonts(assets::bundled_fonts())
        .expect("bundled fonts should load");

    // The color theme lives as a gpui global, but its palette is defined in
    // Scheme (scheme/themes/*.scm, applied by `(load-theme …)` in init.scm).
    // Rust installs an empty palette as a bootstrap; faces fall back to
    // sane defaults for the first frame until the runtime loads.
    cx.set_global(theme::Theme::default());

    // Tunable options (font size, tab width, completion style, …) are also a
    // gpui global; defaults live in Rust, overrides come from Scheme
    // `(set-option …)` in init.scm.
    cx.set_global(settings::Settings::default());
    cx.set_global(gui_settings::GuiSettingsState::default());
    cx.set_global(plugins::PluginRegistry::default());
    cx.set_global(authinfo::SecretsVault::default());

    // OS-special keys are captured as GPUI actions and delegated to the
    // same commands. The `Ctrl-`/`Alt-`/prefix keymap lives in Scheme
    // (FUNDAMENTAL_KEYMAP) and is dispatched inside the editor.
    cx.bind_keys(editor::key_bindings());
    menus::bind_app_keys(cx);

    // Application menu bar: macOS installs it as the OS top menu bar; Windows
    // and Linux read the same menus back via `cx.get_menus()` to paint the
    // in-window title-bar menu bar.
    cx.set_menus(menus::app_menus());
    menus::configure_native_menus();
    cx.set_dock_menu(vec![MenuItem::action("New Window", menus::NewWindow)]);
    menus::register_menu_actions(cx, open_workspace_window);

    // Register app identity and notification click handler before opening
    // windows so Windows picks up the AppUserModelID cleanly and macOS/Linux
    // notification clicks activate Macros and jump to the finished buffer.
    notify::init(cx, |response, cx| {
        if let Some(buffer_name) = notify::parse_completion_tag(&response.tag) {
            activate_notification_buffer(buffer_name, cx);
        } else if let Some((term_id, notif_id)) = notify::parse_osc99_tag(&response.tag) {
            let button_idx = response
                .action_id
                .as_deref()
                .and_then(|s| s.strip_prefix("btn:"))
                .and_then(|s| s.parse::<usize>().ok());
            handle_osc99_notification_response(term_id, notif_id, button_idx, cx);
        } else {
            cx.activate(true);
        }
    });

    open_workspace_window(cx, true);

    // Open-file events: queued until the first window's startup drains
    // them; afterwards, opened in the frontmost window (or a new one).
    // gpui-ce's `AsyncApp::update` panics once the app is released, and
    // offers no fallible variant or liveness check — so the update is
    // routed through this anchor's weak handle instead: its `upgrade()`
    // fails first (returning Err) when the app is gone, which keeps an
    // open-files event arriving during shutdown from panicking.
    struct OpenFilesAnchor;
    struct AppEventAnchors {
        _open_files: gpui::Entity<OpenFilesAnchor>,
        _client: gpui::Entity<OpenFilesAnchor>,
    }
    impl gpui::Global for AppEventAnchors {}
    let open_files_entity = cx.new(|_| OpenFilesAnchor);
    let client_entity = cx.new(|_| OpenFilesAnchor);
    let open_files_anchor = open_files_entity.downgrade();
    let client_anchor = client_entity.downgrade();
    cx.set_global(AppEventAnchors {
        _open_files: open_files_entity,
        _client: client_entity,
    });
    cx.spawn(async move |cx| {
        while let Some(paths) = open_rx.next().await {
            open_files_anchor
                .update(cx, |_, cx| open_paths(launch::queue(paths), cx))
                .ok();
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(incoming) = client_rx.next().await {
            client_anchor
                .update(cx, |_, cx| serve_client(incoming, cx))
                .ok();
        }
    })
    .detach();

    cx.activate(true);
}

/// Run `f` against the active Macros window (falling back to the first open
/// window, or opening a fresh one when macOS has none), then bring it forward.
fn with_active_workspace(cx: &mut App, f: impl FnOnce(&mut Workspace, &mut Context<Workspace>)) {
    let window = cx
        .active_window()
        .and_then(|w| w.downcast::<Workspace>())
        .or_else(|| cx.windows().iter().find_map(|w| w.downcast::<Workspace>()))
        .unwrap_or_else(|| open_workspace_window(cx, false));
    window
        .update(cx, |workspace, window, cx| {
            f(workspace, cx);
            window.activate();
        })
        .ok();
    cx.activate(true);
}

/// Bring forward the Macros window containing `buffer_name` (and focus that
/// buffer), or the active window if the buffer was already closed.
fn activate_notification_buffer(buffer_name: &str, cx: &mut App) {
    let focused = cx.windows().into_iter().any(|w| {
        let Some(ws) = w.downcast::<Workspace>() else {
            return false;
        };
        ws.update(cx, |workspace, window, cx| {
            if workspace.focus_buffer_by_name(buffer_name, cx) {
                window.activate();
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    });
    if !focused
        && let Some(ws) = cx
            .active_window()
            .and_then(|w| w.downcast::<Workspace>())
            .or_else(|| cx.windows().iter().find_map(|w| w.downcast::<Workspace>()))
    {
        ws.update(cx, |_, window, _| window.activate()).ok();
    }
    cx.activate(true);
}

/// Route an `OSC 99` notification activation back to the terminal that emitted it,
/// bringing its window forward if `a=focus` was requested.
fn handle_osc99_notification_response(
    term_id: u64,
    notif_id: &str,
    button_index: Option<usize>,
    cx: &mut App,
) {
    let mut should_activate = false;
    for w in cx.windows() {
        let Some(ws) = w.downcast::<Workspace>() else {
            continue;
        };
        let handled = ws
            .update(cx, |workspace, window, cx| {
                if let Some(focus) = workspace.handle_terminal_notification_response(
                    term_id,
                    notif_id,
                    button_index,
                    cx,
                ) {
                    if focus {
                        window.activate();
                        should_activate = true;
                    }
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if handled {
            break;
        }
    }
    if should_activate {
        cx.activate(true);
    }
}

/// Hand an edit-server request to the active Macros window (as for
/// [`open_paths`]) and bring it forward.
fn serve_client(incoming: server::Incoming, cx: &mut App) {
    with_active_workspace(cx, |workspace, cx| workspace.serve_client(incoming, cx));
}

/// Open `paths` in the active Macros window — the first one when none is
/// focused, or a fresh window when every window is closed (macOS keeps
/// running with none) — and bring it forward.
fn open_paths(paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    with_active_workspace(cx, |workspace, cx| workspace.visit_files(&paths, cx));
}
