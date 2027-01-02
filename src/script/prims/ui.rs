//! Mode line and title bar primitives.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    reg.section(Section::Ui);
    register_unary(reg, queue, "set-modeline-project", |name| {
        EditorCommand::SetModeLineSlot("project".into(), name)
    });
    register_unary(reg, queue, "set-modeline-git", |branch| {
        EditorCommand::SetModeLineSlot("git".into(), branch)
    });
    // `(set-mode-line-slot key value)` → write/clear a named mode-line register
    // (empty value clears). The general form behind project/git indicators.
    register_binary(
        reg,
        queue,
        "set-mode-line-slot",
        EditorCommand::SetModeLineSlot,
    );
    {
        // `(set-mode-line-format segs)` — replace the mode-line layout. `segs` is
        // a list of segment tokens (bare strings = literals, or `ml-field`/
        // `ml-slot`/`ml-text` tab-encoded tokens). Defined from scheme/modeline.scm.
        let q = queue.clone();
        reg.register_fn(
            "set-mode-line-format",
            move |StringList(segs): StringList| {
                q.push(EditorCommand::SetModeLineFormat(segs));
            },
        );
    }
    // `(context-menu-set-prose seq kind start end text description suggestions)` —
    // populate the open right-click context menu's spelling or grammar section.
    {
        let q = queue.clone();
        reg.register_fn(
            "context-menu-set-prose",
            move |seq: isize,
                  kind: String,
                  start: isize,
                  end: isize,
                  text: String,
                  description: String,
                  StringList(suggestions): StringList| {
                q.push(EditorCommand::ContextMenuSetProse(Box::new(
                    crate::script::ContextMenuProseArgs {
                        seq: seq.max(0) as u64,
                        kind,
                        start: start.max(0) as usize,
                        end: end.max(0) as usize,
                        text,
                        description,
                        suggestions,
                    },
                )));
            },
        );
    }
    // `(open-settings)` — open (or focus) the native Settings GUI window.
    register_nullary(reg, queue, "open-settings", EditorCommand::OpenSettings);
    // Native GPUI file tree explorer primitives.
    register_nullary(
        reg,
        queue,
        "file-explorer-toggle-native",
        EditorCommand::FileExplorer(crate::workspace::FileExplorerCommand::Toggle),
    );
    register_nullary(
        reg,
        queue,
        "file-explorer-focus-native",
        EditorCommand::FileExplorer(crate::workspace::FileExplorerCommand::Focus),
    );
    register_nullary(
        reg,
        queue,
        "file-explorer-reveal-native",
        EditorCommand::FileExplorer(crate::workspace::FileExplorerCommand::RevealActive),
    );
    register_unary(reg, queue, "file-explorer-open-root", |dir: String| {
        EditorCommand::FileExplorer(crate::workspace::FileExplorerCommand::OpenRoot(
            std::path::PathBuf::from(crate::util::expand_tilde(dir.trim())),
        ))
    });
    // `(register-tab-icon name path light-path squircle modes buffers buffer-prefixes extensions tier)`
    // Backing primitive for Scheme's `(define-icon …)`. Registers a custom
    // raster icon (PNG/WebP/JPEG/GIF) for title-bar tabs, buffer headers, the
    // buffer switcher, and `new-buffer-menu`.
    {
        let q = queue.clone();
        reg.register_fn(
            "register-tab-icon",
            move |name: String,
                  path: String,
                  light_path: String,
                  squircle: bool,
                  StringList(modes): StringList,
                  StringList(buffers): StringList,
                  StringList(buffer_prefixes): StringList,
                  StringList(extensions): StringList,
                  tier_str: String| {
                let expanded_path =
                    std::path::PathBuf::from(crate::util::expand_tilde(path.trim()));
                let expanded_light = {
                    let t = light_path.trim();
                    (!t.is_empty()).then(|| std::path::PathBuf::from(crate::util::expand_tilde(t)))
                };
                let tier = crate::tab_icons::PluginTabTier::parse(&tier_str);
                q.push(EditorCommand::DefineTabIcon(Box::new(
                    crate::tab_icons::CustomIconSpec {
                        name,
                        path: expanded_path,
                        light_path: expanded_light,
                        squircle,
                        modes,
                        buffers,
                        buffer_prefixes,
                        extensions,
                        tier,
                    },
                )));
            },
        );
    }
    // `(undefine-icon name)` — remove a previously registered custom plugin/user
    // tab icon by name and evict its cached frames.
    register_unary(reg, queue, "undefine-icon", EditorCommand::UndefineTabIcon);
    // `(set-buffer-icon name)` — set the explicit tab/header icon override on
    // the active (or quiet-rendered) buffer using any built-in or plugin icon
    // name. Pass `""` to clear the override and resume automatic detection.
    register_unary(reg, queue, "set-buffer-icon", EditorCommand::SetBufferIcon);
    // `(set-buffer-tab-tier tier)` — override the title-bar visibility tier
    // (`"primary"`, `"companion"`, or `"internal"`) for the active (or
    // quiet-rendered) buffer. Pass `""` to clear the override.
    register_unary(
        reg,
        queue,
        "set-buffer-tab-tier",
        EditorCommand::SetBufferTabTier,
    );
    // `(define-mode-tab-tier mode tier)` — register or clear (`""`) a
    // title-bar visibility tier (`"primary"`, `"companion"`, or `"internal"`)
    // for all buffers using `mode`, without requiring a custom raster icon.
    register_binary(
        reg,
        queue,
        "define-mode-tab-tier",
        EditorCommand::DefineModeTabTier,
    );
    // `(tab-icon-names)` — return the sorted list of available tab icon names
    // (all built-in canonical names plus registered custom plugin icons).
    reg.register_fn("tab-icon-names", crate::tab_icons::all_icon_names);
}
