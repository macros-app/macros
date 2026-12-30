//! Title-bar workspace/buffer switcher dropdown state, per-host buffer pill
//! tabs, filtering, and keyboard/click interaction for [`Editor`].

use std::collections::{BTreeMap, HashSet};

use gpui::{Context, SharedString};

use crate::multiplexer::config::{SavedHost, load_hosts};
use crate::multiplexer::multiplexer_state_dir;
use crate::settings::OptionValue;
use crate::tab_icons::{TabIcon, TabIconInput, resolve_tab_icon};
use crate::terminal_name::{AiAgent, detect_agent_from_program, detect_installed_agents};

use super::*;

/// Maximum scrollable viewport height (px) for the built-in workspace/buffer
/// switcher popover before its buffer list begins to scroll (~10 buffers + headers).
pub(crate) const BUFFER_SWITCHER_MAX_HEIGHT: f32 = 312.0;
/// Fixed height (px) of the search bar at the top of the buffer switcher.
pub(crate) const BUFFER_SWITCHER_SEARCH_HEIGHT: f32 = 38.0;
/// Fixed height (px) of each host section header ("Default", remote hosts).
pub(crate) const BUFFER_SWITCHER_HEADER_HEIGHT: f32 = 28.0;
/// Fixed height (px) of each buffer / status row in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_ROW_HEIGHT: f32 = 26.0;
/// Trailing spacing (px) after each host section in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_GROUP_GAP: f32 = 4.0;
/// Vertical chrome overhead (px) for the buffer switcher panel (borders + bottom margin).
const BUFFER_SWITCHER_CHROME_PADDING: f32 = 24.0;
/// Press-and-hold duration before the title-bar `+` button or a pane header
/// split button unfolds the new-buffer dropdown menu instead of immediately
/// executing its default quick-click action.
pub(crate) const NEW_BUFFER_MENU_HOLD_DELAY: std::time::Duration =
    std::time::Duration::from_millis(280);

/// Label for the default (local) tab group in the title-bar switcher.
pub(crate) fn local_computer_label() -> &'static str {
    "Default"
}

/// Extract a concise host authority from a multiplexer URL for pill subtitles
/// and filter matching (e.g. `https://host.ts.net/` -> `host.ts.net`).
fn host_display_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// Strip any `host:` multiplexer prefix and trailing `<n>` uniquifier from a
/// buffer name so special-buffer classification sees the underlying name.
fn bare_buffer_name(name: &str) -> &str {
    let bare = name.split_once(':').map_or(name, |(_, r)| r);
    bare.rsplit_once('<')
        .filter(|(_, suffix)| suffix.ends_with('>') && suffix.len() > 1)
        .map_or(bare, |(prefix, _)| prefix)
}

/// Whether a buffer name follows the Emacs `*special*` naming convention
/// (stripping any `host:` multiplexer prefix and trailing `<n>` uniquifier).
fn is_special_buffer_name(name: &str) -> bool {
    let base = bare_buffer_name(name);
    base.starts_with('*') && base.ends_with('*') && base.len() > 1
}

/// Visibility and workspace-priority tier for a buffer in the title bar and
/// tab-group switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BufferTabTier {
    /// Normal files, grids, hex buffers, terminals, and interactive first-class
    /// tool buffers (`*magit*`, `*dired*`, `*Org Agenda*`, `*feeds-*`,
    /// `*skim*`, `*ediff*`, `*Ibuffer*`, `*multiplexer*`, `*plot*`, `*anvil*`,
    /// `*shell*`). Shown directly in the active tab group and switcher.
    Primary = 0,
    /// Workspace companion / auxiliary panes (`*dired-sidebar*`,
    /// `*compilation*`, `*diagnostics*`, `*grep*`, `*occur*`, `*Help*`,
    /// `*apropos*`, `*bindings*`, `*vundo*`, `*dap-*`, `*magit-diff*`,
    /// `*magit-log*`, `*magit-commit*`, `*magit-blame*`, `*magit-stash*`,
    /// `*org-roam-*`, `*Org Columns*`). Shown in the workspace hover popover
    /// while visible in a pane, deprioritized behind `Primary` panes for
    /// stacked icons and workspace labels, and hidden from standalone tabs when
    /// backgrounded.
    Companion = 1,
    /// Internal / system buffers (`*scratch*`, `*Messages*`, `*which-key*`,
    /// `*magit-process*`, `*Register List*`, `*licenses*`, `*skim-source*`, and
    /// any unrecognized `*special*` buffer). Never shown as tabs in `Default`;
    /// accessible via switcher search or the collapsible "Special" section.
    Internal = 2,
    /// Disposable startup/empty-state placeholder (`*welcome*`). Excluded from
    /// tabs, the "Special" section, and workspace stacked icons/labels when
    /// real panes exist.
    Placeholder = 3,
}

/// Classify a buffer into a [`BufferTabTier`] from its name, major/special
/// modes, and terminal flag. Shared across local documents, remote proxies, and
/// remote multiplexer summaries.
fn classify_buffer_tier(
    name: &str,
    major_mode: &str,
    special_mode: Option<&str>,
    is_terminal: bool,
    is_special_kind: bool,
) -> BufferTabTier {
    if is_terminal {
        return BufferTabTier::Primary;
    }

    let base = bare_buffer_name(name);
    let lower_name = base.to_ascii_lowercase();
    let norm_mode = |m: &str| {
        let l = m.trim().to_ascii_lowercase();
        l.strip_suffix("-mode").unwrap_or(&l).to_string()
    };
    let sm = special_mode.map(norm_mode);
    let mm = norm_mode(major_mode);

    // 1. Disposable startup placeholder (`*welcome*`).
    if lower_name == "*welcome*" || sm.as_deref() == Some("welcome") || mm == "welcome" {
        return BufferTabTier::Placeholder;
    }

    // 1b. Plugin-registered custom tab tier (declared via `plugin.json` icons
    //     or `(define-icon … 'tier …)`). Checked before the generic `*special*`
    //     Internal fallback so plugin tool buffers can promote themselves to
    //     Primary tabs or Companion panes.
    if let Some(custom_tier) =
        crate::tab_icons::resolve_custom_tab_tier(name, major_mode, special_mode)
    {
        return match custom_tier {
            crate::tab_icons::PluginTabTier::Primary => BufferTabTier::Primary,
            crate::tab_icons::PluginTabTier::Companion => BufferTabTier::Companion,
            crate::tab_icons::PluginTabTier::Internal => BufferTabTier::Internal,
        };
    }

    let looks_special = is_special_kind || special_mode.is_some() || is_special_buffer_name(name);
    if !looks_special {
        return BufferTabTier::Primary;
    }

    let inner = lower_name
        .strip_prefix('*')
        .and_then(|s| s.strip_suffix('*'));

    // 2. Explicit internal / plumbing buffers (checked before mode-based rules
    //    because e.g. `*licenses*` and `*Register List*` reuse `help-mode`, and
    //    `*magit-process*` reuses `magit-log-mode`).
    if let Some(inner) = inner
        && matches!(
            inner,
            "scratch"
                | "messages"
                | "lsp-log"
                | "mcp-server"
                | "multiplexer-log"
                | "which-key"
                | "magit-process"
                | "register list"
                | "licenses"
                | "skim-source"
        )
    {
        return BufferTabTier::Internal;
    }
    if matches!(
        sm.as_deref(),
        Some("messages" | "which-key" | "skim-source")
    ) || matches!(mm.as_str(), "messages" | "which-key" | "skim-source")
    {
        return BufferTabTier::Internal;
    }

    // 3. Explicit companion / auxiliary panes (checked before primary tool
    //    rules so `*dired-sidebar*` and `*magit-diff*`/`*magit-log*` stay
    //    companions rather than matching `*dired*`/`*magit*`).
    if let Some(inner) = inner
        && (inner == "dired-sidebar"
            || inner == "compilation"
            || inner == "diagnostics"
            || inner == "grep"
            || inner == "occur"
            || inner == "xref"
            || inner == "lsp-xref"
            || inner == "lsp-symbols"
            || inner == "help"
            || inner == "apropos"
            || inner == "bindings"
            || inner == "vundo"
            || inner == "org columns"
            || inner == "shell command output"
            || inner == "async shell command"
            || inner == "term output"
            || inner.starts_with("dap-")
            || inner.starts_with("org-roam-")
            || matches!(
                inner,
                "magit-diff" | "magit-log" | "magit-commit" | "magit-blame" | "magit-stash"
            ))
    {
        return BufferTabTier::Companion;
    }
    if let Some(mode) = sm.as_deref().or((!mm.is_empty()).then_some(mm.as_str()))
        && (mode == "dired-sidebar"
            || mode == "compile"
            || mode == "compilation"
            || mode == "diagnostics"
            || mode == "grep"
            || mode == "occur"
            || mode == "lsp-xref"
            || mode == "shell-output"
            || mode.starts_with("results")
            || mode == "help"
            || mode == "vundo"
            || mode == "org-columns"
            || mode.starts_with("dap")
            || mode.starts_with("org-roam")
            || matches!(mode, "magit-log" | "magit-diff"))
    {
        return BufferTabTier::Companion;
    }

    // 4. First-class interactive tool buffers.
    if let Some(inner) = inner
        && (matches!(
            inner,
            "magit"
                | "dired"
                | "org agenda"
                | "ediff"
                | "ibuffer"
                | "multiplexer"
                | "anvil"
                | "shell"
                | "eshell"
                | "skim"
                | "feeds"
                | "feeds-search"
                | "feeds-entry"
                | "plot"
                | "plot-demo"
        ) || inner.starts_with("skim-")
            || inner.starts_with("feeds-")
            || inner.starts_with("plot"))
    {
        return BufferTabTier::Primary;
    }
    if let Some(mode) = sm.as_deref().or((!mm.is_empty()).then_some(mm.as_str()))
        && matches!(
            mode,
            "grid"
                | "hex"
                | "hexl"
                | "magit-status"
                | "magit"
                | "dired"
                | "wdired"
                | "org-agenda"
                | "feeds-search"
                | "feeds-show"
                | "skim"
                | "ediff"
                | "diff"
                | "ibuffer"
                | "multiplexer"
                | "plot"
                | "anvil"
                | "shell"
                | "eshell"
        )
    {
        return BufferTabTier::Primary;
    }

    // 5. Custom interactive modes (plugin dashboards and user-defined special
    //    modes) default to Primary so third-party dashboards appear as real
    //    tabs without requiring a custom icon manifest entry. Plugins can opt
    //    auxiliary panes down via `plugin.json`, `(define-mode-tab-tier …)`,
    //    or `(set-buffer-tab-tier …)`.
    let has_custom_mode = sm
        .as_deref()
        .is_some_and(|m| !m.is_empty() && m != "fundamental")
        || (!mm.is_empty() && mm != "fundamental");
    if has_custom_mode {
        return BufferTabTier::Primary;
    }

    // 6. Fallback: unrecognized mode-less / `fundamental` `*special*` buffers
    //    default to Internal.
    BufferTabTier::Internal
}

/// Classify a local or remote-proxy [`Document`] into its [`BufferTabTier`].
pub(crate) fn doc_tab_tier(doc: &Document) -> BufferTabTier {
    if let Some(tier) = doc.tab_tier {
        return match tier {
            crate::tab_icons::PluginTabTier::Primary => BufferTabTier::Primary,
            crate::tab_icons::PluginTabTier::Companion => BufferTabTier::Companion,
            crate::tab_icons::PluginTabTier::Internal => BufferTabTier::Internal,
        };
    }
    if doc.grid.is_some() || doc.hex.is_some() {
        return BufferTabTier::Primary;
    }
    let is_terminal = buffers::is_terminal_doc(doc);
    let display_name = doc
        .remote
        .as_deref()
        .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
    let is_special_kind = doc
        .remote
        .as_deref()
        .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Special);
    classify_buffer_tier(
        display_name,
        doc.modes.major(),
        doc.special.as_deref(),
        is_terminal,
        is_special_kind,
    )
}

/// Classify a remote [`BufferSummary`] into its [`BufferTabTier`].
pub(super) fn remote_summary_tab_tier(
    summary: &crate::multiplexer::protocol::BufferSummary,
) -> BufferTabTier {
    if matches!(
        summary.kind,
        crate::multiplexer::BufferKind::Grid | crate::multiplexer::BufferKind::Hex
    ) {
        return BufferTabTier::Primary;
    }
    let is_terminal = summary.kind == crate::multiplexer::BufferKind::Terminal
        || summary.special_mode.as_deref() == Some("term")
        || matches!(summary.major_mode.as_str(), "term" | "term-mode");
    classify_buffer_tier(
        &summary.name,
        &summary.major_mode,
        summary.special_mode.as_deref(),
        is_terminal,
        summary.kind == crate::multiplexer::BufferKind::Special,
    )
}

/// Persistent editor state for the title-bar workspace/buffer switcher pill.
#[derive(Default)]
pub(crate) struct BufferSwitcherState {
    pub(crate) open: bool,
    pub(crate) filter: String,
    pub(crate) cursor: usize,
    /// Keyboard-selected index into the filtered selectable rows.
    pub(crate) selected: Option<usize>,
    /// Vertical scroll offset in pixels over the scrollable group+row content.
    pub(crate) scroll_offset: f32,
    /// Whether the collapsible "Special" section in the tab-group switcher
    /// dropdown is currently expanded (reset when the dropdown closes).
    pub(crate) special_expanded: bool,
    /// Cached saved remote multiplexer hosts from `hosts.json` (never read in `render`).
    pub(crate) saved_hosts: Vec<SavedHost>,
}

/// Action executed when an entry in the title-bar `+` hold-click menu is chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewBufferMenuAction {
    /// Create a fresh empty `[No Name]` text buffer in a new workspace tab.
    NewEmptyBuffer,
    /// Create a fresh embedded terminal (`term`) in a new workspace tab.
    Terminal,
    /// Create a fresh empty spreadsheet (`[Spreadsheet]`) grid buffer in a new workspace tab.
    NewGridBuffer,
    /// Create a fresh empty Prose Writer (`untitled.md`) buffer in a new workspace tab.
    NewProseBuffer,
    /// Open (or create) `*scratch*` in a new workspace tab.
    Scratch,
    /// Open (or refresh) `*welcome*` in a new workspace tab.
    Welcome,
    /// Launch a CLI program (such as a detected AI coding agent) in an embedded
    /// terminal in a new workspace tab via `(term-open program)`.
    TermProgram(String),
    /// Run an arbitrary Scheme command (with optional string argument) in a
    /// new workspace tab.
    Command { name: String, arg: Option<String> },
}

/// One visual row in the title-bar `+` hold-click dropdown menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewBufferMenuRow {
    /// Horizontal divider line separating groups of menu items.
    Separator,
    /// Clickable / keyboard-selectable buffer-creation row.
    Item {
        label: SharedString,
        icon: TabIcon,
        selectable_index: usize,
        action: NewBufferMenuAction,
    },
}

/// Where an open [`NewBufferMenuView`] was triggered from and what selecting an
/// item in it should do.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum NewBufferMenuTarget {
    /// Opened from the title-bar `+` button: creates a new workspace tab group.
    #[default]
    NewWorkspaceTab,
    /// Opened from a pane header's Split Right / Split Down button: splits
    /// `pane_id` along `axis` with the chosen buffer type.
    SplitPane {
        pane_id: usize,
        axis: SplitAxis,
        /// Window bounds of the split button that opened the menu, used to
        /// anchor the floating dropdown and detect release-on-trigger after hold.
        anchor: Bounds<Pixels>,
    },
}

/// Persistent editor state for the hold-click new-buffer dropdown menu (shared
/// by the title-bar `+` button and pane header split buttons).
#[derive(Default)]
pub(crate) struct NewBufferMenuState {
    pub(crate) open: bool,
    /// Keyboard-selected index into the selectable rows.
    pub(crate) selected: Option<usize>,
    /// Whether the menu creates a new workspace tab (`+`) or splits a specific pane.
    pub(crate) target: NewBufferMenuTarget,
    /// True after a press-and-hold opened the dropdown and before the mouse
    /// button has been released (enables press-drag-release selection).
    pub(crate) opened_by_hold: bool,
    /// Cached installed AI coding agents `(agent, executable)` refreshed when
    /// the menu opens (never runs `PATH` lookup inside `render`).
    pub(crate) detected_agents: Vec<(AiAgent, String)>,
    /// Deterministic test override for installed coding agents so tests never
    /// depend on which CLIs happen to be installed on the host `PATH`.
    #[cfg(test)]
    pub(crate) test_agents_override: Option<Vec<(AiAgent, String)>>,
}

/// Render snapshot of the hold-click new-buffer dropdown menu.
#[derive(Debug, Clone)]
pub struct NewBufferMenuView {
    pub open: bool,
    pub selected: Option<usize>,
    pub target: NewBufferMenuTarget,
    pub rows: Vec<NewBufferMenuRow>,
}

impl NewBufferMenuView {
    /// Whether this menu is targeting the title-bar `+` button (new workspace tab).
    pub fn is_new_workspace_tab(&self) -> bool {
        matches!(self.target, NewBufferMenuTarget::NewWorkspaceTab)
    }
}

enum ParsedMenuItem {
    Separator,
    Entry {
        label: String,
        icon: TabIcon,
        action: NewBufferMenuAction,
    },
}

fn opt_text(val: &OptionValue) -> Option<&str> {
    match val {
        OptionValue::Str(s) | OptionValue::Symbol(s) => Some(s.as_str()),
        _ => None,
    }
}

fn is_separator_token(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "separator" | "sep" | "---" | "-"
    )
}

fn is_agents_token(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "agents" | "coding-agents" | "ai-agents"
    )
}

fn action_from_command(name: &str, arg: Option<String>) -> Option<NewBufferMenuAction> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(arg) = arg {
        if matches!(lower.as_str(), "term-open" | "program") {
            let prog = arg.trim();
            if prog.is_empty() {
                return None;
            }
            return Some(NewBufferMenuAction::TermProgram(prog.to_string()));
        }
        return Some(NewBufferMenuAction::Command {
            name: trimmed.to_string(),
            arg: Some(arg),
        });
    }
    Some(match lower.as_str() {
        "new-empty-buffer" | "new-buffer" | "new-text-buffer" | "empty" => {
            NewBufferMenuAction::NewEmptyBuffer
        }
        "term" | "ansi-term" | "terminal" => NewBufferMenuAction::Terminal,
        "new-grid-buffer" | "grid-new" | "new-spreadsheet" | "spreadsheet" => {
            NewBufferMenuAction::NewGridBuffer
        }
        "new-prose-buffer" | "prose-new" | "new-writer-buffer" | "prose" | "writer" => {
            NewBufferMenuAction::NewProseBuffer
        }
        "scratch" => NewBufferMenuAction::Scratch,
        "welcome" => NewBufferMenuAction::Welcome,
        _ => NewBufferMenuAction::Command {
            name: trimmed.to_string(),
            arg: None,
        },
    })
}

fn infer_icon_for_action(action: &NewBufferMenuAction) -> TabIcon {
    match action {
        NewBufferMenuAction::NewEmptyBuffer => TabIcon::File,
        NewBufferMenuAction::Terminal => TabIcon::Terminal,
        NewBufferMenuAction::NewGridBuffer => TabIcon::Grid,
        NewBufferMenuAction::NewProseBuffer => TabIcon::Prose,
        NewBufferMenuAction::Scratch | NewBufferMenuAction::Welcome => TabIcon::Macros,
        NewBufferMenuAction::TermProgram(prog) => detect_agent_from_program(prog)
            .map(TabIcon::from_agent)
            .unwrap_or(TabIcon::Terminal),
        NewBufferMenuAction::Command { name, .. } => {
            let lower = name.trim().to_ascii_lowercase();
            if lower == "shell" || lower == "eshell" || lower.starts_with("term") {
                return TabIcon::Terminal;
            }
            if let Some(icon) = TabIcon::from_name(name) {
                return icon;
            }
            if lower.starts_with("magit") || lower.starts_with("git") || lower.starts_with("ediff")
            {
                TabIcon::Git
            } else if lower.starts_with("dired") {
                TabIcon::Folder
            } else if lower.starts_with("org") {
                TabIcon::Org
            } else if lower.starts_with("skim") || lower.starts_with("feeds") {
                TabIcon::Web
            } else if lower.starts_with("anvil") {
                TabIcon::Scheme
            } else if lower.starts_with("hex") {
                TabIcon::Hex
            } else if lower.starts_with("grid") {
                TabIcon::Grid
            } else if lower.starts_with("term") || lower.starts_with("shell") {
                TabIcon::Terminal
            } else {
                TabIcon::File
            }
        }
    }
}

fn parse_action_value(
    val: &OptionValue,
    explicit_arg: Option<String>,
) -> Option<NewBufferMenuAction> {
    if let Some(cmd) = opt_text(val) {
        return action_from_command(cmd, explicit_arg);
    }
    if let OptionValue::List(parts) = val {
        let cmd = parts.first().and_then(opt_text)?;
        let arg = explicit_arg.or_else(|| parts.get(1).and_then(opt_text).map(str::to_string));
        return action_from_command(cmd, arg);
    }
    None
}

fn map_lookup<'a>(entries: &'a [(OptionValue, OptionValue)], key: &str) -> Option<&'a OptionValue> {
    entries.iter().find_map(|(k, v)| {
        let k_str = opt_text(k)?;
        let norm = k_str.trim().trim_start_matches(':');
        norm.eq_ignore_ascii_case(key).then_some(v)
    })
}

fn push_detected_agents(out: &mut Vec<ParsedMenuItem>, detected_agents: &[(AiAgent, String)]) {
    for (agent, exe) in detected_agents {
        out.push(ParsedMenuItem::Entry {
            label: agent.display_name().to_string(),
            icon: TabIcon::from_agent(*agent),
            action: NewBufferMenuAction::TermProgram(exe.clone()),
        });
    }
}

/// Parse an optional user-configured `new-buffer-menu` Scheme list (or fall
/// back to the built-in default menu) and expand `'agents` + normalize
/// horizontal separators (stripping leading, trailing, and duplicate lines).
pub(crate) fn resolve_new_buffer_menu_rows(
    spec: Option<&[OptionValue]>,
    detected_agents: &[(AiAgent, String)],
) -> (Vec<NewBufferMenuRow>, Vec<NewBufferMenuAction>) {
    let mut parsed: Vec<ParsedMenuItem> = Vec::new();
    match spec {
        None => {
            parsed.push(ParsedMenuItem::Entry {
                label: "New Text Buffer".to_string(),
                icon: TabIcon::File,
                action: NewBufferMenuAction::NewEmptyBuffer,
            });
            parsed.push(ParsedMenuItem::Entry {
                label: "Terminal".to_string(),
                icon: TabIcon::Terminal,
                action: NewBufferMenuAction::Terminal,
            });
            parsed.push(ParsedMenuItem::Entry {
                label: "Spreadsheet".to_string(),
                icon: TabIcon::Grid,
                action: NewBufferMenuAction::NewGridBuffer,
            });
            parsed.push(ParsedMenuItem::Entry {
                label: "Writer".to_string(),
                icon: TabIcon::Prose,
                action: NewBufferMenuAction::NewProseBuffer,
            });
            parsed.push(ParsedMenuItem::Entry {
                label: "Scratch".to_string(),
                icon: TabIcon::Macros,
                action: NewBufferMenuAction::Scratch,
            });
            parsed.push(ParsedMenuItem::Separator);
            push_detected_agents(&mut parsed, detected_agents);
        }
        Some(items) => {
            for item in items {
                if let Some(tok) = opt_text(item) {
                    if is_separator_token(tok) {
                        parsed.push(ParsedMenuItem::Separator);
                    } else if is_agents_token(tok) {
                        push_detected_agents(&mut parsed, detected_agents);
                    }
                    continue;
                }
                match item {
                    OptionValue::List(elems) => match elems.as_slice() {
                        [only] => {
                            if let Some(tok) = opt_text(only) {
                                if is_separator_token(tok) {
                                    parsed.push(ParsedMenuItem::Separator);
                                } else if is_agents_token(tok) {
                                    push_detected_agents(&mut parsed, detected_agents);
                                }
                            }
                        }
                        [label_v, cmd_v] => {
                            if let (Some(label), Some(action)) =
                                (opt_text(label_v), parse_action_value(cmd_v, None))
                                && !label.trim().is_empty()
                            {
                                let icon = infer_icon_for_action(&action);
                                parsed.push(ParsedMenuItem::Entry {
                                    label: label.to_string(),
                                    icon,
                                    action,
                                });
                            }
                        }
                        [label_v, icon_v, cmd_v] => {
                            if let (Some(label), Some(action)) =
                                (opt_text(label_v), parse_action_value(cmd_v, None))
                                && !label.trim().is_empty()
                            {
                                let icon = opt_text(icon_v)
                                    .and_then(TabIcon::from_name)
                                    .unwrap_or_else(|| infer_icon_for_action(&action));
                                parsed.push(ParsedMenuItem::Entry {
                                    label: label.to_string(),
                                    icon,
                                    action,
                                });
                            }
                        }
                        [label_v, icon_v, cmd_v, arg_v, ..] => {
                            let arg = opt_text(arg_v).map(str::to_string);
                            if let (Some(label), Some(action)) =
                                (opt_text(label_v), parse_action_value(cmd_v, arg))
                                && !label.trim().is_empty()
                            {
                                let icon = opt_text(icon_v)
                                    .and_then(TabIcon::from_name)
                                    .unwrap_or_else(|| infer_icon_for_action(&action));
                                parsed.push(ParsedMenuItem::Entry {
                                    label: label.to_string(),
                                    icon,
                                    action,
                                });
                            }
                        }
                        _ => {}
                    },
                    OptionValue::Map(entries) => {
                        if let Some(kind) = map_lookup(entries, "type").and_then(opt_text) {
                            if is_separator_token(kind) {
                                parsed.push(ParsedMenuItem::Separator);
                                continue;
                            }
                            if is_agents_token(kind) {
                                push_detected_agents(&mut parsed, detected_agents);
                                continue;
                            }
                        }
                        let Some(label) = map_lookup(entries, "label")
                            .and_then(opt_text)
                            .filter(|s| !s.trim().is_empty())
                        else {
                            continue;
                        };
                        let action = if let Some(prog) =
                            map_lookup(entries, "program").and_then(opt_text)
                        {
                            let p = prog.trim();
                            (!p.is_empty()).then(|| NewBufferMenuAction::TermProgram(p.to_string()))
                        } else if let Some(cmd_v) = map_lookup(entries, "command") {
                            let arg = map_lookup(entries, "arg")
                                .and_then(opt_text)
                                .map(str::to_string);
                            parse_action_value(cmd_v, arg)
                        } else {
                            None
                        };
                        if let Some(action) = action {
                            let icon = map_lookup(entries, "icon")
                                .and_then(opt_text)
                                .and_then(TabIcon::from_name)
                                .unwrap_or_else(|| infer_icon_for_action(&action));
                            parsed.push(ParsedMenuItem::Entry {
                                label: label.to_string(),
                                icon,
                                action,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Normalize separators: strip leading, consecutive, and trailing dividers.
    let mut rows = Vec::new();
    let mut actions = Vec::new();
    let mut prev_was_separator = true;
    for entry in parsed {
        match entry {
            ParsedMenuItem::Separator => {
                if !prev_was_separator {
                    rows.push(NewBufferMenuRow::Separator);
                    prev_was_separator = true;
                }
            }
            ParsedMenuItem::Entry {
                label,
                icon,
                action,
            } => {
                let selectable_index = actions.len();
                actions.push(action.clone());
                rows.push(NewBufferMenuRow::Item {
                    label: label.into(),
                    icon,
                    selectable_index,
                    action,
                });
                prev_was_separator = false;
            }
        }
    }
    if matches!(rows.last(), Some(NewBufferMenuRow::Separator)) {
        rows.pop();
    }
    (rows, actions)
}

/// Connection status / kind of a section in the buffer switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSwitcherHostStatus {
    Local,
    Connected,
    Connecting,
    Offline,
    /// Collapsible bottom section holding local companion/internal special buffers.
    Special {
        expanded: bool,
        count: usize,
    },
}

/// Action executed when a selectable row in the buffer switcher is clicked or
/// chosen with Enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferSwitcherRowAction {
    SwitchLocal(String),
    OpenRemote {
        alias: String,
        remote_name: String,
    },
    SwitchLocalProxy(String),
    ConnectHost {
        alias: String,
        url: String,
        token: Option<String>,
        fingerprint: Option<String>,
    },
}

/// One row inside a host section of the buffer switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferSwitcherRow {
    pub label: SharedString,
    pub icon: Option<TabIcon>,
    pub dimmed: bool,
    pub modified: bool,
    pub unread: bool,
    pub active: bool,
    /// Index into the flattened selectable rows (`None` for non-interactive status lines).
    pub selectable_index: Option<usize>,
    pub action: Option<BufferSwitcherRowAction>,
}

/// One host section ("Default" or a remote multiplexer host) in the buffer switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferSwitcherGroup {
    /// `None` for the local computer, `Some(alias)` for a remote multiplexer host.
    pub host_alias: Option<String>,
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub status: BufferSwitcherHostStatus,
    /// True when any buffer in this section (even if collapsed) has an unread
    /// background completion.
    pub unread: bool,
    pub rows: Vec<BufferSwitcherRow>,
}

/// Render snapshot of the title-bar workspace/buffer switcher pill and popover.
#[derive(Debug, Clone)]
pub struct BufferSwitcherView {
    pub trigger_label: SharedString,
    pub trigger_subtitle: Option<SharedString>,
    pub trigger_remote: bool,
    /// True when any unfocused buffer has an unread background completion.
    pub trigger_unread: bool,
    pub open: bool,
    pub filter: String,
    pub cursor: usize,
    pub selected: Option<usize>,
    pub groups: Vec<BufferSwitcherGroup>,
    pub content_height: f32,
    pub max_viewport_height: f32,
    pub scroll_offset: f32,
}

/// Shorten a filesystem path by replacing the user's home directory prefix with `~`.
/// Walk upward from `dir` to find its enclosing project root, matching
/// `scheme/core.scm`'s `project-root-walk`:
/// - Outermost VCS marker (`.git` / `.hg`) wins over nested build-tool markers
///   (`.projectile`, `Cargo.toml`, `package.json`, `go.mod`).
/// - A `.git` file (linked worktree or submodule) stops the walk so it never
///   escapes into the enclosing checkout.
pub(super) fn resolve_project_root(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    if dir.as_os_str().is_empty() || crate::remote::is_remote(dir) {
        return None;
    }
    const VCS_MARKERS: [&str; 2] = [".git", ".hg"];
    const PROJECT_MARKERS: [&str; 6] = [
        ".git",
        ".hg",
        ".projectile",
        "Cargo.toml",
        "package.json",
        "go.mod",
    ];
    let mut cur = dir;
    let mut vcs_root: Option<std::path::PathBuf> = None;
    let mut nearest: Option<std::path::PathBuf> = None;
    loop {
        if VCS_MARKERS.iter().any(|m| cur.join(m).exists()) {
            vcs_root = Some(cur.to_path_buf());
        }
        if nearest.is_none() && PROJECT_MARKERS.iter().any(|m| cur.join(m).exists()) {
            nearest = Some(cur.to_path_buf());
        }
        let git_path = cur.join(".git");
        if git_path.exists() && !git_path.is_dir() {
            break;
        }
        match cur.parent() {
            Some(parent) if parent != cur && !parent.as_os_str().is_empty() => cur = parent,
            _ => break,
        }
    }
    vcs_root.or(nearest)
}

fn shorten_home_path(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_str = home.to_string_lossy();
        let home_trimmed = home_str.trim_end_matches(['/', '\\']);
        if !home_trimmed.is_empty() && raw.starts_with(home_trimmed) {
            let rest = &raw[home_trimmed.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') || rest.starts_with('\\') {
                return format!("~{rest}");
            }
        }
    }
    raw.into_owned()
}

/// Target buffer or workspace represented by a title-bar pill tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitlebarTabTarget {
    Workspace {
        id: u64,
    },
    Local {
        name: String,
    },
    Remote {
        alias: String,
        buf_id: u64,
        remote_name: String,
    },
    RemoteTabGroup {
        alias: String,
        group_id: u64,
    },
    LocalProxy {
        full_name: String,
        remote_name: String,
    },
}

/// One buffer/panel entry displayed in a title-bar tab's hover popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarTabBufferItem {
    pub title: SharedString,
    pub icon: TabIcon,
    pub active: bool,
    pub running: bool,
    pub unread: bool,
    pub pane_id: Option<usize>,
}

/// One pill tab rendered to the right of the main workspace switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarTab {
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub icon: TabIcon,
    /// Ordered panel icons (first buffer opened first). When `icons.len() >= 2`,
    /// rendered as a collapsed tilted stack.
    pub icons: Vec<TabIcon>,
    /// Buffers/panels inside this tab, shown in the hover popover.
    pub buffers: Vec<TitlebarTabBufferItem>,
    pub active: bool,
    pub modified: bool,
    pub unread: bool,
    pub dimmed: bool,
    pub target: TitlebarTabTarget,
}

/// Geometry for one selectable row inside the buffer switcher scroll area.
#[derive(Debug, Clone, Copy)]
struct SelectableSpan {
    header_top: f32,
    is_first_in_group: bool,
    row_top: f32,
    row_bottom: f32,
    active: bool,
}

/// Maximum scrollable viewport height (px) for the buffer switcher popover in a
/// window of height `window_height` when anchored `top_offset` px from the top.
pub(crate) fn buffer_switcher_max_viewport_height(window_height: f32, top_offset: f32) -> f32 {
    let chrome = top_offset + BUFFER_SWITCHER_SEARCH_HEIGHT + BUFFER_SWITCHER_CHROME_PADDING;
    let available = (window_height - chrome).max(BUFFER_SWITCHER_ROW_HEIGHT);
    available.min(BUFFER_SWITCHER_MAX_HEIGHT)
}

/// Compute total pixel height and per-selectable-row vertical spans for
/// `groups`. Shared between rendering, scrolling, and keyboard navigation so
/// pixel offsets never drift.
fn buffer_switcher_layout(groups: &[BufferSwitcherGroup]) -> (f32, Vec<SelectableSpan>) {
    let mut y = 0.0f32;
    let mut spans = Vec::new();
    for group in groups {
        let header_top = y;
        y += BUFFER_SWITCHER_HEADER_HEIGHT;
        let mut first_selectable = true;
        for row in &group.rows {
            let row_top = y;
            y += BUFFER_SWITCHER_ROW_HEIGHT;
            let row_bottom = y;
            if row.selectable_index.is_some() {
                spans.push(SelectableSpan {
                    header_top,
                    is_first_in_group: first_selectable,
                    row_top,
                    row_bottom,
                    active: row.active,
                });
                first_selectable = false;
            }
        }
        y += BUFFER_SWITCHER_GROUP_GAP;
    }
    (y, spans)
}

fn buffer_switcher_max_scroll(content_height: f32, viewport_height: f32) -> f32 {
    (content_height - viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT)).max(0.0)
}

impl Editor {
    // --- Built-in workspace / buffer switcher pill ---------------------------

    /// Refresh the cached saved multiplexer hosts from `hosts.json`.
    pub(crate) fn buffer_switcher_refresh_saved_hosts(&mut self) {
        self.buffer_switcher.saved_hosts = load_hosts(&multiplexer_state_dir());
    }

    fn buffer_switcher_fold(&mut self) {
        self.buffer_switcher.open = false;
        self.buffer_switcher.filter.clear();
        self.buffer_switcher.cursor = 0;
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
        self.buffer_switcher.special_expanded = false;
    }

    pub(super) fn new_buffer_menu_fold(&mut self) {
        self.new_buffer_menu.open = false;
        self.new_buffer_menu.selected = None;
        self.new_buffer_menu.target = NewBufferMenuTarget::NewWorkspaceTab;
        self.new_buffer_menu.opened_by_hold = false;
    }

    pub(super) fn buffer_switcher_fold_menu(&mut self) {
        self.buffer_switcher_fold();
        self.new_buffer_menu_fold();
    }

    /// Resolve the squircle [`TabIcon`] for a local or remote-proxy [`Document`].
    pub(super) fn tab_icon_for_doc(&self, doc: &Document) -> TabIcon {
        let is_terminal = buffers::is_terminal_doc(doc);
        let active_agent = if is_terminal && doc.remote.is_none() {
            self.terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .and_then(|t| t.active_agent())
        } else {
            None
        };
        let display_name = doc
            .remote
            .as_deref()
            .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        let is_prose = doc.prose.is_some()
            || super::multiplexer_client::is_prose_major_mode(doc.modes.major());
        let is_grid = doc.grid.is_some()
            || doc
                .remote
                .as_deref()
                .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Grid);
        let is_hex = doc.hex.is_some()
            || doc
                .remote
                .as_deref()
                .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Hex);
        resolve_tab_icon(TabIconInput {
            name: display_name,
            path: path_str.as_deref(),
            major_mode: doc.modes.major(),
            special_mode: doc.special.as_deref(),
            is_terminal,
            is_prose,
            is_grid,
            is_hex,
            active_agent,
            explicit_icon: doc.tab_icon.as_deref(),
        })
    }

    /// Resolve the squircle [`TabIcon`] for a remote multiplexer [`BufferSummary`].
    fn tab_icon_for_remote_summary(
        &self,
        summary: &crate::multiplexer::protocol::BufferSummary,
    ) -> TabIcon {
        let is_terminal = summary.kind == crate::multiplexer::BufferKind::Terminal
            || summary.special_mode.as_deref() == Some("term")
            || matches!(summary.major_mode.as_str(), "term" | "term-mode");
        let is_prose = super::multiplexer_client::is_prose_major_mode(&summary.major_mode);
        let is_grid = summary.kind == crate::multiplexer::BufferKind::Grid;
        let is_hex = summary.kind == crate::multiplexer::BufferKind::Hex;
        resolve_tab_icon(TabIconInput {
            name: &summary.name,
            path: summary.path.as_deref(),
            major_mode: &summary.major_mode,
            special_mode: summary.special_mode.as_deref(),
            is_terminal,
            is_prose,
            is_grid,
            is_hex,
            active_agent: None,
            explicit_icon: None,
        })
    }

    /// Resolve the squircle [`TabIcon`] for the buffer displayed in pane `pane_id`.
    pub(super) fn pane_tab_icon(&self, pane_id: usize) -> TabIcon {
        self.tab_icon_for_doc(self.pane_doc(pane_id))
    }

    /// Build the filtered host groups and selectable actions for the buffer
    /// switcher from the editor's live local buffers, active remote multiplexer
    /// connections, and cached saved remote hosts.
    fn buffer_switcher_groups(&self) -> (Vec<BufferSwitcherGroup>, Vec<BufferSwitcherRowAction>) {
        let needle = self.buffer_switcher.filter.trim().to_lowercase();
        let filtering = !needle.is_empty();
        let mut groups = Vec::new();
        let mut actions = Vec::new();

        let matches_filter = |host_label: &str, host_sub: Option<&str>, row_label: &str| {
            !filtering
                || row_label.to_lowercase().contains(&needle)
                || host_label.to_lowercase().contains(&needle)
                || host_sub.is_some_and(|s| s.to_lowercase().contains(&needle))
        };

        // 1. Default (local) tab group: Primary local buffers (files, grids,
        //    hex, terminals, and interactive first-class tool buffers).
        let local_label = local_computer_label();
        let mut local_docs: Vec<&Document> = self
            .docs()
            .filter(|d| d.remote.is_none() && doc_tab_tier(d) == BufferTabTier::Primary)
            .collect();
        local_docs.sort_by_key(|d| d.id);

        let mut local_rows = Vec::new();
        let mut local_unread = false;
        for doc in local_docs {
            if doc.has_unread_completion {
                local_unread = true;
            }
            if matches_filter(local_label, None, &doc.name) {
                let sel_idx = actions.len();
                actions.push(BufferSwitcherRowAction::SwitchLocal(doc.name.clone()));
                local_rows.push(BufferSwitcherRow {
                    label: doc.name.clone().into(),
                    icon: Some(self.tab_icon_for_doc(doc)),
                    dimmed: false,
                    modified: doc.modified,
                    unread: doc.has_unread_completion,
                    active: doc.id == self.active.id,
                    selectable_index: Some(sel_idx),
                    action: Some(BufferSwitcherRowAction::SwitchLocal(doc.name.clone())),
                });
            }
        }
        if local_rows.is_empty() && !filtering {
            local_rows.push(BufferSwitcherRow {
                label: SharedString::from("No open buffers"),
                icon: None,
                dimmed: true,
                modified: false,
                unread: false,
                active: false,
                selectable_index: None,
                action: None,
            });
        }
        if !local_rows.is_empty() {
            groups.push(BufferSwitcherGroup {
                host_alias: None,
                label: SharedString::from(local_label),
                subtitle: None,
                status: BufferSwitcherHostStatus::Local,
                unread: local_unread,
                rows: local_rows,
            });
        }

        // 2. Remote multiplexer hosts (connected, connecting, saved/offline, and
        //    any host that still has locally-open proxy buffers).
        let mut remote_docs_by_host: BTreeMap<String, Vec<&Document>> = BTreeMap::new();
        for doc in self.docs() {
            if let Some(remote) = doc.remote.as_deref() {
                remote_docs_by_host
                    .entry(remote.host_alias.clone())
                    .or_default()
                    .push(doc);
            }
        }
        for docs in remote_docs_by_host.values_mut() {
            docs.sort_by_key(|d| d.id);
        }

        let mut host_aliases: Vec<String> = Vec::new();
        let mut seen_aliases: HashSet<String> = HashSet::new();
        for alias in self.multiplexer_clients.connections.keys() {
            if seen_aliases.insert(alias.clone()) {
                host_aliases.push(alias.clone());
            }
        }
        for saved in &self.buffer_switcher.saved_hosts {
            if seen_aliases.insert(saved.alias.clone()) {
                host_aliases.push(saved.alias.clone());
            }
        }
        for alias in remote_docs_by_host.keys() {
            if seen_aliases.insert(alias.clone()) {
                host_aliases.push(alias.clone());
            }
        }
        host_aliases.sort_by_key(|a| a.to_lowercase());

        let active_remote = self.active.remote.as_deref().map(|r| {
            (
                r.host_alias.as_str(),
                r.remote_buf_id,
                r.remote_name.as_str(),
            )
        });

        for alias in host_aliases {
            let conn = self.multiplexer_clients.connections.get(&alias);
            let saved = self
                .buffer_switcher
                .saved_hosts
                .iter()
                .find(|h| h.alias == alias);
            let url_opt = conn
                .map(|c| c.url.as_str())
                .or_else(|| saved.map(|s| s.url.as_str()));
            let host_sub = url_opt
                .map(host_display_from_url)
                .filter(|s| !s.is_empty() && s != &alias);

            let status = match conn {
                Some(c) if c.connected => BufferSwitcherHostStatus::Connected,
                Some(c) if c.last_error.is_none() => BufferSwitcherHostStatus::Connecting,
                _ => BufferSwitcherHostStatus::Offline,
            };

            let mut rows = Vec::new();
            let mut seen_remote_ids: HashSet<u64> = HashSet::new();

            if let Some(c) = conn
                && c.connected
            {
                let mut buffers = c.remote_buffers.clone();
                buffers.sort_by_key(|b| b.buf_id);
                for summary in buffers {
                    seen_remote_ids.insert(summary.buf_id);
                    let tier = remote_summary_tab_tier(&summary);
                    if tier == BufferTabTier::Placeholder
                        || (!filtering && tier != BufferTabTier::Primary)
                    {
                        continue;
                    }
                    if matches_filter(&alias, host_sub.as_deref(), &summary.name) {
                        let is_active = active_remote.is_some_and(|(a, bid, rname)| {
                            a == alias && (bid == summary.buf_id || rname == summary.name)
                        });
                        let icon = self.tab_icon_for_remote_summary(&summary);
                        let action = BufferSwitcherRowAction::OpenRemote {
                            alias: alias.clone(),
                            remote_name: summary.name.clone(),
                        };
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: summary.name.into(),
                            icon: Some(icon),
                            dimmed: tier != BufferTabTier::Primary,
                            modified: summary.modified,
                            unread: false,
                            active: is_active,
                            selectable_index: Some(sel_idx),
                            action: Some(action),
                        });
                    }
                }
            }

            // Include any locally-open proxy buffers for this host that were
            // not already listed above (e.g. while the host is reconnecting/offline).
            if let Some(proxy_docs) = remote_docs_by_host.get(&alias) {
                for doc in proxy_docs {
                    let Some(remote) = doc.remote.as_deref() else {
                        continue;
                    };
                    if seen_remote_ids.contains(&remote.remote_buf_id) {
                        continue;
                    }
                    let tier = doc_tab_tier(doc);
                    if tier == BufferTabTier::Placeholder
                        || (!filtering && tier != BufferTabTier::Primary)
                    {
                        continue;
                    }
                    if matches_filter(&alias, host_sub.as_deref(), &remote.remote_name) {
                        let action = BufferSwitcherRowAction::SwitchLocalProxy(doc.name.clone());
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: remote.remote_name.clone().into(),
                            icon: Some(self.tab_icon_for_doc(doc)),
                            dimmed: remote.disconnected
                                || status != BufferSwitcherHostStatus::Connected
                                || tier != BufferTabTier::Primary,
                            modified: doc.modified,
                            unread: doc.has_unread_completion,
                            active: doc.id == self.active.id,
                            selectable_index: Some(sel_idx),
                            action: Some(action),
                        });
                    }
                }
            }

            if rows.is_empty() {
                match status {
                    BufferSwitcherHostStatus::Connected => {
                        if !filtering {
                            rows.push(BufferSwitcherRow {
                                label: SharedString::from("No shared buffers"),
                                icon: None,
                                dimmed: true,
                                modified: false,
                                unread: false,
                                active: false,
                                selectable_index: None,
                                action: None,
                            });
                        }
                    }
                    BufferSwitcherHostStatus::Connecting => {
                        if matches_filter(&alias, host_sub.as_deref(), "Connecting") {
                            rows.push(BufferSwitcherRow {
                                label: SharedString::from("Connecting…"),
                                icon: None,
                                dimmed: true,
                                modified: false,
                                unread: false,
                                active: false,
                                selectable_index: None,
                                action: None,
                            });
                        }
                    }
                    BufferSwitcherHostStatus::Offline => {
                        if matches_filter(&alias, host_sub.as_deref(), "Offline") {
                            if let Some(url) = url_opt {
                                let action = BufferSwitcherRowAction::ConnectHost {
                                    alias: alias.clone(),
                                    url: url.to_string(),
                                    token: saved.and_then(|s| s.token.clone()),
                                    fingerprint: saved.and_then(|s| s.cert_fingerprint.clone()),
                                };
                                let sel_idx = actions.len();
                                actions.push(action.clone());
                                rows.push(BufferSwitcherRow {
                                    label: SharedString::from("Offline"),
                                    icon: None,
                                    dimmed: true,
                                    modified: false,
                                    unread: false,
                                    active: false,
                                    selectable_index: Some(sel_idx),
                                    action: Some(action),
                                });
                            } else {
                                rows.push(BufferSwitcherRow {
                                    label: SharedString::from("Offline"),
                                    icon: None,
                                    dimmed: true,
                                    modified: false,
                                    unread: false,
                                    active: false,
                                    selectable_index: None,
                                    action: None,
                                });
                            }
                        }
                    }
                    BufferSwitcherHostStatus::Local | BufferSwitcherHostStatus::Special { .. } => {}
                }
            }

            if !rows.is_empty() {
                let group_unread = rows.iter().any(|r| r.unread);
                groups.push(BufferSwitcherGroup {
                    host_alias: Some(alias.clone()),
                    label: alias.into(),
                    subtitle: host_sub.map(SharedString::from),
                    status,
                    unread: group_unread,
                    rows,
                });
            }
        }

        // 3. Collapsible "Special" section for local companion & internal
        //    buffers (`*scratch*`, `*Messages*`, `*Help*`, `*compilation*`,
        //    etc.), excluding the disposable `*welcome*` placeholder. Always
        //    searched and auto-expanded when filtering.
        let mut special_docs: Vec<&Document> = self
            .docs()
            .filter(|d| {
                d.remote.is_none()
                    && matches!(
                        doc_tab_tier(d),
                        BufferTabTier::Companion | BufferTabTier::Internal
                    )
            })
            .collect();
        special_docs.sort_by_key(|d| d.id);
        let special_unread = special_docs.iter().any(|d| d.has_unread_completion);

        if filtering {
            let mut special_rows = Vec::new();
            for doc in special_docs {
                if matches_filter("Special", None, &doc.name) {
                    let sel_idx = actions.len();
                    actions.push(BufferSwitcherRowAction::SwitchLocal(doc.name.clone()));
                    special_rows.push(BufferSwitcherRow {
                        label: doc.name.clone().into(),
                        icon: Some(self.tab_icon_for_doc(doc)),
                        dimmed: false,
                        modified: doc.modified,
                        unread: doc.has_unread_completion,
                        active: doc.id == self.active.id,
                        selectable_index: Some(sel_idx),
                        action: Some(BufferSwitcherRowAction::SwitchLocal(doc.name.clone())),
                    });
                }
            }
            if !special_rows.is_empty() {
                let count = special_rows.len();
                let filtered_unread = special_rows.iter().any(|r| r.unread);
                groups.push(BufferSwitcherGroup {
                    host_alias: None,
                    label: SharedString::from("Special"),
                    subtitle: None,
                    status: BufferSwitcherHostStatus::Special {
                        expanded: true,
                        count,
                    },
                    unread: filtered_unread,
                    rows: special_rows,
                });
            }
        } else if !special_docs.is_empty() {
            let count = special_docs.len();
            let expanded = self.buffer_switcher.special_expanded;
            let mut special_rows = Vec::new();
            if expanded {
                for doc in special_docs {
                    let sel_idx = actions.len();
                    actions.push(BufferSwitcherRowAction::SwitchLocal(doc.name.clone()));
                    special_rows.push(BufferSwitcherRow {
                        label: doc.name.clone().into(),
                        icon: Some(self.tab_icon_for_doc(doc)),
                        dimmed: false,
                        modified: doc.modified,
                        unread: doc.has_unread_completion,
                        active: doc.id == self.active.id,
                        selectable_index: Some(sel_idx),
                        action: Some(BufferSwitcherRowAction::SwitchLocal(doc.name.clone())),
                    });
                }
            }
            groups.push(BufferSwitcherGroup {
                host_alias: None,
                label: SharedString::from("Special"),
                subtitle: None,
                status: BufferSwitcherHostStatus::Special { expanded, count },
                unread: special_unread,
                rows: special_rows,
            });
        }

        (groups, actions)
    }

    /// Render snapshot of the title-bar workspace/buffer switcher pill + popover.
    ///
    /// The trigger pill displays the active tab group/host ("Default" when a
    /// local buffer is active, or the remote host alias
    /// plus optional host subtitle when a remote host buffer is active). Individual
    /// buffers for that host appear as pill tabs to the right (see [`Self::titlebar_tabs`]).
    pub fn buffer_switcher_view(&self, max_viewport_height: f32) -> BufferSwitcherView {
        let max_viewport_height = max_viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT);
        self.buffer_switcher_max_viewport_height
            .set(max_viewport_height);

        let (trigger_label, trigger_subtitle, trigger_remote) =
            if let Some(remote) = self.active.remote.as_deref() {
                let host_sub = self
                    .multiplexer_clients
                    .connections
                    .get(&remote.host_alias)
                    .map(|c| host_display_from_url(&c.url))
                    .or_else(|| {
                        self.buffer_switcher
                            .saved_hosts
                            .iter()
                            .find(|h| h.alias == remote.host_alias)
                            .map(|h| host_display_from_url(&h.url))
                    })
                    .filter(|s| !s.is_empty() && s != &remote.host_alias);
                (
                    SharedString::from(remote.host_alias.clone()),
                    host_sub.map(SharedString::from),
                    true,
                )
            } else {
                (SharedString::from(local_computer_label()), None, false)
            };

        let trigger_unread = self.docs().any(|d| d.has_unread_completion);

        if !self.buffer_switcher.open {
            return BufferSwitcherView {
                trigger_label,
                trigger_subtitle,
                trigger_remote,
                trigger_unread,
                open: false,
                filter: String::new(),
                cursor: 0,
                selected: None,
                groups: Vec::new(),
                content_height: 0.0,
                max_viewport_height,
                scroll_offset: 0.0,
            };
        }

        let (groups, actions) = self.buffer_switcher_groups();
        let (content_height, _spans) = buffer_switcher_layout(&groups);
        let max_scroll = buffer_switcher_max_scroll(content_height, max_viewport_height);
        let selected = if actions.is_empty() {
            None
        } else {
            self.buffer_switcher
                .selected
                .map(|s| s.min(actions.len() - 1))
        };

        BufferSwitcherView {
            trigger_label,
            trigger_subtitle,
            trigger_remote,
            trigger_unread,
            open: true,
            filter: self.buffer_switcher.filter.clone(),
            cursor: self
                .buffer_switcher
                .cursor
                .min(self.buffer_switcher.filter.chars().count()),
            selected,
            groups,
            content_height,
            max_viewport_height,
            scroll_offset: self.buffer_switcher.scroll_offset.clamp(0.0, max_scroll),
        }
    }

    /// Directory associated with `doc` (terminal CWD or file's parent directory).
    pub(super) fn doc_directory(&self, doc: &Document) -> Option<std::path::PathBuf> {
        if buffers::is_terminal_doc(doc)
            && doc.remote.is_none()
            && let Some(cwd) = self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .and_then(|t| t.cwd.clone())
        {
            return Some(cwd);
        }
        doc.path
            .as_deref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
    }

    /// Local directory associated with `doc` and whether it came from a live
    /// embedded terminal (`true`) vs. a local file buffer (`false`). Returns
    /// `None` for remote multiplexer proxies, remote `/ssh:` paths, and
    /// fileless buffers.
    pub(super) fn doc_directory_source(
        &self,
        doc: &Document,
    ) -> Option<(std::path::PathBuf, bool)> {
        if doc.remote.is_some() {
            return None;
        }
        if buffers::is_terminal_doc(doc) {
            return self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .and_then(|t| t.cwd.clone())
                .filter(|p| !p.as_os_str().is_empty())
                .map(|cwd| (cwd, true));
        }
        let path = doc.path.as_deref()?;
        if crate::remote::is_remote(path) {
            return None;
        }
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| (p.to_path_buf(), false))
    }

    /// Local directory for the currently active workspace tab group, along
    /// with whether it came from a live terminal (`true`) or a file (`false`).
    /// Prefers the focused buffer, then falls back to sibling panes in the
    /// active tab group using the same `(BufferTabTier, pane.id)` priority as
    /// `titlebar_tabs()`. Performs no filesystem syscalls so it is safe to
    /// call on every `publish_point()`.
    pub(super) fn active_tab_group_directory_source(&self) -> Option<(std::path::PathBuf, bool)> {
        if !self.active_workspace_host().is_local() {
            return None;
        }
        if let Some(src) = self.doc_directory_source(&self.active) {
            return Some(src);
        }
        let mut ordered: Vec<(usize, &Document, BufferTabTier)> = self
            .panes
            .iter()
            .filter_map(|p| {
                let doc = self.doc_by_name(&p.buffer)?;
                if doc.remote.is_some() {
                    return None;
                }
                Some((p.id, doc, doc_tab_tier(doc)))
            })
            .collect();
        let has_non_placeholder = ordered
            .iter()
            .any(|(_, _, tier)| *tier != BufferTabTier::Placeholder);
        if has_non_placeholder {
            ordered.retain(|(_, _, tier)| *tier != BufferTabTier::Placeholder);
        }
        ordered.sort_by_key(|(pid, _, tier)| (*tier, *pid));
        ordered
            .into_iter()
            .find_map(|(_, doc, _)| self.doc_directory_source(doc))
    }

    /// Preferred starting directory for a new local terminal created inside
    /// the active tab group: preserves a live terminal's exact CWD, or
    /// resolves a file's parent directory to its enclosing project root (else
    /// the parent directory itself).
    pub(super) fn active_tab_group_terminal_directory(&self) -> Option<std::path::PathBuf> {
        let (dir, is_terminal) = self.active_tab_group_directory_source()?;
        if is_terminal {
            Some(dir)
        } else {
            Some(resolve_project_root(&dir).unwrap_or(dir))
        }
    }

    /// Whether `doc` currently has an active running command or subprocess.
    pub(super) fn doc_is_running(&self, doc: &Document) -> bool {
        if buffers::is_terminal_doc(doc) && doc.remote.is_none() {
            return self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .is_some_and(crate::terminal::Terminal::is_running_activity);
        }
        self.has_running_process_for_buffer(&doc.name)
    }

    /// Build a hover-popover entry for `doc`.
    fn tab_buffer_item_for_doc(
        &self,
        doc: &Document,
        active: bool,
        pane_id: Option<usize>,
    ) -> TitlebarTabBufferItem {
        let icon = self.tab_icon_for_doc(doc);
        let display_name = doc
            .remote
            .as_deref()
            .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
        TitlebarTabBufferItem {
            title: SharedString::from(display_name.to_string()),
            icon,
            active,
            running: self.doc_is_running(doc),
            unread: doc.has_unread_completion,
            pane_id,
        }
    }

    /// Publishable workspace tab-group snapshots for Scheme (`(tab-groups)`),
    /// matching the title-bar tab group labels and pane ordering.
    ///
    /// - In single-workspace, single-pane mode, returns a single `"Default"`
    ///   group containing all open local buffers (active buffer first).
    /// - When multiple workspace tab groups or split panes exist, returns one
    ///   entry per workspace tab group with its title-bar label (disambiguated
    ///   with `" (2)"`, … on duplicates) and its panes' live buffers in pane
    ///   creation order.
    pub(in crate::editor) fn tab_group_snapshots(&self) -> Vec<crate::script::TabGroupSnap> {
        let local_count = self.local_workspace_tab_count();
        if local_count == 0 {
            return Vec::new();
        }
        let single_pane_single_ws =
            local_count == 1 && self.active_workspace_host().is_local() && self.panes.len() == 1;
        if single_pane_single_ws {
            let buffers: Vec<String> = self
                .docs()
                .filter(|d| d.remote.is_none())
                .map(|d| d.name.clone())
                .collect();
            let first_local_id = self
                .workspace_tabs
                .iter()
                .find(|w| w.host.is_local())
                .map(|w| w.id)
                .unwrap_or(1);
            return vec![crate::script::TabGroupSnap {
                id: first_local_id,
                label: local_computer_label().to_string(),
                active: true,
                buffers,
            }];
        }

        let mut raw_groups: Vec<(u64, String, bool, Vec<String>)> = Vec::with_capacity(local_count);
        let mut label_counts: HashMap<String, usize> = HashMap::new();

        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws.host.is_remote() {
                continue;
            }
            let is_active_ws = ws_idx == self.active_workspace_idx;
            let panes_slice = if is_active_ws { &self.panes } else { &ws.panes };
            if panes_slice.is_empty() {
                continue;
            }
            let mut ordered_panes: Vec<(&Pane, &Document, BufferTabTier)> = panes_slice
                .iter()
                .filter_map(|p| {
                    let doc = self.doc_by_name(&p.buffer)?;
                    if doc.remote.is_some() {
                        return None;
                    }
                    Some((p, doc, doc_tab_tier(doc)))
                })
                .collect();
            if ordered_panes.is_empty() {
                continue;
            }
            ordered_panes.sort_by_key(|(p, _, _)| p.id);

            let has_non_placeholder = ordered_panes
                .iter()
                .any(|(_, _, tier)| *tier != BufferTabTier::Placeholder);
            let visible_panes: Vec<(&Pane, &Document, BufferTabTier)> = if has_non_placeholder {
                ordered_panes
                    .into_iter()
                    .filter(|(_, _, tier)| *tier != BufferTabTier::Placeholder)
                    .collect()
            } else {
                ordered_panes
            };

            let mut buffers: Vec<String> = Vec::with_capacity(visible_panes.len());
            for (_, doc, _) in &visible_panes {
                if !buffers.contains(&doc.name) {
                    buffers.push(doc.name.clone());
                }
            }

            let mut prioritized = visible_panes.clone();
            prioritized.sort_by_key(|(p, _, tier)| (*tier, p.id));
            let first_dir = prioritized
                .iter()
                .find_map(|(_, doc, _)| self.doc_directory(doc));
            let lead_doc = prioritized[0].1;
            let label = if visible_panes.len() >= 2 {
                if let Some(dir) = &first_dir {
                    dir.file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| lead_doc.name.clone())
                } else {
                    lead_doc.name.clone()
                }
            } else {
                lead_doc.name.clone()
            };

            *label_counts.entry(label.clone()).or_insert(0) += 1;
            raw_groups.push((ws.id, label, is_active_ws, buffers));
        }

        let mut seen: HashMap<String, usize> = HashMap::new();
        raw_groups
            .into_iter()
            .map(|(id, base_label, active, buffers)| {
                let count = label_counts.get(&base_label).copied().unwrap_or(1);
                let label = if count > 1 {
                    let n = seen.entry(base_label.clone()).or_insert(0);
                    *n += 1;
                    if *n == 1 {
                        base_label
                    } else {
                        format!("{base_label} ({n})")
                    }
                } else {
                    base_label
                };
                crate::script::TabGroupSnap {
                    id,
                    label,
                    active,
                    buffers,
                }
            })
            .collect()
    }

    /// Ordered workspace / buffer pill tabs for the currently active host:
    /// - When a local buffer is selected, each multi-panel workspace collapses
    ///   all of its panels into one workspace tab (with stacked tilted icons in
    ///   pane-creation order and a hover popover listing every panel). Single-pane
    ///   workspaces and any unattached non-special local buffers appear stably
    ///   alongside them.
    /// - When a remote host buffer is selected, returns only that remote host's
    ///   buffers (connected host's shared buffers ordered by `buf_id`, plus any
    ///   locally-open proxy buffers for that host not already listed).
    pub fn titlebar_tabs(&self) -> Vec<TitlebarTab> {
        if let Some(active_remote) = self.active.remote.as_deref() {
            let alias = &active_remote.host_alias;
            let conn = self.multiplexer_clients.connections.get(alias);
            let connected = conn.is_some_and(|c| c.connected);

            // When the connected remote host advertises structured tab groups
            // (multiple tab groups or any multi-pane split tab group), render
            // one pill tab per remote tab group with stacked icons, directory
            // label/subtitle, and a hover popover listing every pane — matching
            // local multi-pane/multi-workspace mode.
            if let Some(c) = conn
                && c.connected
                && c.has_structured_tab_groups()
            {
                let active_remote_gid = self
                    .active_remote_tab_group()
                    .filter(|(a, _)| *a == alias.as_str())
                    .map(|(_, gid)| gid);
                let fallback_active_gid = if active_remote_gid.is_none() {
                    c.remote_tab_groups
                        .iter()
                        .filter(|g| {
                            g.layout
                                .find_buffer_pane(active_remote.remote_buf_id)
                                .is_some()
                        })
                        .min_by_key(|g| !g.active)
                        .map(|g| g.id)
                } else {
                    None
                };

                let mut tabs = Vec::new();
                for group in &c.remote_tab_groups {
                    let mut leaves = group.layout.leaves();
                    leaves.sort_by_key(|&(pid, _)| pid);

                    let ordered_panes: Vec<(
                        usize,
                        &crate::multiplexer::protocol::BufferSummary,
                        Option<&Document>,
                        BufferTabTier,
                    )> = leaves
                        .into_iter()
                        .filter_map(|(pid, bid)| {
                            let summary = c.remote_buffers.iter().find(|b| b.buf_id == bid)?;
                            let proxy = self.docs().find(|d| {
                                d.remote.as_deref().is_some_and(|r| {
                                    r.host_alias == *alias && r.remote_buf_id == bid
                                })
                            });
                            let tier = proxy
                                .map(doc_tab_tier)
                                .unwrap_or_else(|| remote_summary_tab_tier(summary));
                            Some((pid, summary, proxy, tier))
                        })
                        .collect();
                    if ordered_panes.is_empty() {
                        continue;
                    }

                    let has_non_placeholder = ordered_panes
                        .iter()
                        .any(|(_, _, _, tier)| *tier != BufferTabTier::Placeholder);
                    let visible_panes: Vec<_> = if has_non_placeholder {
                        ordered_panes
                            .into_iter()
                            .filter(|(_, _, _, tier)| *tier != BufferTabTier::Placeholder)
                            .collect()
                    } else {
                        ordered_panes
                    };

                    let any_primary = visible_panes
                        .iter()
                        .any(|(_, _, _, tier)| *tier == BufferTabTier::Primary);
                    let any_non_placeholder = visible_panes
                        .iter()
                        .any(|(_, _, _, tier)| *tier != BufferTabTier::Placeholder);
                    if !any_primary && !(group.show_non_primary && any_non_placeholder) {
                        continue;
                    }

                    let is_active_group = active_remote_gid
                        .or(fallback_active_gid)
                        .is_some_and(|gid| gid == group.id);

                    let materialized_selected = self
                        .workspace_tabs
                        .iter()
                        .enumerate()
                        .find(|(_, w)| w.host.matches_remote_group(alias, group.id))
                        .map(|(ws_idx, ws)| {
                            if ws_idx == self.active_workspace_idx {
                                self.selected_pane
                            } else {
                                ws.selected_pane
                            }
                        });
                    let focused_pane_id = materialized_selected
                        .filter(|pid| visible_panes.iter().any(|(p, _, _, _)| p == pid))
                        .or_else(|| {
                            (is_active_group && active_remote_gid.is_none()).then(|| {
                                visible_panes
                                    .iter()
                                    .find(|(_, s, _, _)| s.buf_id == active_remote.remote_buf_id)
                                    .map(|(p, _, _, _)| *p)
                            })?
                        })
                        .unwrap_or(group.selected_pane);

                    let mut items = Vec::with_capacity(visible_panes.len());
                    let mut any_modified = false;
                    let mut any_unread = false;
                    for &(pid, summary, proxy, _) in &visible_panes {
                        let modified = proxy.map_or(summary.modified, |d| d.modified);
                        let unread = proxy.is_some_and(|d| d.has_unread_completion);
                        if modified {
                            any_modified = true;
                        }
                        if unread {
                            any_unread = true;
                        }
                        let icon = proxy
                            .map(|d| self.tab_icon_for_doc(d))
                            .unwrap_or_else(|| self.tab_icon_for_remote_summary(summary));
                        items.push(TitlebarTabBufferItem {
                            title: SharedString::from(summary.name.clone()),
                            icon,
                            active: pid == focused_pane_id,
                            running: proxy.is_some_and(|d| self.doc_is_running(d)),
                            unread,
                            pane_id: Some(pid),
                        });
                    }

                    let mut prioritized = visible_panes.clone();
                    prioritized.sort_by_key(|&(pid, _, _, tier)| (tier, pid));

                    let mut icon_order = visible_panes.clone();
                    icon_order
                        .sort_by_key(|&(pid, _, _, tier)| (pid != focused_pane_id, tier, pid));
                    let icons: Vec<TabIcon> = icon_order
                        .iter()
                        .take(2)
                        .map(|&(_, summary, proxy, _)| {
                            proxy
                                .map(|d| self.tab_icon_for_doc(d))
                                .unwrap_or_else(|| self.tab_icon_for_remote_summary(summary))
                        })
                        .collect();

                    let dir_path: Option<std::path::PathBuf> = group
                        .directory
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from)
                        .or_else(|| {
                            prioritized.iter().find_map(|(_, s, _, _)| {
                                s.path
                                    .as_deref()
                                    .and_then(|p| std::path::Path::new(p).parent())
                                    .filter(|p| !p.as_os_str().is_empty())
                                    .map(std::path::Path::to_path_buf)
                            })
                        });

                    let primary_icon = icons.first().copied().unwrap_or(TabIcon::File);
                    let lead_name = &prioritized[0].1.name;
                    let (label, subtitle) = if visible_panes.len() >= 2 {
                        if let Some(dir) = &dir_path {
                            let folder = dir
                                .file_name()
                                .and_then(|n| n.to_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| lead_name.clone());
                            (
                                SharedString::from(folder),
                                Some(SharedString::from(shorten_home_path(dir))),
                            )
                        } else {
                            (
                                SharedString::from(lead_name.clone()),
                                Some(SharedString::from(format!(
                                    "{} panels",
                                    visible_panes.len()
                                ))),
                            )
                        }
                    } else {
                        (SharedString::from(lead_name.clone()), None)
                    };

                    tabs.push(TitlebarTab {
                        label,
                        subtitle,
                        icon: primary_icon,
                        icons,
                        buffers: items,
                        active: is_active_group,
                        modified: any_modified,
                        unread: any_unread,
                        dimmed: false,
                        target: TitlebarTabTarget::RemoteTabGroup {
                            alias: alias.clone(),
                            group_id: group.id,
                        },
                    });
                }

                // If the client is actively viewing an unattached Primary remote
                // buffer not belonging to any remote tab group (e.g. a background
                // host buffer opened from the switcher), surface it as an active
                // tab pill instead of showing zero active tabs.
                if active_remote_gid.is_none()
                    && fallback_active_gid.is_none()
                    && doc_tab_tier(&self.active) == BufferTabTier::Primary
                {
                    let icon = self.tab_icon_for_doc(&self.active);
                    let item = self.tab_buffer_item_for_doc(&self.active, true, None);
                    tabs.push(TitlebarTab {
                        label: active_remote.remote_name.clone().into(),
                        subtitle: None,
                        icon,
                        icons: vec![icon],
                        buffers: vec![item],
                        active: true,
                        modified: self.active.modified,
                        unread: self.active.has_unread_completion,
                        dimmed: active_remote.disconnected || !connected,
                        target: TitlebarTabTarget::Remote {
                            alias: alias.clone(),
                            buf_id: active_remote.remote_buf_id,
                            remote_name: active_remote.remote_name.clone(),
                        },
                    });
                }

                return tabs;
            }

            let mut tabs = Vec::new();
            let mut seen_remote_ids: HashSet<u64> = HashSet::new();

            if let Some(c) = conn
                && c.connected
            {
                let mut buffers = c.remote_buffers.clone();
                buffers.sort_by_key(|b| b.buf_id);
                for summary in buffers {
                    seen_remote_ids.insert(summary.buf_id);
                    if remote_summary_tab_tier(&summary) != BufferTabTier::Primary {
                        continue;
                    }
                    let icon = self.tab_icon_for_remote_summary(&summary);
                    let is_active = active_remote.remote_buf_id == summary.buf_id
                        || active_remote.remote_name == summary.name;
                    let item = TitlebarTabBufferItem {
                        title: SharedString::from(summary.name.clone()),
                        icon,
                        active: is_active,
                        running: false,
                        unread: false,
                        pane_id: None,
                    };
                    tabs.push(TitlebarTab {
                        label: summary.name.clone().into(),
                        subtitle: None,
                        icon,
                        icons: vec![icon],
                        buffers: vec![item],
                        active: is_active,
                        modified: summary.modified,
                        unread: false,
                        dimmed: false,
                        target: TitlebarTabTarget::Remote {
                            alias: alias.clone(),
                            buf_id: summary.buf_id,
                            remote_name: summary.name,
                        },
                    });
                }
            }

            let mut proxy_docs: Vec<&Document> = self
                .docs()
                .filter(|d| {
                    doc_tab_tier(d) == BufferTabTier::Primary
                        && d.remote.as_deref().is_some_and(|r| {
                            r.host_alias == *alias && !seen_remote_ids.contains(&r.remote_buf_id)
                        })
                })
                .collect();
            proxy_docs.sort_by_key(|d| d.id);
            for doc in proxy_docs {
                let Some(remote) = doc.remote.as_deref() else {
                    continue;
                };
                let icon = self.tab_icon_for_doc(doc);
                let is_active = doc.id == self.active.id;
                let item = self.tab_buffer_item_for_doc(doc, is_active, None);
                tabs.push(TitlebarTab {
                    label: remote.remote_name.clone().into(),
                    subtitle: None,
                    icon,
                    icons: vec![icon],
                    buffers: vec![item],
                    active: is_active,
                    modified: doc.modified,
                    unread: doc.has_unread_completion,
                    dimmed: remote.disconnected || !connected,
                    target: TitlebarTabTarget::LocalProxy {
                        full_name: doc.name.clone(),
                        remote_name: remote.remote_name.clone(),
                    },
                });
            }

            tabs
        } else {
            // Simple single-workspace, single-pane mode: preserve stable
            // document-id ordering across open Primary local buffers (files,
            // grids, hex, terminals, and interactive first-class tools).
            let single_pane_single_ws = self.local_workspace_tab_count() == 1
                && self.active_workspace_host().is_local()
                && self.panes.len() == 1;
            if single_pane_single_ws {
                let mut local_docs: Vec<&Document> = self
                    .docs()
                    .filter(|d| d.remote.is_none() && doc_tab_tier(d) == BufferTabTier::Primary)
                    .collect();
                local_docs.sort_by_key(|d| d.id);
                return local_docs
                    .into_iter()
                    .map(|doc| {
                        let icon = self.tab_icon_for_doc(doc);
                        let is_active = doc.id == self.active.id;
                        let item = self.tab_buffer_item_for_doc(doc, is_active, None);
                        TitlebarTab {
                            label: doc.name.clone().into(),
                            subtitle: None,
                            icon,
                            icons: vec![icon],
                            buffers: vec![item],
                            active: is_active,
                            modified: doc.modified,
                            unread: doc.has_unread_completion,
                            dimmed: false,
                            target: TitlebarTabTarget::Local {
                                name: doc.name.clone(),
                            },
                        }
                    })
                    .collect();
            }

            // Multi-panel workspace or multi-workspace mode: each workspace tab
            // represents all real panels in its view. Primary panes take
            // priority over companion/internal panes for the top stacked icon,
            // workspace directory, and fallback label; the disposable `*welcome*`
            // placeholder is omitted whenever any real pane is present.
            let mut tabs = Vec::new();

            for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
                if ws.host.is_remote() {
                    continue;
                }
                let is_active_ws = ws_idx == self.active_workspace_idx;
                let (panes_slice, selected_pane) = if is_active_ws {
                    (&self.panes, self.selected_pane)
                } else {
                    (&ws.panes, ws.selected_pane)
                };
                if panes_slice.is_empty() {
                    continue;
                }
                let mut ordered_panes: Vec<(&Pane, &Document, BufferTabTier)> = panes_slice
                    .iter()
                    .filter_map(|p| {
                        let doc = self.doc_by_name(&p.buffer).unwrap_or(&self.active);
                        if doc.remote.is_some() {
                            return None;
                        }
                        Some((p, doc, doc_tab_tier(doc)))
                    })
                    .collect();
                if ordered_panes.is_empty() {
                    continue;
                }
                ordered_panes.sort_by_key(|(p, _, _)| p.id);

                let has_non_placeholder = ordered_panes
                    .iter()
                    .any(|(_, _, tier)| *tier != BufferTabTier::Placeholder);
                let visible_panes: Vec<(&Pane, &Document, BufferTabTier)> = if has_non_placeholder {
                    ordered_panes
                        .into_iter()
                        .filter(|(_, _, tier)| *tier != BufferTabTier::Placeholder)
                        .collect()
                } else {
                    ordered_panes
                };

                let any_primary = visible_panes
                    .iter()
                    .any(|(_, _, tier)| *tier == BufferTabTier::Primary);
                let any_non_placeholder = visible_panes
                    .iter()
                    .any(|(_, _, tier)| *tier != BufferTabTier::Placeholder);
                if !any_primary && !(ws.show_non_primary && any_non_placeholder) {
                    continue;
                }

                // Hover popover lists panes in natural pane-open order.
                let mut items = Vec::with_capacity(visible_panes.len());
                let mut any_modified = false;
                let mut any_unread = false;
                for (pane, doc, _) in &visible_panes {
                    if doc.modified {
                        any_modified = true;
                    }
                    if doc.has_unread_completion {
                        any_unread = true;
                    }
                    items.push(self.tab_buffer_item_for_doc(
                        doc,
                        pane.id == selected_pane,
                        Some(pane.id),
                    ));
                }

                // Lead label and directory prioritize Primary panes ahead of
                // Companion/Internal panes so auxiliary splits (`*dired-sidebar*`,
                // `*Help*`, `*compilation*`) never hijack the tab's title.
                let mut prioritized = visible_panes.clone();
                prioritized.sort_by_key(|(p, _, tier)| (*tier, p.id));

                // Stacked icons show at most 2 icons with the currently focused
                // pane's icon always in front, followed by the next pane in
                // priority/creation order so the stack rearranges live as focus
                // moves between panes in the tab group.
                let mut icon_order = visible_panes.clone();
                icon_order.sort_by_key(|(p, _, tier)| (p.id != selected_pane, *tier, p.id));
                let icons: Vec<TabIcon> = icon_order
                    .iter()
                    .take(2)
                    .map(|(_, doc, _)| self.tab_icon_for_doc(doc))
                    .collect();
                let first_dir = prioritized
                    .iter()
                    .find_map(|(_, doc, _)| self.doc_directory(doc));

                let primary_icon = icons.first().copied().unwrap_or(TabIcon::File);
                let lead_doc = prioritized[0].1;
                let (label, subtitle) = if visible_panes.len() >= 2 {
                    if let Some(dir) = &first_dir {
                        let folder = dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| lead_doc.name.clone());
                        (
                            SharedString::from(folder),
                            Some(SharedString::from(shorten_home_path(dir))),
                        )
                    } else {
                        (
                            SharedString::from(lead_doc.name.clone()),
                            Some(SharedString::from(format!(
                                "{} panels",
                                visible_panes.len()
                            ))),
                        )
                    }
                } else {
                    (SharedString::from(lead_doc.name.clone()), None)
                };

                tabs.push(TitlebarTab {
                    label,
                    subtitle,
                    icon: primary_icon,
                    icons,
                    buffers: items,
                    active: is_active_ws,
                    modified: any_modified,
                    unread: any_unread,
                    dimmed: false,
                    target: TitlebarTabTarget::Workspace { id: ws.id },
                });
            }

            tabs
        }
    }

    /// Activate (switch to / open) the workspace or buffer represented by a
    /// title-bar pill tab.
    pub fn titlebar_tab_activate(&mut self, target: &TitlebarTabTarget, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        match target {
            TitlebarTabTarget::Workspace { id } => {
                self.switch_workspace_tab(*id, cx);
            }
            TitlebarTabTarget::Local { name }
            | TitlebarTabTarget::LocalProxy {
                full_name: name, ..
            } => {
                self.switch_to_buffer(name, cx);
            }
            TitlebarTabTarget::Remote {
                alias, remote_name, ..
            } => {
                self.multiplexer_open_remote_buffer(alias, remote_name, cx);
            }
            TitlebarTabTarget::RemoteTabGroup { alias, group_id } => {
                self.multiplexer_open_remote_tab_group(alias, *group_id, None, cx);
            }
        }
    }

    /// Close a title-bar pill tab (via its hover close button or middle-click).
    /// Workspace tabs close the workspace; local buffers, offline proxy views,
    /// and connected remote host buffers prompt for confirmation when modified
    /// before closing.
    pub fn titlebar_tab_close(&mut self, target: &TitlebarTabTarget, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        match target {
            TitlebarTabTarget::Workspace { id } => {
                self.close_workspace_tab(*id, cx);
            }
            TitlebarTabTarget::Local { name }
            | TitlebarTabTarget::LocalProxy {
                full_name: name, ..
            } => {
                self.kill_buffer_named_confirming(name, cx);
            }
            TitlebarTabTarget::RemoteTabGroup { alias, group_id } => {
                self.multiplexer_close_remote_tab_group(alias, *group_id, cx);
            }
            TitlebarTabTarget::Remote {
                alias,
                buf_id,
                remote_name,
            } => {
                let full_name =
                    crate::editor::multiplexer_client::remote_buffer_name(alias, remote_name);
                let remote_modified = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .and_then(|c| c.remote_buffers.iter().find(|b| b.buf_id == *buf_id))
                    .is_some_and(|b| {
                        b.modified && b.kind != crate::multiplexer::BufferKind::Terminal
                    });
                let local_needs_confirm = self
                    .doc(&full_name)
                    .is_some_and(buffers::doc_needs_kill_confirm);
                if remote_modified || local_needs_confirm {
                    self.open_confirm(
                        &format!("Buffer {full_name} modified; kill on host anyway?"),
                        PendingAction::KillRemoteBuffer {
                            alias: alias.clone(),
                            buf_id: *buf_id,
                            full_name,
                        },
                        cx,
                    );
                } else {
                    self.multiplexer_kill_remote_buffer(alias, *buf_id, &full_name, cx);
                }
            }
        }
    }

    /// Open a right-click context menu for a title-bar buffer pill tab, anchored
    /// at window coordinate `position`.
    pub fn titlebar_tab_open_context_menu(
        &mut self,
        target: &TitlebarTabTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.buffer_switcher_fold();
        let ctx_target = match target {
            TitlebarTabTarget::Workspace { id } => {
                let buf_name = self
                    .workspace_tabs
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.id == *id)
                    .and_then(|(idx, w)| {
                        let (panes, sel) = if idx == self.active_workspace_idx {
                            (&self.panes, self.selected_pane)
                        } else {
                            (&w.panes, w.selected_pane)
                        };
                        panes
                            .iter()
                            .find(|p| p.id == sel)
                            .or_else(|| panes.first())
                            .map(|p| p.buffer.clone())
                    });
                buf_name.and_then(|n| self.local_buffer_context_target(&n))
            }
            TitlebarTabTarget::Local { name } => self.local_buffer_context_target(name),
            TitlebarTabTarget::Remote {
                alias, remote_name, ..
            } => self.remote_buffer_context_target(alias, remote_name),
            TitlebarTabTarget::RemoteTabGroup { alias, group_id } => {
                let remote_name = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .and_then(|c| {
                        let g = c.remote_tab_groups.iter().find(|g| g.id == *group_id)?;
                        let leaves = g.layout.leaves();
                        let bid = leaves
                            .iter()
                            .find(|&&(pid, _)| pid == g.selected_pane)
                            .or_else(|| leaves.first())
                            .map(|&(_, bid)| bid)?;
                        c.remote_buffers
                            .iter()
                            .find(|b| b.buf_id == bid)
                            .map(|b| b.name.clone())
                    });
                remote_name.and_then(|n| self.remote_buffer_context_target(alias, &n))
            }
            TitlebarTabTarget::LocalProxy {
                full_name,
                remote_name,
            } => Some(context_menu::BufferSwitcherContextTarget::LocalProxy {
                full_name: full_name.clone(),
                remote_name: remote_name.clone(),
            }),
        };
        if let Some(ctx_target) = ctx_target {
            self.open_buffer_switcher_context_menu(position, ctx_target, cx);
        }
    }

    fn local_buffer_context_target(
        &self,
        name: &str,
    ) -> Option<context_menu::BufferSwitcherContextTarget> {
        let doc = self.doc_by_name(name)?;
        let other_local_count = self
            .docs()
            .filter(|d| d.remote.is_none() && d.name != name)
            .count();
        Some(context_menu::BufferSwitcherContextTarget::Local {
            name: doc.name.clone(),
            path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            modified: doc.modified,
            read_only: doc.read_only,
            can_toggle_read_only: doc.special.is_none() && doc.grid.is_none(),
            is_active: doc.id == self.active.id,
            other_local_count,
        })
    }

    fn remote_buffer_context_target(
        &self,
        alias: &str,
        remote_name: &str,
    ) -> Option<context_menu::BufferSwitcherContextTarget> {
        let conn = self.multiplexer_clients.connections.get(alias)?;
        let summary = conn.remote_buffers.iter().find(|b| b.name == remote_name)?;
        let full_name = crate::editor::multiplexer_client::remote_buffer_name(alias, &summary.name);
        Some(context_menu::BufferSwitcherContextTarget::Remote {
            alias: alias.to_string(),
            buf_id: summary.buf_id,
            remote_name: summary.name.clone(),
            path: summary.path.clone(),
            modified: summary.modified,
            is_open_locally: self.has_buffer(&full_name),
        })
    }

    /// Switch to the host represented by a section header in the workspace
    /// switcher (`None` = local computer, `Some(alias)` = remote host).
    pub fn buffer_switcher_select_host(
        &mut self,
        host_alias: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        match host_alias {
            None => {
                self.multiplexer_clear_focused_host_quiet();
                if self.active_workspace_host().is_remote()
                    && let Some(local_ws_id) = self.preferred_local_workspace_id()
                {
                    self.switch_workspace_tab(local_ws_id, cx);
                    if self.active.remote.is_none() {
                        return;
                    }
                }
                let local_name = if self.active.remote.is_some() {
                    self.inactive
                        .iter()
                        .rev()
                        .find(|d| d.remote.is_none() && doc_tab_tier(d) == BufferTabTier::Primary)
                        .or_else(|| {
                            self.inactive.iter().rev().find(|d| {
                                d.remote.is_none() && doc_tab_tier(d) != BufferTabTier::Placeholder
                            })
                        })
                        .or_else(|| self.inactive.iter().rev().find(|d| d.remote.is_none()))
                        .map(|d| d.name.clone())
                } else {
                    None
                };
                if let Some(name) = local_name {
                    if let Some(pane_id) = self.pane_showing_buffer(&name)
                        && self.active_workspace_host().is_local()
                    {
                        self.select_pane(pane_id, cx);
                    } else {
                        self.switch_to_buffer(&name, cx);
                    }
                } else {
                    cx.notify();
                }
            }
            Some(alias) => {
                let conn_connected = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .is_some_and(|c| c.connected);
                if conn_connected {
                    // When the remote host advertises structured tab groups,
                    // switch straight into its preferred remote tab group
                    // (recreating its split-pane layout on the client).
                    if let Some(gid) = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .filter(|c| c.has_structured_tab_groups())
                        .and_then(|c| c.preferred_tab_group_id())
                        && self.multiplexer_open_remote_tab_group(alias, gid, None, cx)
                    {
                        return;
                    }
                    // If we already have a dedicated remote workspace for this
                    // host displaying a live buffer for it, restore it directly
                    // (preserving the exact remote buffer and cursor/scroll).
                    if let Some(ws_id) =
                        self.workspace_tabs.iter().enumerate().find_map(|(i, w)| {
                            if !matches!(&w.host, WorkspaceHost::RemoteHost(a) if a == alias) {
                                return None;
                            }
                            let (panes, sel) = if i == self.active_workspace_idx {
                                (self.panes.as_slice(), self.selected_pane)
                            } else {
                                (w.panes.as_slice(), w.selected_pane)
                            };
                            let buf = panes
                                .iter()
                                .find(|p| p.id == sel)
                                .or_else(|| panes.first())
                                .map(|p| p.buffer.as_str())?;
                            self.doc_by_name(buf)
                                .and_then(|d| d.remote.as_deref())
                                .is_some_and(|r| r.host_alias == alias)
                                .then_some(w.id)
                        })
                    {
                        self.switch_workspace_tab(ws_id, cx);
                        return;
                    }
                    // Prefer the most recently visited Primary proxy buffer for this host.
                    let existing_proxy = self
                        .active
                        .remote
                        .as_deref()
                        .and_then(|r| {
                            (r.host_alias == alias
                                && doc_tab_tier(&self.active) == BufferTabTier::Primary)
                                .then(|| self.active.name.clone())
                        })
                        .or_else(|| {
                            self.inactive.iter().rev().find_map(|d| {
                                let r = d.remote.as_deref()?;
                                (r.host_alias == alias && doc_tab_tier(d) == BufferTabTier::Primary)
                                    .then(|| d.name.clone())
                            })
                        })
                        .or_else(|| {
                            self.active.remote.as_deref().and_then(|r| {
                                (r.host_alias == alias).then(|| self.active.name.clone())
                            })
                        })
                        .or_else(|| {
                            self.inactive.iter().rev().find_map(|d| {
                                let r = d.remote.as_deref()?;
                                (r.host_alias == alias).then(|| d.name.clone())
                            })
                        });
                    if let Some(full_name) = existing_proxy {
                        self.switch_to_remote_host_workspace(alias, &full_name, cx);
                        return;
                    }
                    let first_remote =
                        self.multiplexer_clients
                            .connections
                            .get(alias)
                            .and_then(|c| {
                                c.remote_buffers
                                    .iter()
                                    .filter(|b| {
                                        remote_summary_tab_tier(b) == BufferTabTier::Primary
                                    })
                                    .min_by_key(|b| b.buf_id)
                                    .or_else(|| c.remote_buffers.iter().min_by_key(|b| b.buf_id))
                                    .map(|b| b.name.clone())
                            });
                    if let Some(remote_name) = first_remote {
                        self.multiplexer_open_remote_buffer(alias, &remote_name, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    // Offline host: initiate reconnect if we know its URL, else switch to a local proxy.
                    let saved = self
                        .buffer_switcher
                        .saved_hosts
                        .iter()
                        .find(|h| h.alias == alias)
                        .cloned();
                    let conn_url = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .map(|c| c.url.clone());
                    if let Some(url) = conn_url.or_else(|| saved.as_ref().map(|s| s.url.clone())) {
                        self.multiplexer_connect(
                            alias.to_string(),
                            url,
                            saved.as_ref().and_then(|s| s.token.clone()),
                            saved.as_ref().and_then(|s| s.cert_fingerprint.clone()),
                            false,
                            cx,
                        );
                    } else {
                        let proxy_name = self
                            .active
                            .remote
                            .as_deref()
                            .and_then(|r| (r.host_alias == alias).then(|| self.active.name.clone()))
                            .or_else(|| {
                                self.inactive.iter().rev().find_map(|d| {
                                    let r = d.remote.as_deref()?;
                                    (r.host_alias == alias).then(|| d.name.clone())
                                })
                            });
                        if let Some(full_name) = proxy_name {
                            self.switch_to_remote_host_workspace(alias, &full_name, cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    /// Toggle the title-bar workspace/buffer switcher popover. When opening,
    /// refreshes saved hosts and scrolls the active buffer into view if it
    /// sits below the fold.
    pub fn buffer_switcher_toggle(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.new_buffer_menu_fold();
        let opening = !self.buffer_switcher.open;
        self.buffer_switcher_fold();
        if opening {
            self.buffer_switcher_refresh_saved_hosts();
            self.buffer_switcher.open = true;
            let viewport_h = self
                .buffer_switcher_max_viewport_height
                .get()
                .max(BUFFER_SWITCHER_ROW_HEIGHT);
            let (groups, _) = self.buffer_switcher_groups();
            let (content_height, spans) = buffer_switcher_layout(&groups);
            let max_scroll = buffer_switcher_max_scroll(content_height, viewport_h);
            if let Some(active_span) = spans.iter().find(|s| s.active)
                && active_span.row_bottom > viewport_h
            {
                self.buffer_switcher.scroll_offset =
                    (active_span.row_bottom - viewport_h).min(max_scroll);
            }
        }
        cx.notify();
    }

    /// Scroll the open buffer switcher vertically by `delta_y` pixels (negative
    /// scrolls down, matching `ScrollWheelEvent::delta`).
    pub fn buffer_switcher_scroll(
        &mut self,
        delta_y: f32,
        max_viewport_height: f32,
        cx: &mut Context<Self>,
    ) {
        let max_viewport_height = max_viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT);
        self.buffer_switcher_max_viewport_height
            .set(max_viewport_height);
        if !self.buffer_switcher.open {
            return;
        }
        let (groups, _) = self.buffer_switcher_groups();
        let (content_height, _) = buffer_switcher_layout(&groups);
        let max_scroll = buffer_switcher_max_scroll(content_height, max_viewport_height);
        let next = (self.buffer_switcher.scroll_offset - delta_y).clamp(0.0, max_scroll);
        if (next - self.buffer_switcher.scroll_offset).abs() > f32::EPSILON {
            self.buffer_switcher.scroll_offset = next;
            cx.notify();
        }
    }

    /// Activate the selectable row at `sel_index` (from the current filtered
    /// view): close the popover and switch/open/connect as appropriate.
    pub fn buffer_switcher_activate(&mut self, sel_index: usize, cx: &mut Context<Self>) {
        self.context_menu = None;
        let (_, actions) = self.buffer_switcher_groups();
        let Some(action) = actions.get(sel_index).cloned() else {
            return;
        };
        self.buffer_switcher_fold();
        cx.notify();
        match action {
            BufferSwitcherRowAction::SwitchLocal(name)
            | BufferSwitcherRowAction::SwitchLocalProxy(name) => {
                self.switch_to_buffer(&name, cx);
            }
            BufferSwitcherRowAction::OpenRemote { alias, remote_name } => {
                self.multiplexer_open_remote_buffer(&alias, &remote_name, cx);
            }
            BufferSwitcherRowAction::ConnectHost {
                alias,
                url,
                token,
                fingerprint,
            } => {
                self.multiplexer_connect(alias, url, token, fingerprint, false, cx);
            }
        }
    }

    /// Open a right-click context menu for the selectable buffer switcher row
    /// at `sel_index`, anchored at window coordinate `position`.
    pub fn buffer_switcher_open_context_menu(
        &mut self,
        sel_index: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (_, actions) = self.buffer_switcher_groups();
        let Some(action) = actions.get(sel_index).cloned() else {
            return;
        };
        let target = match action {
            BufferSwitcherRowAction::SwitchLocal(name) => self.local_buffer_context_target(&name),
            BufferSwitcherRowAction::OpenRemote { alias, remote_name } => {
                self.remote_buffer_context_target(&alias, &remote_name)
            }
            BufferSwitcherRowAction::SwitchLocalProxy(full_name) => {
                let remote_name = self
                    .doc_by_name(&full_name)
                    .and_then(|d| d.remote.as_deref())
                    .map(|r| r.remote_name.clone())
                    .unwrap_or_else(|| full_name.clone());
                Some(context_menu::BufferSwitcherContextTarget::LocalProxy {
                    full_name,
                    remote_name,
                })
            }
            BufferSwitcherRowAction::ConnectHost {
                alias,
                url,
                token,
                fingerprint,
            } => Some(context_menu::BufferSwitcherContextTarget::OfflineHost {
                alias,
                url,
                token,
                fingerprint,
            }),
        };
        if let Some(target) = target {
            self.open_buffer_switcher_context_menu(position, target, cx);
        }
    }

    /// Create a fresh local buffer from the buffer switcher's header button,
    /// honoring the configured `startup-buffer` setting (`"empty"`, `"terminal"`,
    /// `"prose"`, or `"scratch"`).
    pub fn buffer_switcher_new_buffer(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        self.ensure_local_workspace(cx);
        let choice = cx
            .global::<crate::settings::Settings>()
            .startup_buffer()
            .trim()
            .to_ascii_lowercase();
        match choice.as_str() {
            "terminal" | "term" => {
                self.publish_point();
                self.script.dispatch_action("term", None);
            }
            "prose" | "writer" => {
                self.new_prose_buffer(cx);
            }
            "scratch" => {
                self.open_scratch_buffer(cx);
            }
            _ => {
                self.new_empty_buffer(cx);
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Expand or collapse the "Special" section at the bottom of the tab-group
    /// switcher dropdown, keeping the dropdown open.
    pub fn buffer_switcher_toggle_special_section(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher.special_expanded = !self.buffer_switcher.special_expanded;
        self.buffer_switcher.selected = None;
        let viewport_h = self
            .buffer_switcher_max_viewport_height
            .get()
            .max(BUFFER_SWITCHER_ROW_HEIGHT);
        let (groups, _) = self.buffer_switcher_groups();
        let (content_height, _) = buffer_switcher_layout(&groups);
        let max_scroll = buffer_switcher_max_scroll(content_height, viewport_h);
        if self.buffer_switcher.special_expanded {
            self.buffer_switcher.scroll_offset = max_scroll;
        } else {
            self.buffer_switcher.scroll_offset =
                self.buffer_switcher.scroll_offset.clamp(0.0, max_scroll);
        }
        cx.notify();
    }

    /// Byte offset of char index `cursor` in `filter` (caret ops are
    /// char-indexed; `String` mutation wants bytes).
    fn filter_byte_at(filter: &str, cursor: usize) -> usize {
        filter
            .char_indices()
            .nth(cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(filter.len())
    }

    /// Whether any title-bar dropdown popover (workspace/buffer switcher or
    /// `+` new-buffer menu) is currently unfolded.
    pub(super) fn titlebar_dropdown_open(&self) -> bool {
        self.buffer_switcher.open || self.new_buffer_menu.open
    }

    /// Fold any open title-bar dropdown or context menu without selecting
    /// (backdrop click, Escape, C-g).
    pub fn titlebar_dropdown_close(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.context_menu.take().is_some();
        if self.buffer_switcher.open {
            self.buffer_switcher_fold();
            changed = true;
        }
        if self.new_buffer_menu.open {
            self.new_buffer_menu_fold();
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    // --- Title-bar `+` hold-click new-buffer dropdown menu -------------------

    /// Refresh the cached list of installed AI coding agents for the `+` menu.
    fn new_buffer_menu_refresh_agents(&mut self) {
        #[cfg(test)]
        if let Some(override_agents) = &self.new_buffer_menu.test_agents_override {
            self.new_buffer_menu.detected_agents = override_agents.clone();
            return;
        }
        self.new_buffer_menu.detected_agents = detect_installed_agents();
    }

    /// Pin the detected coding agents list in unit/UI tests so results are
    /// independent of the host machine's `PATH`.
    #[cfg(test)]
    pub(crate) fn new_buffer_menu_set_detected_agents_for_test(
        &mut self,
        agents: Vec<(AiAgent, String)>,
    ) {
        self.new_buffer_menu.detected_agents = agents.clone();
        self.new_buffer_menu.test_agents_override = Some(agents);
    }

    /// Whether the new-buffer dropdown menu is currently open (from either the
    /// title-bar `+` button or a pane header split button).
    pub fn new_buffer_menu_is_open(&self) -> bool {
        self.new_buffer_menu.open
    }

    /// The current target of the new-buffer dropdown menu.
    pub fn new_buffer_menu_target(&self) -> NewBufferMenuTarget {
        self.new_buffer_menu.target
    }

    /// Whether the currently open new-buffer dropdown was opened by a
    /// press-and-hold gesture whose mouse button has not yet been released.
    pub fn new_buffer_menu_opened_by_hold(&self) -> bool {
        self.new_buffer_menu.open && self.new_buffer_menu.opened_by_hold
    }

    /// Clear the press-and-hold flag once the mouse button is released.
    pub fn clear_new_buffer_menu_opened_by_hold(&mut self) {
        self.new_buffer_menu.opened_by_hold = false;
    }

    fn new_buffer_menu_open_with_target(
        &mut self,
        target: NewBufferMenuTarget,
        opened_by_hold: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.context_menu = None;
        self.buffer_switcher_fold();
        self.new_buffer_menu_refresh_agents();
        let spec = cx
            .global::<crate::settings::Settings>()
            .new_buffer_menu_raw();
        let (_, actions) =
            resolve_new_buffer_menu_rows(spec, &self.new_buffer_menu.detected_agents);
        if actions.is_empty() {
            self.new_buffer_menu_fold();
            cx.notify();
            return false;
        }
        self.new_buffer_menu.open = true;
        self.new_buffer_menu.selected = None;
        self.new_buffer_menu.target = target;
        self.new_buffer_menu.opened_by_hold = opened_by_hold;
        cx.notify();
        true
    }

    /// Open the title-bar `+` new-buffer dropdown menu. Returns `true` if the
    /// menu opened (i.e. it contains at least one selectable item).
    pub fn new_buffer_menu_open(&mut self, cx: &mut Context<Self>) -> bool {
        self.new_buffer_menu_open_with_target(NewBufferMenuTarget::NewWorkspaceTab, false, cx)
    }

    /// Open the title-bar `+` new-buffer dropdown menu via press-and-hold so
    /// dragging onto a row and releasing activates it immediately.
    pub fn new_buffer_menu_open_by_hold(&mut self, cx: &mut Context<Self>) -> bool {
        self.new_buffer_menu_open_with_target(NewBufferMenuTarget::NewWorkspaceTab, true, cx)
    }

    /// Open the new-buffer dropdown menu anchored to a pane header split button
    /// so selecting an item splits `pane_id` along `axis` with that buffer type.
    pub(super) fn new_buffer_menu_open_for_split(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        anchor: Bounds<Pixels>,
        opened_by_hold: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pane(pane_id).is_none() || !self.layout.contains(pane_id) {
            return false;
        }
        self.new_buffer_menu_open_with_target(
            NewBufferMenuTarget::SplitPane {
                pane_id,
                axis,
                anchor,
            },
            opened_by_hold,
            cx,
        )
    }

    /// Close the new-buffer dropdown menu if open.
    pub fn new_buffer_menu_close(&mut self, cx: &mut Context<Self>) {
        if self.new_buffer_menu.open {
            self.new_buffer_menu_fold();
            cx.notify();
        }
    }

    /// Build the render snapshot for the hold-click new-buffer dropdown menu.
    pub fn new_buffer_menu_view(&self, cx: &gpui::App) -> NewBufferMenuView {
        if !self.new_buffer_menu.open {
            return NewBufferMenuView {
                open: false,
                selected: None,
                target: NewBufferMenuTarget::NewWorkspaceTab,
                rows: Vec::new(),
            };
        }
        let spec = cx
            .global::<crate::settings::Settings>()
            .new_buffer_menu_raw();
        let (rows, actions) =
            resolve_new_buffer_menu_rows(spec, &self.new_buffer_menu.detected_agents);
        let selected = if actions.is_empty() {
            None
        } else {
            self.new_buffer_menu
                .selected
                .map(|s| s.min(actions.len() - 1))
        };
        NewBufferMenuView {
            open: true,
            selected,
            target: self.new_buffer_menu.target,
            rows,
        }
    }

    /// Activate selectable row `selectable_index` in the new-buffer menu,
    /// closing the menu and creating the chosen buffer in either a new
    /// workspace tab (`+`) or a new split of the originating pane.
    pub fn new_buffer_menu_activate(&mut self, selectable_index: usize, cx: &mut Context<Self>) {
        let spec = cx
            .global::<crate::settings::Settings>()
            .new_buffer_menu_raw();
        let (_, actions) =
            resolve_new_buffer_menu_rows(spec, &self.new_buffer_menu.detected_agents);
        let Some(action) = actions.get(selectable_index).cloned() else {
            self.new_buffer_menu_close(cx);
            return;
        };
        let target = self.new_buffer_menu.target;
        self.new_buffer_menu_fold();
        match target {
            NewBufferMenuTarget::NewWorkspaceTab => {
                self.new_workspace_tab_with_action(action, cx);
            }
            NewBufferMenuTarget::SplitPane { pane_id, axis, .. } => {
                self.pane_header_split_with_action(pane_id, axis, action, cx);
            }
        }
    }

    /// Typed text while the buffer switcher is open (routed from the IME).
    pub(super) fn titlebar_dropdown_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let at = Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
        self.buffer_switcher.filter.insert_str(at, text);
        self.buffer_switcher.cursor += text.chars().count();
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
        cx.notify();
    }

    /// Backspace in the filter field: delete the char before the caret.
    pub(super) fn titlebar_dropdown_backspace(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open && self.buffer_switcher.cursor > 0 {
            self.buffer_switcher.cursor -= 1;
            let at =
                Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Forward delete in the filter field: delete the char under the caret.
    pub(super) fn titlebar_dropdown_delete(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open
            && self.buffer_switcher.cursor < self.buffer_switcher.filter.chars().count()
        {
            let at =
                Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Move the filter-field caret by `delta` chars (Left/Right), clamped.
    pub(super) fn titlebar_dropdown_cursor_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let max = self.buffer_switcher.filter.chars().count();
        self.buffer_switcher.cursor = self
            .buffer_switcher
            .cursor
            .min(max)
            .saturating_add_signed(delta)
            .min(max);
        cx.notify();
    }

    /// Place the filter-field caret at char index `pos`, clamped to the text.
    pub fn titlebar_dropdown_cursor_set(&mut self, pos: usize, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        self.buffer_switcher.cursor = pos.min(self.buffer_switcher.filter.chars().count());
        cx.notify();
    }

    /// Move the keyboard selection by `delta` within the active title-bar
    /// dropdown, scrolling to keep the selected row in view when needed.
    pub(super) fn titlebar_dropdown_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.new_buffer_menu.open {
            let spec = cx
                .global::<crate::settings::Settings>()
                .new_buffer_menu_raw();
            let (_, actions) =
                resolve_new_buffer_menu_rows(spec, &self.new_buffer_menu.detected_agents);
            if actions.is_empty() {
                return;
            }
            let max = actions.len() - 1;
            let next = match self.new_buffer_menu.selected {
                None => {
                    if delta < 0 {
                        max
                    } else {
                        0
                    }
                }
                Some(s) => s.min(max).saturating_add_signed(delta).min(max),
            };
            self.new_buffer_menu.selected = Some(next);
            cx.notify();
            return;
        }
        if !self.buffer_switcher.open {
            return;
        }
        let viewport_h = self
            .buffer_switcher_max_viewport_height
            .get()
            .max(BUFFER_SWITCHER_ROW_HEIGHT);
        let (groups, _) = self.buffer_switcher_groups();
        let (content_height, spans) = buffer_switcher_layout(&groups);
        if spans.is_empty() {
            return;
        }
        let max = spans.len() - 1;
        let next = match self.buffer_switcher.selected {
            None => 0,
            Some(s) => s.min(max).saturating_add_signed(delta).min(max),
        };
        self.buffer_switcher.selected = Some(next);
        let max_scroll = buffer_switcher_max_scroll(content_height, viewport_h);
        let span = spans[next];
        let mut scroll = self.buffer_switcher.scroll_offset.clamp(0.0, max_scroll);
        let target_top = if span.is_first_in_group {
            span.header_top
        } else {
            span.row_top
        };
        if target_top < scroll {
            scroll = target_top;
        } else if span.row_bottom > scroll + viewport_h {
            scroll = (span.row_bottom - viewport_h).min(max_scroll);
        }
        self.buffer_switcher.scroll_offset = scroll;
        cx.notify();
    }

    /// Enter: pick the keyboard-selected row in the open title-bar dropdown
    /// (or — in the buffer switcher with a non-empty filter — the top match).
    pub(super) fn titlebar_dropdown_select_current(&mut self, cx: &mut Context<Self>) {
        if self.new_buffer_menu.open {
            let spec = cx
                .global::<crate::settings::Settings>()
                .new_buffer_menu_raw();
            let (_, actions) =
                resolve_new_buffer_menu_rows(spec, &self.new_buffer_menu.detected_agents);
            if actions.is_empty() {
                return;
            }
            let target = self
                .new_buffer_menu
                .selected
                .map(|s| s.min(actions.len() - 1))
                .unwrap_or(0);
            self.new_buffer_menu_activate(target, cx);
            return;
        }
        if !self.buffer_switcher.open {
            return;
        }
        let (_, actions) = self.buffer_switcher_groups();
        if actions.is_empty() {
            return;
        }
        let target = match self.buffer_switcher.selected {
            Some(s) => Some(s.min(actions.len() - 1)),
            None if !self.buffer_switcher.filter.is_empty() => Some(0),
            None => None,
        };
        if let Some(sel_index) = target {
            self.buffer_switcher_activate(sel_index, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, point, px};

    use super::*;

    fn add_connected_host(
        e: &mut Editor,
        conn_id: u64,
        alias: &str,
        url: &str,
        buffers: Vec<(u64, &str, bool)>,
    ) {
        let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
        e.multiplexer_clients.connections.insert(
            alias.into(),
            crate::editor::multiplexer_client::MultiplexerHostConnection {
                conn_id,
                alias: alias.into(),
                url: url.into(),
                handle,
                client_id: conn_id,
                last_session_id: None,
                session: None,
                remote_buffers: buffers
                    .into_iter()
                    .map(
                        |(buf_id, name, modified)| crate::multiplexer::protocol::BufferSummary {
                            buf_id,
                            name: name.into(),
                            kind: crate::multiplexer::BufferKind::Text,
                            major_mode: "fundamental".into(),
                            path: None,
                            modified,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        },
                    )
                    .collect(),
                remote_tab_groups: Vec::new(),
                last_active_remote_group_id: None,
                connected: true,
                last_error: None,
            },
        );
    }

    fn make_remote_proxy(alias: &str, buf_id: u64, remote_name: &str) -> Document {
        let mut doc = make_document(format!("{alias}:{remote_name}"), None, "");
        doc.remote = Some(Box::new(
            crate::editor::multiplexer_client::RemoteDocHandle {
                host_alias: alias.into(),
                remote_buf_id: buf_id,
                remote_name: remote_name.into(),
                kind: crate::multiplexer::BufferKind::Text,
                rev: 1,
                inflight: None,
                pending: Vec::new(),
                remote_peers: Vec::new(),
                disconnected: false,
                suppress_send: false,
                last_sent_scroll: None,
            },
        ));
        doc
    }

    #[test]
    fn buffer_switcher_viewport_height_caps_and_adapts() {
        let top = 38.0;
        assert_eq!(
            buffer_switcher_max_viewport_height(900.0, top),
            BUFFER_SWITCHER_MAX_HEIGHT
        );
        // Short window shrinks smoothly below BUFFER_SWITCHER_MAX_HEIGHT.
        let short = buffer_switcher_max_viewport_height(320.0, top);
        assert!(short < BUFFER_SWITCHER_MAX_HEIGHT);
        assert!(short >= BUFFER_SWITCHER_ROW_HEIGHT);
        // Tiny window never drops below one row.
        assert_eq!(
            buffer_switcher_max_viewport_height(100.0, top),
            BUFFER_SWITCHER_ROW_HEIGHT
        );
        assert_eq!(
            host_display_from_url("https://kyles-mac-mini-rex.tail5582f.ts.net/"),
            "kyles-mac-mini-rex.tail5582f.ts.net"
        );
        assert_eq!(
            host_display_from_url("https://100.82.31.4:7820/ws"),
            "100.82.31.4:7820"
        );
    }

    #[gpui::test]
    fn buffer_switcher_lists_local_remote_and_scrolls(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Create 14 local buffers so the list exceeds BUFFER_SWITCHER_MAX_HEIGHT.
            for i in 0..14 {
                let name = format!("buf-{i:02}.rs");
                e.switch_to_doc(make_document(name, None, ""));
            }
            // Add a saved offline remote host in the test sandbox.
            crate::multiplexer::config::upsert_host(
                &multiplexer_state_dir(),
                SavedHost {
                    alias: "workstation".into(),
                    url: "https://workstation.tailnet.ts.net".into(),
                    cert_fingerprint: None,
                    token: None,
                },
            )
            .unwrap();

            // Closed view carries the active local host label on the workspace trigger.
            let closed = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(!closed.open);
            assert_eq!(closed.trigger_label.as_ref(), "Default");
            assert_eq!(closed.trigger_label.as_ref(), local_computer_label());
            assert!(!closed.trigger_remote);
            assert!(closed.trigger_subtitle.is_none());

            // Opening scrolls the active last buffer into view and includes Default,
            // remote host, and collapsed Special (*scratch*) sections.
            e.buffer_switcher_toggle(cx);
            assert!(e.titlebar_dropdown_open());
            let open = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(open.open);
            assert!(open.content_height > open.max_viewport_height);
            assert!(open.scroll_offset > 0.0);
            assert_eq!(open.groups.len(), 3);
            assert_eq!(open.groups[0].label.as_ref(), local_computer_label());
            assert_eq!(open.groups[0].status, BufferSwitcherHostStatus::Local);
            // 14 created normal buffers (*scratch* sits in collapsed Special).
            assert_eq!(open.groups[0].rows.len(), 14);
            assert_eq!(open.groups[1].label.as_ref(), "workstation");
            assert_eq!(open.groups[1].status, BufferSwitcherHostStatus::Offline);
            assert_eq!(open.groups[1].rows[0].label.as_ref(), "Offline");
            assert!(matches!(
                open.groups[1].rows[0].action,
                Some(BufferSwitcherRowAction::ConnectHost { ref alias, .. }) if alias == "workstation"
            ));
            assert_eq!(open.groups[2].label.as_ref(), "Special");
            assert_eq!(
                open.groups[2].status,
                BufferSwitcherHostStatus::Special {
                    expanded: false,
                    count: 1,
                }
            );
            assert!(open.groups[2].rows.is_empty());

            // Wheel scroll to top and bottom clamps cleanly.
            e.buffer_switcher_scroll(10_000.0, BUFFER_SWITCHER_MAX_HEIGHT, cx);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT).scroll_offset,
                0.0
            );
            e.buffer_switcher_scroll(-10_000.0, BUFFER_SWITCHER_MAX_HEIGHT, cx);
            let at_bottom = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(
                (at_bottom.scroll_offset
                    - (at_bottom.content_height - at_bottom.max_viewport_height))
                    .abs()
                    < 0.01
            );

            // Filtering narrows across both buffer names and remote host names.
            e.titlebar_dropdown_input("workstation", cx);
            let filtered = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(filtered.groups.len(), 1);
            assert_eq!(filtered.groups[0].label.as_ref(), "workstation");
            assert_eq!(filtered.scroll_offset, 0.0);

            // Clear filter, filter to buf-02, press Enter to switch to it.
            e.titlebar_dropdown_close(cx);
            assert!(!e.titlebar_dropdown_open());
            e.buffer_switcher_toggle(cx);
            e.titlebar_dropdown_input("buf-02", cx);
            e.titlebar_dropdown_select_current(cx);
            assert!(!e.titlebar_dropdown_open());
            assert_eq!(e.buffer_name(), "buf-02.rs");

            // New Buffer action closes switcher and creates a new buffer.
            e.buffer_switcher_toggle(cx);
            e.buffer_switcher_new_buffer(cx);
            assert!(!e.titlebar_dropdown_open());
            assert_eq!(e.buffer_name(), "[No Name]");

            // Buffer switcher `+` honors `startup-buffer` ("prose", "scratch", "empty").
            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("prose".into()),
            );
            e.buffer_switcher_new_buffer(cx);
            assert_eq!(e.buffer_name(), "untitled.md");
            assert!(e.active.prose.is_some());

            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("scratch".into()),
            );
            e.buffer_switcher_new_buffer(cx);
            assert_eq!(e.buffer_name(), "*scratch*");

            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("welcome".into()),
            );
            e.buffer_switcher_new_buffer(cx);
            assert_eq!(e.buffer_name(), "[No Name]<2>");
        });
    }

    #[gpui::test]
    fn buffer_switcher_shows_connected_remote_buffers_and_host_trigger(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://kyles-mac-mini-rex.tail5582f.ts.net",
                vec![(10, "onebee", false), (20, "macros", true)],
            );

            // Make a remote buffer active.
            e.switch_to_doc(make_remote_proxy("mac-mini", 20, "macros"));

            e.buffer_switcher_toggle(cx);
            let view = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(view.trigger_remote);
            assert_eq!(view.trigger_label.as_ref(), "mac-mini");
            assert_eq!(
                view.trigger_subtitle.as_deref(),
                Some("kyles-mac-mini-rex.tail5582f.ts.net")
            );

            // Local group must NOT include the remote proxy buffer; collapsed
            // Special section sits at the bottom holding `*scratch*`.
            assert_eq!(view.groups.len(), 3);
            assert_eq!(view.groups[0].status, BufferSwitcherHostStatus::Local);
            assert!(
                !view.groups[0]
                    .rows
                    .iter()
                    .any(|r| r.label.as_ref().contains("macros"))
            );
            assert_eq!(
                view.groups[2].status,
                BufferSwitcherHostStatus::Special {
                    expanded: false,
                    count: 1,
                }
            );

            // Remote group shows both remote buffers with `macros` active and modified.
            let remote_group = &view.groups[1];
            assert_eq!(remote_group.label.as_ref(), "mac-mini");
            assert_eq!(remote_group.status, BufferSwitcherHostStatus::Connected);
            assert_eq!(remote_group.rows.len(), 2);
            assert_eq!(remote_group.rows[0].label.as_ref(), "onebee");
            assert!(!remote_group.rows[0].active);
            assert_eq!(remote_group.rows[1].label.as_ref(), "macros");
            assert!(remote_group.rows[1].active);
            assert!(remote_group.rows[1].modified);
        });
    }

    #[gpui::test]
    fn buffer_switcher_keyboard_nav_and_add_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            for i in 0..13 {
                e.switch_to_doc(make_document(format!("file-{i:02}.rs"), None, ""));
            }
            // Switch back to file-00.rs (first visible row) so scroll starts at 0 on open.
            e.switch_to_buffer("file-00.rs", cx);

            // Open buffer switcher and navigate down past the viewport fold with arrows.
            e.buffer_switcher_toggle(cx);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT)
                    .scroll_offset,
                0.0
            );
            for _ in 0..13 {
                e.titlebar_dropdown_move(1, cx);
            }
            let down = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(down.selected, Some(12));
            assert!(down.scroll_offset > 0.0);

            // Navigate back up to the first row: scroll returns to 0 (header visible).
            for _ in 0..12 {
                e.titlebar_dropdown_move(-1, cx);
            }
            let top = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(top.selected, Some(0));
            assert_eq!(top.scroll_offset, 0.0);
        });
    }

    #[gpui::test]
    fn titlebar_tabs_scope_strictly_to_active_local_or_remote_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Create two local buffers alongside *scratch*.
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            e.switch_to_doc(make_document("Cargo.toml".into(), None, ""));

            // Connect two remote hosts with distinct buffers.
            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://mac-mini.ts.net",
                vec![(10, "onebee", false), (20, "macros", true)],
            );
            add_connected_host(
                e,
                2,
                "workstation",
                "https://workstation.ts.net",
                vec![(30, "server.rs", false)],
            );

            // Also open a remote proxy buffer in the background, then return to local.
            e.switch_to_doc(make_remote_proxy("mac-mini", 20, "macros"));
            e.switch_to_buffer("main.rs", cx);

            // 1. Local buffer active -> ONLY non-special local buffers appear by default.
            let local_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = local_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);
            assert!(local_tabs[0].active);
            assert!(!local_tabs[1].active);

            // Clicking a local pill tab switches buffers without reordering tabs.
            let cargo_target = local_tabs[1].target.clone();
            e.titlebar_tab_activate(&cargo_target, cx);
            assert_eq!(e.buffer_name(), "Cargo.toml");
            let after_click = e.titlebar_tabs();
            let labels: Vec<&str> = after_click.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);
            assert!(after_click[1].active);

            // 2. Remote host buffer active -> ONLY that remote host's buffers appear.
            e.switch_to_buffer("mac-mini:macros", cx);
            let mini_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = mini_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["onebee", "macros"]);
            assert!(!mini_tabs[0].active);
            assert!(mini_tabs[1].active);
            assert!(mini_tabs[1].modified);

            // 3. Switching to a second remote host shows ONLY that host's buffers.
            e.switch_to_doc(make_remote_proxy("workstation", 30, "server.rs"));
            let ws_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = ws_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["server.rs"]);
            assert!(ws_tabs[0].active);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT)
                    .trigger_label
                    .as_ref(),
                "workstation"
            );

            // 4. Host header click switches cleanly back to local workspace.
            e.buffer_switcher_select_host(None, cx);
            assert!(e.active.remote.is_none());
            let back_local = e.titlebar_tabs();
            let labels: Vec<&str> = back_local.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);

            // 5. Right-click on a pill tab opens the buffer context menu.
            e.titlebar_tab_open_context_menu(&back_local[0].target, point(px(200.), px(20.)), cx);
            assert!(e.context_menu_view().is_some());

            // 6. Close button / middle-click removes a clean local buffer tab;
            //    `*Messages*` created by the echo remains hidden while special
            //    buffers are off.
            e.titlebar_tab_close(&back_local[1].target, cx);
            let after_close: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(after_close, vec!["main.rs"]);

            // 7. Closing a modified connected remote tab prompts for confirmation;
            //    closing a clean connected remote tab kills it immediately.
            e.switch_to_buffer("mac-mini:macros", cx);
            let mini_tabs = e.titlebar_tabs();
            let clean_remote = mini_tabs
                .iter()
                .find(|t| t.label == "onebee")
                .unwrap()
                .target
                .clone();
            let modified_remote = mini_tabs
                .iter()
                .find(|t| t.label == "macros")
                .unwrap()
                .target
                .clone();

            e.titlebar_tab_close(&modified_remote, cx);
            assert!(matches!(
                e.minibuffer.as_ref().map(|m| &m.purpose),
                Some(MinibufferPurpose::Confirm(PendingAction::KillRemoteBuffer {
                    alias,
                    buf_id,
                    full_name,
                })) if alias == "mac-mini" && *buf_id == 20 && full_name == "mac-mini:macros"
            ));
            e.mb_abort(cx);
            assert!(e.has_buffer("mac-mini:macros"));

            e.titlebar_tab_close(&clean_remote, cx);
            assert!(e.minibuffer.is_none());
            assert_eq!(
                e.status.as_ref(),
                "multiplexer: killed mac-mini:onebee on host"
            );
        });
    }

    #[test]
    fn buffer_tab_tier_classifies_tools_companions_internals_and_welcome() {
        // Regular files and terminals -> Primary.
        assert_eq!(
            classify_buffer_tier("main.rs", "rust", None, false, false),
            BufferTabTier::Primary
        );
        assert_eq!(
            classify_buffer_tier("*terminal*", "term-mode", Some("term"), true, true),
            BufferTabTier::Primary
        );
        // Interactive first-class tools and custom plugin modes -> Primary.
        for (name, mode) in [
            ("*magit*", "magit-status"),
            ("*dired*", "dired-mode"),
            ("*Org Agenda*", "org-agenda-mode"),
            ("*feeds-search*", "feeds-search-mode"),
            ("*feeds-entry*", "feeds-show-mode"),
            ("*skim*", "skim-mode"),
            ("*ediff*", "ediff-mode"),
            ("*Ibuffer*", "ibuffer-mode"),
            ("*multiplexer*", "multiplexer-mode"),
            ("*plot*", "plot-mode"),
            ("*anvil*", "fundamental"),
            ("*shell*", "shell-mode"),
            ("*k8s*", "k8s-mode"),
            ("*psql*", "psql-dashboard-mode"),
            ("*agent-shell*", "agent-shell-mode"),
        ] {
            assert_eq!(
                classify_buffer_tier(name, mode, Some(mode), false, true),
                BufferTabTier::Primary,
                "expected {name} ({mode}) to be Primary"
            );
        }
        // Workspace companions -> Companion.
        for (name, mode) in [
            ("*dired-sidebar*", "dired-sidebar-mode"),
            ("*compilation*", "compile-mode"),
            ("*diagnostics*", "diagnostics-mode"),
            ("*grep*", "grep-mode"),
            ("*occur*", "occur-mode"),
            ("*lsp-xref*", "lsp-xref-mode"),
            ("*lsp-symbols*", "lsp-xref-mode"),
            ("*Shell Command Output*", "shell-output-mode"),
            ("*Async Shell Command*", "shell-output-mode"),
            ("*Term Output*", "compile-mode"),
            ("*Help*", "help-mode"),
            ("*apropos*", "help-mode"),
            ("*bindings*", "help-mode"),
            ("*vundo*", "vundo-mode"),
            ("*dap-console*", "dap-console-mode"),
            ("*magit-diff*", "magit-diff-mode"),
            ("*magit-log*", "magit-log-mode"),
            ("*magit-commit*", "magit-log-mode"),
            ("*org-roam-backlinks*", "org-roam-backlinks-mode"),
        ] {
            assert_eq!(
                classify_buffer_tier(name, mode, Some(mode), false, true),
                BufferTabTier::Companion,
                "expected {name} ({mode}) to be Companion"
            );
        }
        // Internal / plumbing -> Internal.
        for (name, mode) in [
            ("*scratch*", "scheme"),
            ("*Messages*", "fundamental"),
            ("*which-key*", "which-key-mode"),
            ("*magit-process*", "magit-log-mode"),
            ("*Register List*", "help-mode"),
            ("*licenses*", "help-mode"),
            ("*skim-source*", "skim-source-mode"),
            ("*unknown-internal*", "fundamental"),
        ] {
            assert_eq!(
                classify_buffer_tier(name, mode, Some(mode), false, true),
                BufferTabTier::Internal,
                "expected {name} ({mode}) to be Internal"
            );
        }
        // Disposable startup screen -> Placeholder.
        assert_eq!(
            classify_buffer_tier(
                "*welcome*",
                "welcome-mode",
                Some("welcome-mode"),
                false,
                true
            ),
            BufferTabTier::Placeholder
        );
    }

    #[gpui::test]
    fn special_buffers_use_three_tiers_collapsible_section_and_search(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Normal file + terminal + Primary tool (*magit*) + Companion (*Help*,
            // *compilation*) + Internal (*scratch*, *Messages*) + Placeholder (*welcome*).
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            let mut term_doc = make_document("zsh · macros".into(), None, "");
            term_doc.special = Some("term".into());
            e.switch_to_doc(term_doc);
            let mut magit_doc = make_document("*magit*".into(), None, "");
            magit_doc.special = Some("magit-status".into());
            e.switch_to_doc(magit_doc);
            let mut help_doc = make_document("*Help*".into(), None, "");
            help_doc.special = Some("help-mode".into());
            e.switch_to_doc(help_doc);
            let mut messages_doc = make_document("*Messages*".into(), None, "");
            messages_doc.special = None;
            e.switch_to_doc(messages_doc);
            let mut welcome_doc = make_document("*welcome*".into(), None, "");
            welcome_doc.special = Some("welcome-mode".into());
            e.switch_to_doc(welcome_doc);
            e.switch_to_buffer("main.rs", cx);

            // Remote host with file, terminal, Primary tool (*magit*), and Companion (*Help*).
            let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
            e.multiplexer_clients.connections.insert(
                "mac-mini".into(),
                crate::editor::multiplexer_client::MultiplexerHostConnection {
                    conn_id: 1,
                    alias: "mac-mini".into(),
                    url: "https://mac-mini.ts.net".into(),
                    handle,
                    client_id: 1,
                    last_session_id: None,
                    session: None,
                    remote_buffers: vec![
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 1,
                            name: "app.rs".into(),
                            kind: crate::multiplexer::BufferKind::Text,
                            major_mode: "rust".into(),
                            path: None,
                            modified: false,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 2,
                            name: "*terminal*".into(),
                            kind: crate::multiplexer::BufferKind::Terminal,
                            major_mode: "term-mode".into(),
                            path: None,
                            modified: false,
                            read_only: false,
                            rev: 1,
                            special_mode: Some("term".into()),
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 3,
                            name: "*magit*".into(),
                            kind: crate::multiplexer::BufferKind::Special,
                            major_mode: "magit-status".into(),
                            path: None,
                            modified: false,
                            read_only: true,
                            rev: 1,
                            special_mode: Some("magit-status".into()),
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 4,
                            name: "*Help*".into(),
                            kind: crate::multiplexer::BufferKind::Special,
                            major_mode: "help-mode".into(),
                            path: None,
                            modified: false,
                            read_only: true,
                            rev: 1,
                            special_mode: Some("help-mode".into()),
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        },
                    ],
                    remote_tab_groups: Vec::new(),
                    last_active_remote_group_id: None,
                    connected: true,
                    last_error: None,
                },
            );

            // 1. Title-bar tabs include files, terminals, and first-class tools (*magit*),
            //    while excluding companions (*Help*), internals (*scratch*, *Messages*), and *welcome*.
            let tabs: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(tabs, vec!["main.rs", "zsh · macros", "*magit*"]);

            // 2. Switcher at rest: Default has Primary buffers, remote host has Primary
            //    buffers, and bottom "Special" section is collapsed with count 3
            //    (*scratch*, *Help*, *Messages* — NOT *welcome*).
            e.buffer_switcher_toggle(cx);
            let view_collapsed = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(view_collapsed.groups.len(), 3);
            let dd_local: Vec<&str> = view_collapsed.groups[0]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(dd_local, vec!["main.rs", "zsh · macros", "*magit*"]);
            let dd_remote: Vec<&str> = view_collapsed.groups[1]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(dd_remote, vec!["app.rs", "*terminal*", "*magit*"]);
            assert_eq!(view_collapsed.groups[2].label.as_ref(), "Special");
            assert_eq!(
                view_collapsed.groups[2].status,
                BufferSwitcherHostStatus::Special {
                    expanded: false,
                    count: 3,
                }
            );
            assert!(view_collapsed.groups[2].rows.is_empty());

            // 3. Expanding the Special section keeps the dropdown open and lists
            //    *scratch*, *Help*, and *Messages* (still excluding *welcome*),
            //    without polluting the title-bar tabs.
            e.buffer_switcher_toggle_special_section(cx);
            let view_expanded = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(view_expanded.open);
            assert_eq!(
                view_expanded.groups[2].status,
                BufferSwitcherHostStatus::Special {
                    expanded: true,
                    count: 3,
                }
            );
            let special_rows: Vec<&str> = view_expanded.groups[2]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(special_rows, vec!["*scratch*", "*Help*", "*Messages*"]);
            let tabs_still_clean: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(tabs_still_clean, vec!["main.rs", "zsh · macros", "*magit*"]);

            // 4. Closing and reopening resets Special back to collapsed.
            e.titlebar_dropdown_close(cx);
            e.buffer_switcher_toggle(cx);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT).groups[2].status,
                BufferSwitcherHostStatus::Special {
                    expanded: false,
                    count: 3,
                }
            );

            // 5. Filtering automatically matches and expands both local and remote
            //    special buffers without expanding the section manually.
            e.titlebar_dropdown_input("help", cx);
            let filtered = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(filtered.groups.len(), 2);
            assert_eq!(filtered.groups[0].label.as_ref(), "mac-mini");
            assert_eq!(filtered.groups[0].rows[0].label.as_ref(), "*Help*");
            assert!(filtered.groups[0].rows[0].dimmed);
            assert_eq!(filtered.groups[1].label.as_ref(), "Special");
            assert_eq!(
                filtered.groups[1].status,
                BufferSwitcherHostStatus::Special {
                    expanded: true,
                    count: 1,
                }
            );
            assert_eq!(filtered.groups[1].rows[0].label.as_ref(), "*Help*");

            // Remote tabs also include *magit* (Primary) and hide *Help* (Companion).
            e.titlebar_dropdown_close(cx);
            e.switch_to_doc(make_remote_proxy("mac-mini", 1, "app.rs"));
            let remote_tabs: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(remote_tabs, vec!["app.rs", "*terminal*", "*magit*"]);
        });
    }

    #[gpui::test]
    fn workspace_tab_prioritizes_primary_panes_over_companions_and_ignores_welcome(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Put a companion (*dired-sidebar*) in pane 0 and a real file in pane 1.
            let mut sidebar = make_document("*dired-sidebar*".into(), None, "");
            sidebar.special = Some("dired-sidebar-mode".into());
            e.switch_to_doc(sidebar);

            e.split_window(SplitAxis::Horizontal, cx);
            let right_pane = e.layout.leaves()[1];
            e.select_pane(right_pane, cx);
            let main_rs = make_document(
                "main.rs".into(),
                Some(std::path::PathBuf::from("/tmp/myproject/src/main.rs")),
                "fn main() {}\n",
            );
            e.switch_to_doc(main_rs);

            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 1);
            // Primary pane (Rust) takes the front icon ahead of Folder (sidebar),
            // and the workspace folder label comes from main.rs's directory.
            assert_eq!(tabs[0].icons, vec![TabIcon::Rust, TabIcon::Folder]);
            assert_eq!(tabs[0].icon, TabIcon::Rust);
            assert_eq!(tabs[0].label.as_ref(), "src");
            // Hover popover still exposes both panes in pane-open order.
            let titles: Vec<&str> = tabs[0].buffers.iter().map(|b| b.title.as_ref()).collect();
            assert_eq!(titles, vec!["*dired-sidebar*", "main.rs"]);

            // If *welcome* is ever in pane 0 beside a real buffer, *welcome* is
            // omitted from icons, popover, and panel count.
            e.select_pane(e.layout.leaves()[0], cx);
            let mut welcome = make_document("*welcome*".into(), None, "");
            welcome.special = Some("welcome-mode".into());
            e.switch_to_doc(welcome);

            let tabs_with_welcome = e.titlebar_tabs();
            assert_eq!(tabs_with_welcome.len(), 1);
            assert_eq!(tabs_with_welcome[0].label.as_ref(), "main.rs");
            assert!(tabs_with_welcome[0].subtitle.is_none());
            assert_eq!(tabs_with_welcome[0].icons, vec![TabIcon::Rust]);
            let titles: Vec<&str> = tabs_with_welcome[0]
                .buffers
                .iter()
                .map(|b| b.title.as_ref())
                .collect();
            assert_eq!(titles, vec!["main.rs"]);
        });
    }

    #[gpui::test]
    fn titlebar_tabs_and_pane_headers_resolve_agent_and_file_icons(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            e.switch_to_doc(make_document("notes.org".into(), None, ""));
            for agent_name in [
                "Antigravity · add icons",
                "Claude · fix tests",
                "Cursor · refactor",
                "Codex · review",
                "zsh · cargo test",
            ] {
                let mut term_doc = make_document(agent_name.into(), None, "");
                term_doc.special = Some("term".into());
                e.switch_to_doc(term_doc);
            }
            e.switch_to_buffer("Claude · fix tests", cx);

            let tabs = e.titlebar_tabs();
            let pairs: Vec<(&str, TabIcon)> =
                tabs.iter().map(|t| (t.label.as_ref(), t.icon)).collect();
            assert_eq!(
                pairs,
                vec![
                    ("main.rs", TabIcon::Rust),
                    ("notes.org", TabIcon::Org),
                    ("Antigravity · add icons", TabIcon::Antigravity),
                    ("Claude · fix tests", TabIcon::Claude),
                    ("Cursor · refactor", TabIcon::Cursor),
                    ("Codex · review", TabIcon::Codex),
                    ("zsh · cargo test", TabIcon::Terminal),
                ]
            );
            // Active pane header resolves the same icon as the active tab.
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Claude);

            // Switching active buffer updates the pane header icon in lockstep.
            e.switch_to_buffer("Antigravity · add icons", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Antigravity);
            e.switch_to_buffer("main.rs", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Rust);
            e.switch_to_buffer("*scratch*", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Macros);
        });
    }

    #[gpui::test]
    fn multi_panel_workspace_collapses_into_one_tab_and_plus_creates_new_workspace(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Workspace 1: open two panels side-by-side (zsh first, then Antigravity).
            let mut zsh = make_document("zsh · macros".into(), None, "");
            zsh.special = Some("term".into());
            e.switch_to_doc(zsh);

            e.split_window(SplitAxis::Horizontal, cx);
            let right_pane = e.layout.leaves()[1];
            e.select_pane(right_pane, cx);
            let mut agy = make_document("Antigravity · Add icons to tabs".into(), None, "");
            agy.special = Some("term".into());
            e.switch_to_doc(agy);

            // Both panels collapse into ONE workspace tab with receding stacked
            // icons placing the currently focused pane (`Antigravity`) in front
            // and `Terminal` receding behind it.
            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 1);
            assert!(tabs[0].active);
            assert_eq!(tabs[0].icons, vec![TabIcon::Antigravity, TabIcon::Terminal]);
            assert_eq!(tabs[0].buffers.len(), 2);
            assert_eq!(tabs[0].buffers[0].title.as_ref(), "zsh · macros");
            assert_eq!(
                tabs[0].buffers[1].title.as_ref(),
                "Antigravity · Add icons to tabs"
            );
            let ws1_target = tabs[0].target.clone();
            let ws1_id = match ws1_target {
                TitlebarTabTarget::Workspace { id } => id,
                other => panic!("expected Workspace tab target, got {other:?}"),
            };

            // Shifting focus back to pane 0 (`zsh · macros`) moves `Terminal` to
            // the front of the stack; shifting back to pane 1 puts `Antigravity`
            // in front again.
            let left_pane = e.layout.leaves()[0];
            e.select_pane(left_pane, cx);
            assert_eq!(
                e.titlebar_tabs()[0].icons,
                vec![TabIcon::Terminal, TabIcon::Antigravity]
            );
            e.select_pane(right_pane, cx);
            assert_eq!(
                e.titlebar_tabs()[0].icons,
                vec![TabIcon::Antigravity, TabIcon::Terminal]
            );

            // Clicking "+" adds a second independent workspace tab with 1 fresh panel.
            e.new_workspace_tab(cx);
            assert_eq!(e.layout.leaves().len(), 1);
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));

            let two_tabs = e.titlebar_tabs();
            assert_eq!(two_tabs.len(), 2);
            assert!(!two_tabs[0].active);
            assert_eq!(
                two_tabs[0].icons,
                vec![TabIcon::Antigravity, TabIcon::Terminal]
            );
            assert!(two_tabs[1].active);
            assert_eq!(two_tabs[1].label.as_ref(), "main.rs");
            assert_eq!(two_tabs[1].icons, vec![TabIcon::Rust]);

            // Clicking the first buffer inside Workspace 1's hover popover restores
            // Workspace 1's 2-panel layout AND focuses pane 0 (`zsh · macros`),
            // moving `Terminal` to the front of Workspace 1's icon stack.
            let first_pane_id = two_tabs[0].buffers[0].pane_id.unwrap();
            e.activate_workspace_pane(ws1_id, first_pane_id, cx);
            assert_eq!(e.layout.leaves().len(), 2);
            assert_eq!(e.selected_pane, first_pane_id);
            assert_eq!(e.active.name, "zsh · macros");
            assert_eq!(
                e.titlebar_tabs()[0].icons,
                vec![TabIcon::Terminal, TabIcon::Antigravity]
            );

            // Adding a 3rd and 4th pane caps the stack at 2 icons, always keeping
            // the focused pane's icon in front.
            e.split_window(SplitAxis::Vertical, cx);
            let third_pane = *e.layout.leaves().iter().max().unwrap();
            e.select_pane(third_pane, cx);
            e.switch_to_doc(make_document("lib.rs".into(), None, ""));
            e.split_window(SplitAxis::Vertical, cx);
            let fourth_pane = *e.layout.leaves().iter().max().unwrap();
            e.select_pane(fourth_pane, cx);
            e.switch_to_doc(make_document("app.py".into(), None, ""));
            assert_eq!(
                e.titlebar_tabs()[0].icons,
                vec![TabIcon::Python, TabIcon::Terminal]
            );
            e.select_pane(third_pane, cx);
            assert_eq!(
                e.titlebar_tabs()[0].icons,
                vec![TabIcon::Rust, TabIcon::Terminal]
            );

            // Closing Workspace 1 switches cleanly to Workspace 2 (`main.rs`).
            e.close_workspace_tab(ws1_id, cx);
            assert_eq!(e.layout.leaves().len(), 1);
            assert_eq!(e.active.name, "main.rs");
        });
    }

    #[gpui::test]
    fn new_workspace_tab_from_special_buffers_does_not_turn_special_into_tab(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        cx.update(|cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("terminal".into()),
            );
        });
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // 1. After closing all normal buffers, only special buffers remain
            //    (`*scratch*` and `*Messages*`) and the title bar has no tabs.
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            e.kill_buffer(cx);
            assert_eq!(e.workspace_tabs.len(), 1);
            assert_ne!(doc_tab_tier(&e.active), BufferTabTier::Primary);
            assert!(e.titlebar_tabs().is_empty());

            // Clicking "+" while on `*scratch*` (or `*Messages*` / `*Help*`)
            // reuses the sole workspace tab in place instead of stranding the
            // special buffer as its own tab alongside the new terminal.
            e.switch_to_buffer("*scratch*", cx);
            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 1);
            assert!(e.pane(0).unwrap().ephemeral_initial);

            let mut term = make_document("zsh · macros".into(), None, "");
            term.special = Some("term".into());
            e.switch_to_doc(term);

            let tabs = e.titlebar_tabs();
            let labels: Vec<&str> = tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["zsh · macros"]);
            assert!(tabs[0].active);
            assert!(
                e.has_buffer("*scratch*"),
                "*scratch* remains accessible in Special even though it is not a tab"
            );

            // 2. Clicking "+" again while on the new Primary terminal DOES open
            //    a second workspace tab.
            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 2);
            let mut term2 = make_document("zsh · macros<2>".into(), None, "");
            term2.special = Some("term".into());
            e.switch_to_doc(term2);
            let two_labels: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(two_labels, vec!["zsh · macros", "zsh · macros<2>"]);

            // 3. Killing the active tab's buffer so that tab falls back to a
            //    special buffer never surfaces that special buffer as a tab;
            //    clicking "+" from it reuses that tab slot cleanly.
            e.kill_buffer(cx);
            assert_ne!(doc_tab_tier(&e.active), BufferTabTier::Primary);
            let after_kill: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(after_kill, vec!["zsh · macros"]);

            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 2);
            let mut term3 = make_document("zsh · macros<3>".into(), None, "");
            term3.special = Some("term".into());
            e.switch_to_doc(term3);
            let after_plus: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(after_plus, vec!["zsh · macros", "zsh · macros<3>"]);
        });
    }

    #[gpui::test]
    fn new_workspace_tab_from_companion_or_special_preserves_background_primary_tabs(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        cx.update(|cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("terminal".into()),
            );
        });
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Single-pane workspace with a background Primary file (`main.rs`)
            // while currently viewing a Companion special buffer (`*Help*`).
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            let mut help = make_document("*Help*".into(), None, "help text");
            help.special = Some("help-mode".into());
            e.switch_to_doc(help);
            assert_eq!(e.workspace_tabs.len(), 1);
            let before: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(before, vec!["main.rs"]);

            // Clicking "+" reuses the single workspace tab so `main.rs` stays in
            // the title bar and `*Help*` does not turn into a tab.
            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 1);
            let mut term = make_document("zsh · macros".into(), None, "");
            term.special = Some("term".into());
            e.switch_to_doc(term);
            let after: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(after, vec!["main.rs", "zsh · macros"]);
        });
    }

    #[test]
    fn new_buffer_menu_defaults_core_buffers_and_separated_agents() {
        // With installed agents: core 5 buffers, one horizontal separator, then agents.
        let agents = vec![
            (AiAgent::Claude, "claude".to_string()),
            (AiAgent::Codex, "codex".to_string()),
        ];
        let (rows, actions) = resolve_new_buffer_menu_rows(None, &agents);
        assert_eq!(rows.len(), 8);
        assert_eq!(actions.len(), 7);
        assert!(matches!(
            &rows[0],
            NewBufferMenuRow::Item { label, icon: TabIcon::File, selectable_index: 0, action: NewBufferMenuAction::NewEmptyBuffer }
            if label.as_ref() == "New Text Buffer"
        ));
        assert!(matches!(
            &rows[1],
            NewBufferMenuRow::Item { label, icon: TabIcon::Terminal, selectable_index: 1, action: NewBufferMenuAction::Terminal }
            if label.as_ref() == "Terminal"
        ));
        assert!(matches!(
            &rows[2],
            NewBufferMenuRow::Item { label, icon: TabIcon::Grid, selectable_index: 2, action: NewBufferMenuAction::NewGridBuffer }
            if label.as_ref() == "Spreadsheet"
        ));
        assert!(matches!(
            &rows[3],
            NewBufferMenuRow::Item { label, icon: TabIcon::Prose, selectable_index: 3, action: NewBufferMenuAction::NewProseBuffer }
            if label.as_ref() == "Writer"
        ));
        assert!(matches!(
            &rows[4],
            NewBufferMenuRow::Item { label, icon: TabIcon::Macros, selectable_index: 4, action: NewBufferMenuAction::Scratch }
            if label.as_ref() == "Scratch"
        ));
        assert_eq!(rows[5], NewBufferMenuRow::Separator);
        assert!(matches!(
            &rows[6],
            NewBufferMenuRow::Item { label, icon: TabIcon::Claude, selectable_index: 5, action: NewBufferMenuAction::TermProgram(p) }
            if label.as_ref() == "Claude" && p == "claude"
        ));
        assert!(matches!(
            &rows[7],
            NewBufferMenuRow::Item { label, icon: TabIcon::Codex, selectable_index: 6, action: NewBufferMenuAction::TermProgram(p) }
            if label.as_ref() == "Codex" && p == "codex"
        ));

        // With no installed agents: trailing separator is stripped automatically.
        let (rows_no_agents, actions_no_agents) = resolve_new_buffer_menu_rows(None, &[]);
        assert_eq!(rows_no_agents.len(), 5);
        assert_eq!(actions_no_agents.len(), 5);
        assert!(
            rows_no_agents
                .iter()
                .all(|r| !matches!(r, NewBufferMenuRow::Separator)),
            "expected no dangling separator when no coding agents are detected"
        );
    }

    #[gpui::test]
    fn new_buffer_menu_scheme_configuration_supports_groups_separators_and_hashes(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.new_buffer_menu_set_detected_agents_for_test(vec![(
                AiAgent::Antigravity,
                "agy".to_string(),
            )]);
            e.run_script_blocking(
                r#"
                (set-option "new-buffer-menu"
                  (list
                    'separator
                    (list "Blank" 'new-empty-buffer)
                    (list "Sheet" "grid" 'new-grid-buffer)
                    'separator
                    "---"
                    (hash 'label "Git Status" 'icon "git" 'command 'magit-status)
                    (hash 'label "Monitor" 'icon "terminal" 'program "htop")
                    (list "Notes" "org" 'open-file "/tmp/notes.org")
                    (hash 'type 'separator)
                    'agents
                    'separator))
                "#,
                cx,
            );
            assert!(e.new_buffer_menu_open(cx));
            let view = e.new_buffer_menu_view(cx);
            assert!(view.open);
            // Leading, duplicate, and trailing separators are normalized:
            // [Blank, Sheet, Sep, Git Status, Monitor, Notes, Sep, Antigravity]
            assert_eq!(view.rows.len(), 8);
            assert!(matches!(
                &view.rows[0],
                NewBufferMenuRow::Item { label, icon: TabIcon::File, selectable_index: 0, action: NewBufferMenuAction::NewEmptyBuffer }
                if label.as_ref() == "Blank"
            ));
            assert!(matches!(
                &view.rows[1],
                NewBufferMenuRow::Item { label, icon: TabIcon::Grid, selectable_index: 1, action: NewBufferMenuAction::NewGridBuffer }
                if label.as_ref() == "Sheet"
            ));
            assert_eq!(view.rows[2], NewBufferMenuRow::Separator);
            assert!(matches!(
                &view.rows[3],
                NewBufferMenuRow::Item { label, icon: TabIcon::Git, selectable_index: 2, action: NewBufferMenuAction::Command { name, arg: None } }
                if label.as_ref() == "Git Status" && name == "magit-status"
            ));
            assert!(matches!(
                &view.rows[4],
                NewBufferMenuRow::Item { label, icon: TabIcon::Terminal, selectable_index: 3, action: NewBufferMenuAction::TermProgram(p) }
                if label.as_ref() == "Monitor" && p == "htop"
            ));
            assert!(matches!(
                &view.rows[5],
                NewBufferMenuRow::Item { label, icon: TabIcon::Org, selectable_index: 4, action: NewBufferMenuAction::Command { name, arg: Some(a) } }
                if label.as_ref() == "Notes" && name == "open-file" && a == "/tmp/notes.org"
            ));
            assert_eq!(view.rows[6], NewBufferMenuRow::Separator);
            assert!(matches!(
                &view.rows[7],
                NewBufferMenuRow::Item { label, icon: TabIcon::Antigravity, selectable_index: 5, action: NewBufferMenuAction::TermProgram(p) }
                if label.as_ref() == "Antigravity" && p == "agy"
            ));

            // Extending `(default-new-buffer-menu)` from `scheme/core.scm` keeps
            // the core buffers + separated coding agents and appends custom groups.
            e.run_script_blocking(include_str!("../../scheme/core.scm"), cx);
            e.run_script_blocking(
                r#"
                (set-option "new-buffer-menu"
                  (append (default-new-buffer-menu)
                          (list 'separator
                                (list "Git Status" "git" 'magit-status))))
                "#,
                cx,
            );
            let extended = e.new_buffer_menu_view(cx);
            // [New Text Buffer, Terminal, Spreadsheet, Prose Writer, Scratch, Sep, Antigravity, Sep, Git Status]
            assert_eq!(extended.rows.len(), 9);
            assert_eq!(extended.rows[5], NewBufferMenuRow::Separator);
            assert_eq!(extended.rows[7], NewBufferMenuRow::Separator);
            assert!(matches!(
                &extended.rows[8],
                NewBufferMenuRow::Item { label, icon: TabIcon::Git, selectable_index: 6, action: NewBufferMenuAction::Command { name, arg: None } }
                if label.as_ref() == "Git Status" && name == "magit-status"
            ));
        });
    }

    #[gpui::test]
    fn new_buffer_menu_activates_items_in_new_workspace_tabs_and_supports_keys(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.new_buffer_menu_set_detected_agents_for_test(vec![]);
            // Start with a Primary file buffer in workspace tab 1.
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            assert_eq!(e.workspace_tabs.len(), 1);

            // Open menu and pick "Spreadsheet" (index 2) via keyboard navigation.
            assert!(e.new_buffer_menu_open(cx));
            assert!(e.titlebar_dropdown_open());
            e.titlebar_dropdown_move(1, cx); // -> 0 (New Text Buffer)
            e.titlebar_dropdown_move(1, cx); // -> 1 (Terminal)
            e.titlebar_dropdown_move(1, cx); // -> 2 (Spreadsheet)
            assert_eq!(e.new_buffer_menu_view(cx).selected, Some(2));
            e.titlebar_dropdown_select_current(cx);

            assert!(!e.new_buffer_menu_is_open());
            assert_eq!(e.workspace_tabs.len(), 2);
            assert_eq!(e.active.name, "[Spreadsheet]");
            assert!(e.active.grid.is_some());
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);
            assert_eq!(e.tab_icon_for_doc(&e.active), TabIcon::Grid);

            // Open menu again and activate "New Text Buffer" (index 0).
            assert!(e.new_buffer_menu_open(cx));
            e.new_buffer_menu_activate(0, cx);
            assert_eq!(e.workspace_tabs.len(), 3);
            assert_eq!(e.active.name, "[No Name]");

            // Open menu and activate "Writer" (index 3).
            assert!(e.new_buffer_menu_open(cx));
            e.new_buffer_menu_activate(3, cx);
            assert_eq!(e.workspace_tabs.len(), 4);
            assert_eq!(e.active.name, "untitled.md");
            assert!(e.active.prose.is_some());
            assert_eq!(e.tab_icon_for_doc(&e.active), TabIcon::Prose);

            // Open menu and activate "Scratch" (index 4).
            assert!(e.new_buffer_menu_open(cx));
            e.new_buffer_menu_activate(4, cx);
            assert_eq!(e.workspace_tabs.len(), 5);
            assert_eq!(e.active.name, "*scratch*");

            // Opening menu and closing via `titlebar_dropdown_close` leaves tabs untouched.
            assert!(e.new_buffer_menu_open(cx));
            e.titlebar_dropdown_close(cx);
            assert!(!e.new_buffer_menu_is_open());
            assert_eq!(e.workspace_tabs.len(), 5);
        });
    }

    #[gpui::test]
    fn plugin_custom_icons_drive_titlebar_tabs_pane_headers_and_new_buffer_menu(
        cx: &mut TestAppContext,
    ) {
        let dir =
            std::env::temp_dir().join(format!("macros-e2e-plugin-icon-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let icon_path = dir.join("psql.png");
        image::RgbaImage::from_pixel(32, 32, image::Rgba([45, 110, 210, 255]))
            .save_with_format(&icon_path, image::ImageFormat::Png)
            .unwrap();

        let icon_name = "test-e2e-psql";
        struct Cleanup(&'static str, std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                crate::tab_icons::unregister_custom_icon(self.0);
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let _cleanup = Cleanup(icon_name, dir.clone());

        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.run_script_blocking(include_str!("../../scheme/core.scm"), cx);
            e.run_script_blocking(include_str!("../../scheme/package.scm"), cx);

            // Register a custom plugin icon with a Primary tab tier via Scheme `(define-icon …)`.
            let script = format!(
                r#"(define-icon "{icon_name}" {}
                     'modes '("test-e2e-psql-mode")
                     'buffers '("*test-e2e-psql*")
                     'tier 'primary)"#,
                crate::script::steel_quote(&icon_path.to_string_lossy()),
            );
            e.run_script_blocking(&script, cx);

            let custom_icon = TabIcon::from_name(icon_name)
                .expect("Scheme define-icon should register the custom icon");

            // A plugin `*special*` buffer matching the registered mode gets the
            // custom icon in BOTH its buffer title header (`pane_tab_icon`) AND
            // the title-bar tab strip (`titlebar_tabs`), and is promoted to Primary.
            let psql_doc = make_special_document(
                "*test-e2e-psql*".into(),
                "test-e2e-psql-mode",
                "SELECT 1;\n",
            );
            assert_eq!(doc_tab_tier(&psql_doc), BufferTabTier::Primary);
            e.switch_to_doc(psql_doc);
            assert_eq!(e.pane_tab_icon(e.selected_pane), custom_icon);

            let tabs = e.titlebar_tabs();
            assert!(
                tabs.iter()
                    .any(|t| t.label.as_ref() == "*test-e2e-psql*" && t.icons == vec![custom_icon]),
                "expected custom icon on Primary titlebar tab, got {tabs:?}"
            );

            // `(set-buffer-icon ...)` overrides an arbitrary file buffer's icon
            // in both pane header and tab bar, and `""` clears it back.
            e.switch_to_doc(make_document("notes.txt".into(), None, "hello\n"));
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Text);

            e.run_script_blocking(&format!(r#"(set-buffer-icon "{icon_name}")"#), cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), custom_icon);
            assert!(
                e.titlebar_tabs()
                    .iter()
                    .any(|t| t.label.as_ref() == "notes.txt" && t.icons == vec![custom_icon])
            );

            e.run_script_blocking(r#"(set-buffer-icon "git")"#, cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Git);

            e.run_script_blocking(r#"(set-buffer-icon "")"#, cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Text);

            // Custom-mode `*special*` buffers default to Primary and can be
            // opted down with `(set-buffer-tab-tier ...)` or
            // `(define-mode-tab-tier ...)` without a custom raster icon.
            let custom_special = make_special_document(
                "*test-custom-tool*".into(),
                "test-custom-tool-mode",
                "output\n",
            );
            assert_eq!(doc_tab_tier(&custom_special), BufferTabTier::Primary);
            e.switch_to_doc(custom_special);
            e.run_script_blocking(r#"(set-buffer-tab-tier "companion")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Companion);
            e.run_script_blocking(r#"(set-buffer-tab-tier "")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);

            e.run_script_blocking(
                r#"(define-mode-tab-tier "test-custom-tool-mode" "companion")"#,
                cx,
            );
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Companion);
            e.run_script_blocking(r#"(define-mode-tab-tier "test-custom-tool-mode" "")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);

            // Mode-less (`fundamental`) `*special*` buffers default to Internal
            // and can be promoted with `(set-buffer-tab-tier "primary")`.
            let fundamental_special =
                make_special_document("*test-internal-log*".into(), "fundamental", "log line\n");
            assert_eq!(doc_tab_tier(&fundamental_special), BufferTabTier::Internal);
            e.switch_to_doc(fundamental_special);
            e.run_script_blocking(r#"(set-buffer-tab-tier "primary")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);
            e.run_script_blocking(r#"(set-buffer-tab-tier "")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Internal);

            // `new-buffer-menu` resolves plugin-defined custom icon names too.
            e.new_buffer_menu_set_detected_agents_for_test(vec![]);
            e.run_script_blocking(
                &format!(
                    r#"(set-option "new-buffer-menu"
                         (list (list "Postgres" "{icon_name}" 'psql-open)))"#
                ),
                cx,
            );
            assert!(e.new_buffer_menu_open(cx));
            let menu = e.new_buffer_menu_view(cx);
            assert!(matches!(
                menu.rows.first(),
                Some(NewBufferMenuRow::Item { label, icon, .. })
                if label.as_ref() == "Postgres" && *icon == custom_icon
            ));

            // `(undefine-icon ...)` removes the custom icon from the registry.
            e.run_script_blocking(&format!(r#"(undefine-icon "{icon_name}")"#), cx);
            assert!(TabIcon::from_name(icon_name).is_none());
        });
    }

    #[gpui::test]
    fn plugin_dashboard_in_new_tab_group_appears_in_titlebar_and_switcher(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Tab group 1: normal file buffer.
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;

            // Open a new tab group and launch a plugin dashboard with NO custom
            // icon manifest or explicit `(set-buffer-tab-tier ...)`.
            e.new_workspace_tab(cx);
            let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;
            assert_ne!(ws1_id, ws2_id);

            e.run_script_blocking(
                r#"(render-buffer "*k8s-dashboard*" "k8s-dashboard-mode" "PODS\nnginx\n" '())"#,
                cx,
            );
            assert_eq!(e.active.name, "*k8s-dashboard*");
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);

            // Title bar displays both tab groups with the dashboard active.
            let tabs = e.titlebar_tabs();
            let summary: Vec<(&str, bool)> =
                tabs.iter().map(|t| (t.label.as_ref(), t.active)).collect();
            assert_eq!(summary, vec![("main.rs", false), ("*k8s-dashboard*", true)]);

            // Buffer switcher places the plugin dashboard under Default (not Special).
            e.buffer_switcher_toggle(cx);
            let view = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            let default_rows: Vec<&str> = view.groups[0]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert!(
                default_rows.contains(&"*k8s-dashboard*"),
                "expected *k8s-dashboard* in Default group, got {default_rows:?}"
            );
            if let Some(special_group) = view.groups.iter().find(|g| g.label.as_ref() == "Special")
            {
                assert!(
                    !special_group
                        .rows
                        .iter()
                        .any(|r| r.label.as_ref() == "*k8s-dashboard*"),
                    "plugin dashboard should not be buried in Special"
                );
            }
            e.titlebar_dropdown_close(cx);

            // Opening another tab group via `+` creates tab group 3 instead of
            // overwriting the dashboard's tab group.
            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 3);
            let after_third: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert!(after_third.iter().any(|l| l == "main.rs"));
            assert!(after_third.iter().any(|l| l == "*k8s-dashboard*"));

            // Switching back to tab group 2 restores the dashboard cleanly.
            e.switch_workspace_tab(ws2_id, cx);
            assert_eq!(e.active.name, "*k8s-dashboard*");
        });
    }

    #[gpui::test]
    fn non_primary_buffer_in_new_tab_group_stays_visible_without_ghosting(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;

            // Open a new tab group and render a mode-less (`fundamental`)
            // special buffer (which classifies as Internal).
            e.new_workspace_tab(cx);
            let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;
            e.run_script_blocking(
                r#"(render-buffer "*plugin-log*" "fundamental" "ready\n" '())"#,
                cx,
            );
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Internal);

            // Tab group 2 remains visible and active in the title bar instead
            // of disappearing into an unreachable ghost tab group.
            let tabs = e.titlebar_tabs();
            let summary: Vec<(&str, bool)> =
                tabs.iter().map(|t| (t.label.as_ref(), t.active)).collect();
            assert_eq!(summary, vec![("main.rs", false), ("*plugin-log*", true)]);

            // Switching to tab group 1 keeps tab group 2 clickable in the title bar.
            e.switch_workspace_tab(ws1_id, cx);
            let tabs_from_ws1 = e.titlebar_tabs();
            let summary_ws1: Vec<(&str, bool)> = tabs_from_ws1
                .iter()
                .map(|t| (t.label.as_ref(), t.active))
                .collect();
            assert_eq!(
                summary_ws1,
                vec![("main.rs", true), ("*plugin-log*", false)]
            );

            // Switching back to tab group 2 and clicking `+` opens tab group 3
            // instead of overwriting `*plugin-log*`.
            e.switch_workspace_tab(ws2_id, cx);
            assert_eq!(e.active.name, "*plugin-log*");
            e.new_workspace_tab(cx);
            assert_eq!(e.workspace_tabs.len(), 3);

            // Killing `*plugin-log*` in tab group 2 resets its non-primary
            // visibility so the fallback `*scratch*` does not linger as a tab.
            e.switch_workspace_tab(ws2_id, cx);
            e.kill_buffer(cx);
            let tabs_after_kill: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert!(
                !tabs_after_kill.iter().any(|l| l == "*scratch*"),
                "fallback *scratch* after kill should not linger as a tab: {tabs_after_kill:?}"
            );
        });
    }

    #[gpui::test]
    fn render_buffer_preserves_tab_tier_and_icon_across_rerender(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            e.run_script_blocking(
                r#"(render-buffer "*test-preserve*" "test-preserve-mode" "v1\n" '())"#,
                cx,
            );
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Primary);
            e.run_script_blocking(r#"(set-buffer-tab-tier "companion")"#, cx);
            e.run_script_blocking(r#"(set-buffer-icon "git")"#, cx);
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Companion);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Git);

            // Background the buffer, then re-render it via `render-buffer`.
            e.switch_to_buffer("main.rs", cx);
            e.run_script_blocking(
                r#"(render-buffer "*test-preserve*" "test-preserve-mode" "v2\n" '())"#,
                cx,
            );
            assert_eq!(e.active.name, "*test-preserve*");
            assert_eq!(doc_tab_tier(&e.active), BufferTabTier::Companion);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Git);
        });
    }

    #[gpui::test]
    fn switching_to_single_pane_remote_host_and_back_preserves_local_tab_groups_and_splits(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Local Tab group 1: split with `local-a.rs` and a local terminal panel.
            e.switch_to_doc(make_document("local-a.rs".into(), None, "fn a() {}\n"));
            let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;
            e.split_window(SplitAxis::Horizontal, cx);
            let right_pane = e.layout.leaves()[1];
            e.select_pane(right_pane, cx);
            let mut local_term = make_document("zsh · local".into(), None, "");
            local_term.special = Some("term".into());
            e.switch_to_doc(local_term);
            let left_pane = e.layout.leaves()[0];
            e.select_pane(left_pane, cx);
            assert_eq!(e.active.name, "local-a.rs");
            assert_eq!(e.panes.len(), 2);

            // Local Tab group 2: `local-b.rs`.
            e.new_workspace_tab(cx);
            e.switch_to_doc(make_document("local-b.rs".into(), None, "fn b() {}\n"));
            let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;

            // Return to Tab group 1 before switching to the remote host.
            e.switch_workspace_tab(ws1_id, cx);
            assert_eq!(e.active.name, "local-a.rs");
            assert_eq!(e.panes.len(), 2);

            // Connect a single-pane/non-structured remote host (`has_structured_tab_groups == false`).
            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://mac-mini.ts.net",
                vec![(10, "remote.rs", false), (20, "other.rs", false)],
            );

            // 1. Switch from Default to `mac-mini`: must isolate into a remote workspace
            //    with NO local split panels visible, leaving Tab group 1 completely intact.
            e.buffer_switcher_select_host(Some("mac-mini"), cx);
            assert_eq!(e.active.name, "mac-mini:remote.rs");
            assert!(e.active_workspace_host().is_remote());
            assert_eq!(
                e.panes.len(),
                1,
                "remote host context must not display local split panels"
            );
            assert_eq!(e.panes[0].buffer, "mac-mini:remote.rs");
            let ws1_saved = e.workspace_tabs.iter().find(|w| w.id == ws1_id).unwrap();
            let ws1_bufs: Vec<&str> = ws1_saved.panes.iter().map(|p| p.buffer.as_str()).collect();
            assert_eq!(ws1_bufs, vec!["local-a.rs", "zsh · local"]);

            // Scheme `(tab-groups)` must report only local tab groups with zero remote buffers.
            let snaps = e.tab_group_snapshots();
            assert_eq!(snaps.len(), 2);
            assert!(
                snaps
                    .iter()
                    .all(|g| g.buffers.iter().all(|b| !b.starts_with("mac-mini:")))
            );

            // Switch to a second remote buffer on `mac-mini` to verify MRU restoration later.
            e.multiplexer_open_remote_buffer("mac-mini", "other.rs", cx);
            assert_eq!(e.active.name, "mac-mini:other.rs");
            assert_eq!(e.panes.len(), 1);

            // 2. Switch back to Default via the host header: restores Tab group 1 + both local panels.
            e.buffer_switcher_select_host(None, cx);
            assert!(e.active.remote.is_none());
            assert!(e.active_workspace_host().is_local());
            assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
            assert_eq!(e.active.name, "local-a.rs");
            let active_bufs: Vec<&str> = e.panes.iter().map(|p| p.buffer.as_str()).collect();
            assert_eq!(active_bufs, vec!["local-a.rs", "zsh · local"]);

            // 3. Switch back to `mac-mini`: restores `mac-mini:other.rs` (last viewed) cleanly.
            e.buffer_switcher_select_host(Some("mac-mini"), cx);
            assert_eq!(e.active.name, "mac-mini:other.rs");
            assert_eq!(e.panes.len(), 1);

            // 4. Switch from `mac-mini` to Tab group 2 by activating `local-b.rs` directly,
            //    then click Tab group 1 in the Default title bar: must stay on Default and
            //    NEVER snap back to `mac-mini`!
            e.switch_to_buffer("local-b.rs", cx);
            assert!(e.active.remote.is_none());
            assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws2_id);

            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 2);
            let ws1_tab = tabs
                .iter()
                .find(|t| t.target == TitlebarTabTarget::Workspace { id: ws1_id })
                .expect("Tab group 1 must appear in Default titlebar");
            assert!(ws1_tab.buffers.iter().all(
                |b| !b.title.as_ref().contains("remote") && !b.title.as_ref().contains("other")
            ));

            e.titlebar_tab_activate(&ws1_tab.target, cx);
            assert!(
                e.active.remote.is_none(),
                "opening local Tab group 1 must stay on Default, not switch back to remote host"
            );
            assert!(
                !e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT)
                    .trigger_remote
            );
            assert_eq!(e.active.name, "local-a.rs");
            let restored_bufs: Vec<&str> = e.panes.iter().map(|p| p.buffer.as_str()).collect();
            assert_eq!(restored_bufs, vec!["local-a.rs", "zsh · local"]);
        });
    }

    #[gpui::test]
    fn switching_between_remote_hosts_unattached_remote_buffers_and_default_keeps_hosts_isolated(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Local split workspace: `main.rs` | `lib.rs`.
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            let local_ws_id = e.workspace_tabs[e.active_workspace_idx].id;
            e.split_window(SplitAxis::Horizontal, cx);
            let right_pane = e.layout.leaves()[1];
            e.select_pane(right_pane, cx);
            e.switch_to_doc(make_document("lib.rs".into(), None, "pub fn x() {}\n"));
            let left_pane = e.layout.leaves()[0];
            e.select_pane(left_pane, cx);

            // Connect `box1` with structured tab groups (2 groups) PLUS an unattached background buffer `bg.rs`.
            add_connected_host(
                e,
                1,
                "box1",
                "https://box1.ts.net",
                vec![(1, "a.rs", false), (2, "b.rs", false), (3, "bg.rs", false)],
            );
            e.multiplexer_clients
                .connections
                .get_mut("box1")
                .unwrap()
                .remote_tab_groups = vec![
                crate::multiplexer::protocol::WireTabGroup {
                    id: 100,
                    active: true,
                    layout: crate::multiplexer::protocol::WirePaneLayout::Leaf {
                        pane_id: 0,
                        buf_id: 1,
                    },
                    selected_pane: 0,
                    zoomed_pane: None,
                    directory: None,
                    show_non_primary: false,
                },
                crate::multiplexer::protocol::WireTabGroup {
                    id: 200,
                    active: false,
                    layout: crate::multiplexer::protocol::WirePaneLayout::Leaf {
                        pane_id: 0,
                        buf_id: 2,
                    },
                    selected_pane: 0,
                    zoomed_pane: None,
                    directory: None,
                    show_non_primary: false,
                },
            ];

            // Connect `box2` (single-pane/non-structured).
            add_connected_host(
                e,
                2,
                "box2",
                "https://box2.ts.net",
                vec![(10, "srv.rs", false)],
            );

            // Open `box1`'s unattached background buffer `bg.rs`: must NOT overwrite local split!
            e.multiplexer_open_remote_buffer("box1", "bg.rs", cx);
            assert_eq!(e.active.name, "box1:bg.rs");
            assert_eq!(e.panes.len(), 1);
            assert!(e.active_workspace_host().is_remote());

            // Switch to `box1`'s structured group, then hop to `box2`, with `focused_host` set.
            e.multiplexer_open_remote_buffer("box1", "a.rs", cx);
            assert_eq!(e.active.name, "box1:a.rs");
            assert_eq!(e.active_remote_tab_group(), Some(("box1", 100)));

            e.multiplexer_set_focused_host(Some("box2".into()), cx);
            e.buffer_switcher_select_host(Some("box2"), cx);
            assert_eq!(e.active.name, "box2:srv.rs");
            assert_eq!(e.panes.len(), 1);

            // Switching back to Default clears `focused_host` and restores the intact local split.
            e.buffer_switcher_select_host(None, cx);
            assert!(e.multiplexer_clients.focused_host.is_none());
            assert!(e.active.remote.is_none());
            assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, local_ws_id);
            let bufs: Vec<&str> = e.panes.iter().map(|p| p.buffer.as_str()).collect();
            assert_eq!(bufs, vec!["main.rs", "lib.rs"]);

            // Creating a new local buffer from the switcher's Default `+` while on `box2`
            // returns to Default instead of placing `[No Name]` inside `box2`'s workspace.
            e.buffer_switcher_select_host(Some("box2"), cx);
            assert_eq!(e.active.name, "box2:srv.rs");
            e.buffer_switcher_new_buffer(cx);
            assert!(e.active_workspace_host().is_local());
            assert_eq!(e.active.name, "[No Name]");
            // `box2` still cleanly remembers `box2:srv.rs`.
            e.buffer_switcher_select_host(Some("box2"), cx);
            assert_eq!(e.active.name, "box2:srv.rs");
            assert_eq!(e.panes.len(), 1);
        });
    }

    #[gpui::test]
    fn buffer_cycling_and_killing_respect_host_workspace_isolation(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            e.switch_to_doc(make_document("Cargo.toml".into(), None, "[package]\n"));

            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://mac-mini.ts.net",
                vec![(10, "remote.rs", false)],
            );

            // Visit remote host and return to Default.
            e.buffer_switcher_select_host(Some("mac-mini"), cx);
            assert_eq!(e.active.name, "mac-mini:remote.rs");
            e.buffer_switcher_select_host(None, cx);
            assert_eq!(e.active.name, "Cargo.toml");

            // Cycling buffers on Default must never pull `mac-mini:remote.rs` into the local pane.
            for _ in 0..6 {
                e.next_buffer(cx);
                assert!(
                    e.active.remote.is_none(),
                    "next_buffer on Default pulled remote buffer {}",
                    e.active.name
                );
            }
            for _ in 0..6 {
                e.previous_buffer(cx);
                assert!(
                    e.active.remote.is_none(),
                    "previous_buffer on Default pulled remote buffer {}",
                    e.active.name
                );
            }

            // Killing a local buffer must never pull a remote proxy buffer into Default.
            e.switch_to_buffer("Cargo.toml", cx);
            e.kill_active_buffer(cx);
            assert!(e.active.remote.is_none());
            assert!(e.active_workspace_host().is_local());

            // `:q` (`close_active_buffer_without_confirm`) on the sole local workspace tab
            // must NOT delete the local tab group and jump to the remote host.
            e.switch_to_buffer("main.rs", cx);
            e.close_active_buffer_without_confirm(cx);
            assert!(e.active.remote.is_none());
            assert!(e.active_workspace_host().is_local());
            assert_eq!(e.local_workspace_tab_count(), 1);

            // Killing the sole open remote proxy buffer returns cleanly to Default
            // instead of stranding `*scratch*` inside a remote workspace tab.
            e.buffer_switcher_select_host(Some("mac-mini"), cx);
            assert_eq!(e.active.name, "mac-mini:remote.rs");
            e.kill_active_buffer(cx);
            assert!(e.active.remote.is_none());
            assert!(e.active_workspace_host().is_local());
            assert!(
                e.workspace_tabs.iter().all(|w| w.host.is_local()),
                "empty remote workspace tab should be removed when its sole buffer is killed"
            );
        });
    }

    #[gpui::test]
    fn internal_log_buffers_are_never_primary_tabs(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            e.append_to_log_buffer("*multiplexer-log*", "client connected");
            e.append_to_log_buffer("*lsp-log*", "server started");
            e.append_to_log_buffer("*mcp-server*", "listening");

            for log_name in ["*multiplexer-log*", "*lsp-log*", "*mcp-server*"] {
                let doc = e.doc_by_name(log_name).expect("log buffer created");
                assert_eq!(
                    doc_tab_tier(doc),
                    BufferTabTier::Internal,
                    "{log_name} should classify as Internal, not Primary"
                );
            }

            let tabs: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(tabs, vec!["main.rs"]);

            // Switcher keeps all internal log buffers inside the Special group.
            e.buffer_switcher_toggle(cx);
            let view = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            let default_rows: Vec<&str> = view.groups[0]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(default_rows, vec!["main.rs"]);
            e.buffer_switcher_toggle_special_section(cx);
            let expanded = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            let special_rows: Vec<&str> = expanded
                .groups
                .iter()
                .find(|g| g.label.as_ref() == "Special")
                .expect("Special group")
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert!(special_rows.contains(&"*multiplexer-log*"));
            assert!(special_rows.contains(&"*lsp-log*"));
            assert!(special_rows.contains(&"*mcp-server*"));
        });
    }

    #[gpui::test]
    fn new_workspace_tab_preserves_unattached_primary_buffers_in_order(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Single-workspace single-pane mode with 3 Primary buffers open;
            // switch to the middle one (`b.rs`) so `a.rs` and `c.rs` sit in `inactive`.
            e.switch_to_doc(make_document("a.rs".into(), None, "a\n"));
            e.switch_to_doc(make_document("b.rs".into(), None, "b\n"));
            e.switch_to_doc(make_document("c.rs".into(), None, "c\n"));
            e.switch_to_buffer("b.rs", cx);

            let before: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(before, vec!["a.rs", "b.rs", "c.rs"]);

            // Clicking "+" promotes `a.rs` and `c.rs` into tab groups in exact order
            // rather than hiding them when leaving single-workspace mode.
            e.new_workspace_tab_with_action(NewBufferMenuAction::NewEmptyBuffer, cx);
            let after_tabs = e.titlebar_tabs();
            let after: Vec<(&str, bool)> = after_tabs
                .iter()
                .map(|t| (t.label.as_ref(), t.active))
                .collect();
            assert_eq!(
                after,
                vec![
                    ("a.rs", false),
                    ("b.rs", false),
                    ("c.rs", false),
                    ("[No Name]", true),
                ]
            );
        });
    }

    #[gpui::test]
    fn remote_structured_titlebar_shows_non_primary_groups_and_active_unattached_buffer(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            add_connected_host(
                e,
                1,
                "box1",
                "https://box1.ts.net",
                vec![
                    (1, "a.rs", false),
                    (2, "*scratch*", false),
                    (3, "bg.rs", false),
                ],
            );
            e.multiplexer_clients
                .connections
                .get_mut("box1")
                .unwrap()
                .remote_tab_groups = vec![
                crate::multiplexer::protocol::WireTabGroup {
                    id: 100,
                    active: true,
                    layout: crate::multiplexer::protocol::WirePaneLayout::Leaf {
                        pane_id: 0,
                        buf_id: 1,
                    },
                    selected_pane: 0,
                    zoomed_pane: None,
                    directory: None,
                    show_non_primary: false,
                },
                crate::multiplexer::protocol::WireTabGroup {
                    id: 200,
                    active: false,
                    layout: crate::multiplexer::protocol::WirePaneLayout::Leaf {
                        pane_id: 0,
                        buf_id: 2,
                    },
                    selected_pane: 0,
                    zoomed_pane: None,
                    directory: None,
                    show_non_primary: true,
                },
            ];

            // Remote group 200 (`*scratch*` with `show_non_primary: true`) stays visible.
            e.multiplexer_open_remote_buffer("box1", "a.rs", cx);
            let raw_tabs = e.titlebar_tabs();
            let tabs: Vec<(&str, bool)> = raw_tabs
                .iter()
                .map(|t| (t.label.as_ref(), t.active))
                .collect();
            assert_eq!(tabs, vec![("a.rs", true), ("*scratch*", false)]);
            assert_eq!(e.adjacent_remote_tab_group_id("box1", 100, 1), Some(200));

            // Opening an unattached Primary remote buffer (`bg.rs`) still surfaces it
            // as an active tab in the client's title bar.
            e.multiplexer_open_remote_buffer("box1", "bg.rs", cx);
            let raw_tabs_bg = e.titlebar_tabs();
            let tabs_bg: Vec<(&str, bool)> = raw_tabs_bg
                .iter()
                .map(|t| (t.label.as_ref(), t.active))
                .collect();
            assert_eq!(
                tabs_bg,
                vec![("a.rs", false), ("*scratch*", false), ("bg.rs", true)]
            );
        });
    }

    #[test]
    fn resolve_project_root_matches_vcs_worktree_and_build_marker_rules() {
        let base =
            std::env::temp_dir().join(format!("macros-resolve-proj-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let crate_src = repo.join("crates/sub/src");
        let worktree_src = repo.join("wt/sub/src");
        let plain = base.join("plain/nested");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&crate_src).unwrap();
        std::fs::write(repo.join("crates/sub/Cargo.toml"), "").unwrap();
        std::fs::create_dir_all(&worktree_src).unwrap();
        std::fs::write(repo.join("wt/.git"), "gitdir: ../repo/.git/worktrees/wt\n").unwrap();
        std::fs::create_dir_all(&plain).unwrap();

        // Outermost VCS root wins over nested Cargo.toml.
        assert_eq!(resolve_project_root(&crate_src), Some(repo.clone()));
        // Linked worktree `.git` file stops the walk before enclosing repo.
        assert_eq!(resolve_project_root(&worktree_src), Some(repo.join("wt")));
        // Directory without markers returns None.
        assert_eq!(resolve_project_root(&plain), None);
        // Remote SSH paths never stat local FS.
        assert_eq!(
            resolve_project_root(std::path::Path::new("/ssh:host:/srv/app/src")),
            None
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
