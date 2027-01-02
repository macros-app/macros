//! Floating right-click context menu for [`Editor`].
//!
//! Aggregates context-sensitive options at the right-clicked byte offset:
//! - Spelling suggestions, "Add to Dictionary", and "Ignore" when over a
//!   `"spell-error"` squiggle (powered by `scheme/spell.scm`).
//! - Grammar explanation, suggested rewrites, and "Ignore" when over a
//!   `"grammar-error"` squiggle (macOS `NSSpellChecker`).
//! - LSP diagnostic message, asynchronous `textDocument/codeAction` quick fixes,
//!   and diagnostic utilities when over a coding error/warning.
//! - LSP navigation ("Go to Definition", "Find References") when a language
//!   server is ready for the active buffer.
//! - Terminal URLs / OSC 8 hyperlinks / `file:line[:col]` links ("Open URL in
//!   Browser", "Copy URL", "Open File", "Copy File Path") when right-clicking a
//!   link in a local or multiplexed terminal.
//! - Standard edit actions (Cut, Copy, Paste, Select All) everywhere.

use std::ops::Range;

use gpui::{Context, Pixels, Point, SharedString};

use crate::lsp;
use crate::script::{ContextMenuProseArgs, EditorCommand, steel_quote};

use super::*;

/// Maximum spelling suggestions listed directly in the context menu.
const MAX_SPELL_SUGGESTIONS: usize = 6;
/// Maximum grammar suggestions listed directly in the context menu.
const MAX_GRAMMAR_SUGGESTIONS: usize = 6;
/// Maximum LSP code actions listed directly in the context menu.
const MAX_CODE_ACTIONS: usize = 8;
/// Maximum display characters for single-line headings (diagnostics / grammar).
const MAX_HEADING_CHARS: usize = 58;

/// Severity badge dot shown beside a diagnostic heading in the context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuDot {
    Error,
    Warning,
    Info,
    Hint,
}

/// One rendered row of the floating right-click context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuRow {
    /// Non-interactive heading (e.g. grammar explanation or diagnostic message).
    Heading {
        text: SharedString,
        dot: Option<ContextMenuDot>,
    },
    /// Hairline horizontal divider between sections.
    Separator,
    /// Dim non-interactive status row (e.g. "Loading quick fixes…").
    Hint(SharedString),
    /// Action row (`id` indexes into `ContextMenuState`'s action table).
    Action {
        id: usize,
        label: SharedString,
        shortcut: Option<SharedString>,
        disabled: bool,
        /// Emphasize primary suggestions / quick fixes (medium weight).
        primary: bool,
    },
}

/// Render snapshot consumed by `Workspace` to paint the floating context menu.
#[derive(Clone, Debug)]
pub struct ContextMenuView {
    /// Window-coordinate anchor where the user right-clicked.
    pub position: Point<Pixels>,
    /// Ordered rows to render inside the floating panel.
    pub rows: Vec<ContextMenuRow>,
    /// Currently keyboard-selected action `id`, if any.
    pub selected: Option<usize>,
}

/// Async spelling/grammar section state for an open context menu.
#[derive(Clone, Debug)]
pub(super) enum ContextMenuProse {
    None,
    Loading {
        is_grammar: bool,
        word: String,
    },
    Spell {
        start: usize,
        end: usize,
        word: String,
        suggestions: Vec<String>,
    },
    Grammar {
        start: usize,
        end: usize,
        text: String,
        description: String,
        suggestions: Vec<String>,
    },
}

/// Diagnostic + async quick-fix section state for an open context menu.
#[derive(Clone, Debug)]
pub(super) struct ContextMenuDiagnostic {
    pub(super) message: String,
    pub(super) severity: lsp::Severity,
    pub(super) loading_actions: bool,
    pub(super) actions: Vec<lsp::CodeAction>,
}

/// Target of a right-click context menu opened from the title-bar buffer switcher.
#[derive(Clone, Debug)]
pub(super) enum BufferSwitcherContextTarget {
    Local {
        name: String,
        path: Option<String>,
        modified: bool,
        read_only: bool,
        can_toggle_read_only: bool,
        is_active: bool,
        other_local_count: usize,
    },
    Remote {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
        remote_name: String,
        path: Option<String>,
        modified: bool,
        is_open_locally: bool,
    },
    LocalProxy {
        full_name: String,
        remote_name: String,
    },
    OfflineHost {
        alias: String,
        url: String,
        token: Option<String>,
        fingerprint: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum BufferSplitTarget {
    Local(String),
    Remote { alias: String, remote_name: String },
}

/// Resolved terminal link (URL, OSC 8 hyperlink, or `file:line[:col]`) under
/// the right-clicked cell in a local or remote multiplexed terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContextMenuTerminalLink {
    pub(super) target: crate::terminal::TermLinkTarget,
    /// Host alias when the terminal is a remote multiplexed terminal.
    pub(super) host_alias: Option<String>,
}

/// Executable action backing one clickable [`ContextMenuRow::Action`].
#[derive(Clone, Debug)]
pub(super) enum ContextMenuAction {
    ProseReplace {
        start: usize,
        end: usize,
        replacement: String,
    },
    SpellLearn(String),
    SpellIgnore(String),
    GrammarIgnore(String),
    ApplyCodeAction(lsp::CodeAction),
    OpenTerminalUrl(String),
    OpenTerminalFile {
        path: PathBuf,
        line: Option<usize>,
        col: Option<usize>,
        host_alias: Option<String>,
    },
    CopyText {
        text: String,
        echo: &'static str,
    },
    ListDiagnostics,
    LspGotoDefinition,
    LspFindReferences,
    Cut,
    Copy,
    Paste,
    SelectAll,
    BufferSwitchLocal(String),
    BufferOpenRemote {
        alias: String,
        remote_name: String,
    },
    BufferOpenSplit {
        target: BufferSplitTarget,
        axis: SplitAxis,
    },
    BufferRenameLocal(String),
    BufferRenameRemote {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
        remote_name: String,
    },
    BufferSaveLocal(String),
    BufferSaveRemote {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
    },
    BufferRevertLocal(String),
    BufferToggleReadOnly(String),
    BufferCloseLocal(String),
    BufferCloseOtherLocal(String),
    BufferKillRemote {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
        full_name: String,
    },
    HostConnect {
        alias: String,
        url: String,
        token: Option<String>,
        fingerprint: Option<String>,
    },
    HostForget(String),
}

/// Content state for an editor-body right-click context menu.
#[derive(Clone, Debug)]
pub(super) struct EditorContextMenuData {
    pub(super) buffer_name: String,
    pub(super) buffer_tick: u64,
    pub(super) prose: ContextMenuProse,
    pub(super) diagnostic: Option<ContextMenuDiagnostic>,
    pub(super) terminal_link: Option<ContextMenuTerminalLink>,
    pub(super) lsp_ready: bool,
    pub(super) read_only: bool,
    pub(super) is_terminal: bool,
    pub(super) has_selection: bool,
}

/// Which surface owns the currently open floating context menu.
#[derive(Clone, Debug)]
pub(super) enum ContextMenuKind {
    Editor(Box<EditorContextMenuData>),
    BufferSwitcher(BufferSwitcherContextTarget),
}

/// Live state for the editor's floating right-click context menu.
#[derive(Clone, Debug)]
pub(super) struct ContextMenuState {
    pub(super) seq: u64,
    pub(super) position: Point<Pixels>,
    pub(super) kind: ContextMenuKind,
    /// Currently keyboard-highlighted action id (always an enabled action).
    pub(super) selected: Option<usize>,
}

/// Collapse whitespace/newlines to a single line and truncate to `max_chars`.
fn truncate_heading(text: &str, max_chars: usize) -> String {
    let single = crate::util::single_line(text);
    let trimmed = single.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

/// Collapse whitespace/newlines to a single line and keep the trailing
/// `max_chars` characters (prefixed with `…`) so deep file paths keep their
/// filename and `:line:col` visible.
fn truncate_heading_tail(text: &str, max_chars: usize) -> String {
    let single = crate::util::single_line(text);
    let trimmed = single.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let keep = max_chars.saturating_sub(1);
        let skip = count.saturating_sub(keep);
        let suffix: String = trimmed.chars().skip(skip).collect();
        format!("…{suffix}")
    }
}

fn severity_dot(sev: lsp::Severity) -> ContextMenuDot {
    match sev {
        lsp::Severity::Error => ContextMenuDot::Error,
        lsp::Severity::Warning => ContextMenuDot::Warning,
        lsp::Severity::Info => ContextMenuDot::Info,
        lsp::Severity::Hint => ContextMenuDot::Hint,
    }
}

fn severity_rank(sev: lsp::Severity) -> u8 {
    match sev {
        lsp::Severity::Error => 0,
        lsp::Severity::Warning => 1,
        lsp::Severity::Info => 2,
        lsp::Severity::Hint => 3,
    }
}

fn edit_shortcut(mac: &'static str) -> Option<SharedString> {
    if cfg!(target_os = "macos") {
        Some(SharedString::from(mac))
    } else {
        None
    }
}

fn link_click_shortcut() -> Option<SharedString> {
    if cfg!(target_os = "macos") {
        Some(SharedString::from("⌘Click"))
    } else {
        Some(SharedString::from("Ctrl+Click"))
    }
}

fn format_terminal_file_heading(
    host_alias: Option<&str>,
    path: &std::path::Path,
    line: Option<usize>,
    col: Option<usize>,
) -> String {
    let base = match (line, col) {
        (Some(l), Some(c)) => format!("{}:{l}:{c}", path.display()),
        (Some(l), None) => format!("{}:{l}", path.display()),
        _ => path.display().to_string(),
    };
    match host_alias {
        Some(alias) => format!("{alias}:{base}"),
        None => base,
    }
}

impl ContextMenuState {
    /// Materialize the ordered rows and parallel action table for rendering and
    /// dispatch.
    pub(super) fn build(&self) -> (Vec<ContextMenuRow>, Vec<ContextMenuAction>) {
        match &self.kind {
            ContextMenuKind::Editor(data) => Self::build_editor(data),
            ContextMenuKind::BufferSwitcher(target) => Self::build_buffer_switcher(target),
        }
    }

    fn build_buffer_switcher(
        target: &BufferSwitcherContextTarget,
    ) -> (Vec<ContextMenuRow>, Vec<ContextMenuAction>) {
        let mut rows = Vec::new();
        let mut actions = Vec::new();

        let push_action = |rows: &mut Vec<ContextMenuRow>,
                           actions: &mut Vec<ContextMenuAction>,
                           label: &str,
                           disabled: bool,
                           primary: bool,
                           action: ContextMenuAction| {
            let id = actions.len();
            actions.push(action);
            rows.push(ContextMenuRow::Action {
                id,
                label: SharedString::from(label.to_string()),
                shortcut: None,
                disabled,
                primary,
            });
        };

        match target {
            BufferSwitcherContextTarget::Local {
                name,
                path,
                modified,
                read_only,
                can_toggle_read_only,
                is_active,
                other_local_count,
            } => {
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(truncate_heading(name, 42)),
                    dot: None,
                });
                if !*is_active {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Switch to Buffer",
                        false,
                        true,
                        ContextMenuAction::BufferSwitchLocal(name.clone()),
                    );
                }
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Right",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Local(name.clone()),
                        axis: SplitAxis::Horizontal,
                    },
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Below",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Local(name.clone()),
                        axis: SplitAxis::Vertical,
                    },
                );
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Rename Buffer…",
                    false,
                    false,
                    ContextMenuAction::BufferRenameLocal(name.clone()),
                );
                if path.is_some() {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Save Buffer",
                        !*modified,
                        false,
                        ContextMenuAction::BufferSaveLocal(name.clone()),
                    );
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Revert Buffer",
                        false,
                        false,
                        ContextMenuAction::BufferRevertLocal(name.clone()),
                    );
                }
                if *can_toggle_read_only {
                    let ro_label = if *read_only {
                        "Make Writable"
                    } else {
                        "Make Read-Only"
                    };
                    push_action(
                        &mut rows,
                        &mut actions,
                        ro_label,
                        false,
                        false,
                        ContextMenuAction::BufferToggleReadOnly(name.clone()),
                    );
                }
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Copy Buffer Name",
                    false,
                    false,
                    ContextMenuAction::CopyText {
                        text: name.clone(),
                        echo: "Copied buffer name",
                    },
                );
                if let Some(p) = path {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Copy File Path",
                        false,
                        false,
                        ContextMenuAction::CopyText {
                            text: p.clone(),
                            echo: "Copied file path",
                        },
                    );
                }
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Close Buffer",
                    false,
                    false,
                    ContextMenuAction::BufferCloseLocal(name.clone()),
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Close Other Buffers",
                    *other_local_count == 0,
                    false,
                    ContextMenuAction::BufferCloseOtherLocal(name.clone()),
                );
            }
            BufferSwitcherContextTarget::Remote {
                alias,
                buf_id,
                remote_name,
                path,
                modified,
                is_open_locally,
            } => {
                let full_name =
                    crate::editor::multiplexer_client::remote_buffer_name(alias, remote_name);
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(truncate_heading(&full_name, 42)),
                    dot: None,
                });
                push_action(
                    &mut rows,
                    &mut actions,
                    if *is_open_locally {
                        "Switch to Buffer"
                    } else {
                        "Open Buffer"
                    },
                    false,
                    true,
                    ContextMenuAction::BufferOpenRemote {
                        alias: alias.clone(),
                        remote_name: remote_name.clone(),
                    },
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Right",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Remote {
                            alias: alias.clone(),
                            remote_name: remote_name.clone(),
                        },
                        axis: SplitAxis::Horizontal,
                    },
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Below",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Remote {
                            alias: alias.clone(),
                            remote_name: remote_name.clone(),
                        },
                        axis: SplitAxis::Vertical,
                    },
                );
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Rename Buffer…",
                    false,
                    false,
                    ContextMenuAction::BufferRenameRemote {
                        alias: alias.clone(),
                        buf_id: *buf_id,
                        remote_name: remote_name.clone(),
                    },
                );
                if path.is_some() || *modified {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Save Buffer",
                        !*modified,
                        false,
                        ContextMenuAction::BufferSaveRemote {
                            alias: alias.clone(),
                            buf_id: *buf_id,
                        },
                    );
                }
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Copy Buffer Name",
                    false,
                    false,
                    ContextMenuAction::CopyText {
                        text: remote_name.clone(),
                        echo: "Copied buffer name",
                    },
                );
                if let Some(p) = path {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Copy File Path",
                        false,
                        false,
                        ContextMenuAction::CopyText {
                            text: p.clone(),
                            echo: "Copied file path",
                        },
                    );
                }
                rows.push(ContextMenuRow::Separator);
                if *is_open_locally {
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Close Local View",
                        false,
                        false,
                        ContextMenuAction::BufferCloseLocal(full_name.clone()),
                    );
                }
                push_action(
                    &mut rows,
                    &mut actions,
                    "Kill Buffer on Host",
                    false,
                    false,
                    ContextMenuAction::BufferKillRemote {
                        alias: alias.clone(),
                        buf_id: *buf_id,
                        full_name,
                    },
                );
            }
            BufferSwitcherContextTarget::LocalProxy {
                full_name,
                remote_name,
            } => {
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(truncate_heading(full_name, 42)),
                    dot: None,
                });
                push_action(
                    &mut rows,
                    &mut actions,
                    "Switch to Buffer",
                    false,
                    true,
                    ContextMenuAction::BufferSwitchLocal(full_name.clone()),
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Right",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Local(full_name.clone()),
                        axis: SplitAxis::Horizontal,
                    },
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Open in Split Below",
                    false,
                    false,
                    ContextMenuAction::BufferOpenSplit {
                        target: BufferSplitTarget::Local(full_name.clone()),
                        axis: SplitAxis::Vertical,
                    },
                );
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Copy Buffer Name",
                    false,
                    false,
                    ContextMenuAction::CopyText {
                        text: remote_name.clone(),
                        echo: "Copied buffer name",
                    },
                );
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Close Buffer",
                    false,
                    false,
                    ContextMenuAction::BufferCloseLocal(full_name.clone()),
                );
            }
            BufferSwitcherContextTarget::OfflineHost {
                alias,
                url,
                token,
                fingerprint,
            } => {
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(truncate_heading(alias, 42)),
                    dot: None,
                });
                push_action(
                    &mut rows,
                    &mut actions,
                    "Connect",
                    false,
                    true,
                    ContextMenuAction::HostConnect {
                        alias: alias.clone(),
                        url: url.clone(),
                        token: token.clone(),
                        fingerprint: fingerprint.clone(),
                    },
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    "Copy Host URL",
                    false,
                    false,
                    ContextMenuAction::CopyText {
                        text: url.clone(),
                        echo: "Copied host URL",
                    },
                );
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Forget Host",
                    false,
                    false,
                    ContextMenuAction::HostForget(alias.clone()),
                );
            }
        }

        (rows, actions)
    }

    fn build_editor(data: &EditorContextMenuData) -> (Vec<ContextMenuRow>, Vec<ContextMenuAction>) {
        let mut rows = Vec::new();
        let mut actions = Vec::new();

        let push_action = |rows: &mut Vec<ContextMenuRow>,
                           actions: &mut Vec<ContextMenuAction>,
                           label: String,
                           shortcut: Option<SharedString>,
                           disabled: bool,
                           primary: bool,
                           action: ContextMenuAction| {
            let id = actions.len();
            actions.push(action);
            rows.push(ContextMenuRow::Action {
                id,
                label: SharedString::from(label),
                shortcut,
                disabled,
                primary,
            });
        };

        // 1. Spelling / grammar section.
        match &data.prose {
            ContextMenuProse::None => {}
            ContextMenuProse::Loading { is_grammar, word } => {
                let heading = if *is_grammar {
                    "Grammar".to_string()
                } else if word.is_empty() {
                    "Spelling".to_string()
                } else {
                    format!("Spelling: {}", truncate_heading(word, 36))
                };
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(heading),
                    dot: None,
                });
                rows.push(ContextMenuRow::Hint("Loading suggestions…".into()));
            }
            ContextMenuProse::Spell {
                start,
                end,
                word,
                suggestions,
            } => {
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(format!("Spelling: {}", truncate_heading(word, 36))),
                    dot: None,
                });
                if suggestions.is_empty() {
                    rows.push(ContextMenuRow::Hint("No suggestions".into()));
                } else {
                    for sug in suggestions.iter().take(MAX_SPELL_SUGGESTIONS) {
                        push_action(
                            &mut rows,
                            &mut actions,
                            sug.clone(),
                            None,
                            data.read_only,
                            true,
                            ContextMenuAction::ProseReplace {
                                start: *start,
                                end: *end,
                                replacement: sug.clone(),
                            },
                        );
                    }
                }
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    format!("Add \"{}\" to Dictionary", truncate_heading(word, 28)),
                    None,
                    false,
                    false,
                    ContextMenuAction::SpellLearn(word.clone()),
                );
                push_action(
                    &mut rows,
                    &mut actions,
                    format!("Ignore \"{}\"", truncate_heading(word, 34)),
                    None,
                    false,
                    false,
                    ContextMenuAction::SpellIgnore(word.clone()),
                );
            }
            ContextMenuProse::Grammar {
                start,
                end,
                text,
                description,
                suggestions,
            } => {
                let heading = if description.trim().is_empty() {
                    format!("Grammar: {}", truncate_heading(text, 44))
                } else {
                    format!(
                        "Grammar: {}",
                        truncate_heading(description, MAX_HEADING_CHARS)
                    )
                };
                rows.push(ContextMenuRow::Heading {
                    text: SharedString::from(heading),
                    dot: Some(ContextMenuDot::Info),
                });
                if suggestions.is_empty() {
                    rows.push(ContextMenuRow::Hint("No suggested replacement".into()));
                } else {
                    for sug in suggestions.iter().take(MAX_GRAMMAR_SUGGESTIONS) {
                        push_action(
                            &mut rows,
                            &mut actions,
                            sug.clone(),
                            None,
                            data.read_only,
                            true,
                            ContextMenuAction::ProseReplace {
                                start: *start,
                                end: *end,
                                replacement: sug.clone(),
                            },
                        );
                    }
                }
                rows.push(ContextMenuRow::Separator);
                push_action(
                    &mut rows,
                    &mut actions,
                    "Ignore Grammar Suggestion".to_string(),
                    None,
                    false,
                    false,
                    ContextMenuAction::GrammarIgnore(text.clone()),
                );
            }
        }

        // 2. Coding error / LSP diagnostic section.
        if let Some(diag) = &data.diagnostic {
            if !rows.is_empty() {
                rows.push(ContextMenuRow::Separator);
            }
            rows.push(ContextMenuRow::Heading {
                text: SharedString::from(truncate_heading(&diag.message, MAX_HEADING_CHARS)),
                dot: Some(severity_dot(diag.severity)),
            });
            if diag.loading_actions {
                rows.push(ContextMenuRow::Hint("Loading quick fixes…".into()));
            } else {
                for action in diag.actions.iter().take(MAX_CODE_ACTIONS) {
                    push_action(
                        &mut rows,
                        &mut actions,
                        truncate_heading(&action.title, MAX_HEADING_CHARS),
                        None,
                        data.read_only,
                        true,
                        ContextMenuAction::ApplyCodeAction(action.clone()),
                    );
                }
            }
            push_action(
                &mut rows,
                &mut actions,
                "Copy Diagnostic Message".to_string(),
                None,
                false,
                false,
                ContextMenuAction::CopyText {
                    text: diag.message.clone(),
                    echo: "Copied diagnostic",
                },
            );
            push_action(
                &mut rows,
                &mut actions,
                "Show All Diagnostics".to_string(),
                None,
                false,
                false,
                ContextMenuAction::ListDiagnostics,
            );
        }

        // 3. LSP navigation (normal buffers with a ready language server).
        if data.lsp_ready && !data.read_only && !data.is_terminal {
            if !rows.is_empty() {
                rows.push(ContextMenuRow::Separator);
            }
            push_action(
                &mut rows,
                &mut actions,
                "Go to Definition".to_string(),
                None,
                false,
                false,
                ContextMenuAction::LspGotoDefinition,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Find References".to_string(),
                None,
                false,
                false,
                ContextMenuAction::LspFindReferences,
            );
        }

        // 3b. Terminal hyperlink / URL / file:line section.
        if let Some(link) = &data.terminal_link {
            if !rows.is_empty() {
                rows.push(ContextMenuRow::Separator);
            }
            match &link.target {
                crate::terminal::TermLinkTarget::Url(url) => {
                    rows.push(ContextMenuRow::Heading {
                        text: SharedString::from(truncate_heading(url, MAX_HEADING_CHARS)),
                        dot: None,
                    });
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Open URL in Browser".to_string(),
                        link_click_shortcut(),
                        false,
                        true,
                        ContextMenuAction::OpenTerminalUrl(url.clone()),
                    );
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Copy URL".to_string(),
                        None,
                        false,
                        false,
                        ContextMenuAction::CopyText {
                            text: url.clone(),
                            echo: "Copied URL",
                        },
                    );
                }
                crate::terminal::TermLinkTarget::File { path, line, col } => {
                    let heading =
                        format_terminal_file_heading(link.host_alias.as_deref(), path, *line, *col);
                    rows.push(ContextMenuRow::Heading {
                        text: SharedString::from(truncate_heading_tail(
                            &heading,
                            MAX_HEADING_CHARS,
                        )),
                        dot: None,
                    });
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Open File".to_string(),
                        link_click_shortcut(),
                        false,
                        true,
                        ContextMenuAction::OpenTerminalFile {
                            path: path.clone(),
                            line: *line,
                            col: *col,
                            host_alias: link.host_alias.clone(),
                        },
                    );
                    push_action(
                        &mut rows,
                        &mut actions,
                        "Copy File Path".to_string(),
                        None,
                        false,
                        false,
                        ContextMenuAction::CopyText {
                            text: path.to_string_lossy().into_owned(),
                            echo: "Copied file path",
                        },
                    );
                }
            }
        }

        // 4. Standard edit actions.
        if !rows.is_empty() {
            rows.push(ContextMenuRow::Separator);
        }
        if data.is_terminal {
            push_action(
                &mut rows,
                &mut actions,
                "Copy".to_string(),
                edit_shortcut("⌘C"),
                !data.has_selection,
                false,
                ContextMenuAction::Copy,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Paste".to_string(),
                edit_shortcut("⌘V"),
                false,
                false,
                ContextMenuAction::Paste,
            );
        } else {
            push_action(
                &mut rows,
                &mut actions,
                "Cut".to_string(),
                edit_shortcut("⌘X"),
                data.read_only || !data.has_selection,
                false,
                ContextMenuAction::Cut,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Copy".to_string(),
                edit_shortcut("⌘C"),
                !data.has_selection,
                false,
                ContextMenuAction::Copy,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Paste".to_string(),
                edit_shortcut("⌘V"),
                data.read_only,
                false,
                ContextMenuAction::Paste,
            );
            rows.push(ContextMenuRow::Separator);
            push_action(
                &mut rows,
                &mut actions,
                "Select All".to_string(),
                edit_shortcut("⌘A"),
                false,
                false,
                ContextMenuAction::SelectAll,
            );
        }

        (rows, actions)
    }

    /// Enabled action ids in visual order (used for Up/Down keyboard stepping).
    fn enabled_ids(&self) -> Vec<usize> {
        let (rows, _) = self.build();
        rows.into_iter()
            .filter_map(|row| match row {
                ContextMenuRow::Action {
                    id,
                    disabled: false,
                    ..
                } => Some(id),
                _ => None,
            })
            .collect()
    }
}

impl Editor {
    /// Whether the right-click context menu is currently open.
    pub fn context_menu_open(&self) -> bool {
        self.context_menu.is_some()
    }

    /// Close the right-click context menu without executing any action.
    pub fn context_menu_close(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Snapshot for `Workspace` to paint the floating context menu.
    pub fn context_menu_view(&self) -> Option<ContextMenuView> {
        let menu = self.context_menu.as_ref()?;
        let (rows, _) = menu.build();
        let selected = menu.selected.filter(|id| {
            rows.iter().any(|r| {
                matches!(
                    r,
                    ContextMenuRow::Action {
                        id: rid,
                        disabled: false,
                        ..
                    } if rid == id
                )
            })
        });
        Some(ContextMenuView {
            position: menu.position,
            rows,
            selected,
        })
    }

    /// Whether the active buffer's LSP server is ready and has this URI open.
    fn context_menu_lsp_ready(&self) -> bool {
        let Some(language) = self.active_language() else {
            return false;
        };
        let uri = self.active_uri();
        self.servers
            .get(&language)
            .is_some_and(|s| s.ready && s.open.contains(&uri))
    }

    /// Find a `"spell-error"` or `"grammar-error"` overlay face at `offset`.
    /// Returns `(is_grammar, range)`. Spelling takes precedence over grammar
    /// when both overlap; if nothing strictly contains `offset`, an overlay
    /// whose trailing edge lands right on `offset` matches too so clicking the
    /// right half of a word's last character still catches the squiggle.
    pub(super) fn prose_overlay_at(&self, offset: usize) -> Option<(bool, Range<usize>)> {
        let mut grammar_exact: Option<Range<usize>> = None;
        let mut spell_edge: Option<Range<usize>> = None;
        let mut grammar_edge: Option<Range<usize>> = None;
        for (range, face) in &self.active.overlays.faces {
            let is_spell = face.as_ref() == "spell-error";
            let is_grammar = face.as_ref() == "grammar-error";
            if !is_spell && !is_grammar || range.is_empty() {
                continue;
            }
            if range.start <= offset && offset < range.end {
                if is_spell {
                    return Some((false, range.clone()));
                }
                grammar_exact.get_or_insert_with(|| range.clone());
            } else if offset == range.end {
                if is_spell {
                    spell_edge.get_or_insert_with(|| range.clone());
                } else {
                    grammar_edge.get_or_insert_with(|| range.clone());
                }
            }
        }
        grammar_exact
            .map(|r| (true, r))
            .or_else(|| spell_edge.map(|r| (false, r)))
            .or_else(|| grammar_edge.map(|r| (true, r)))
    }

    /// Best-matching LSP diagnostic overlapping `offset` (worst severity wins).
    pub(super) fn diagnostic_entry_at_offset(&self, offset: usize) -> Option<Diagnostic> {
        self.active_diagnostics()
            .into_iter()
            .filter(|d| {
                d.range.contains(&offset)
                    || d.range.start == offset
                    || (!d.range.is_empty() && d.range.end == offset)
            })
            .min_by_key(|d| severity_rank(d.severity))
    }

    /// Open the right-click context menu at window coordinate `position`,
    /// inspecting prose squiggles and LSP diagnostics at `offset` (when given).
    pub(super) fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        offset: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.buffer_switcher_fold_menu();
        self.context_menu_seq = self.context_menu_seq.wrapping_add(1);
        let seq = self.context_menu_seq;
        let terminal_id = self.pane_terminal_id(self.selected_pane);
        let is_terminal = terminal_id.is_some();
        let read_only = is_terminal || self.active.special.is_some();
        let has_selection = if let Some(tid) = terminal_id {
            self.terminals
                .get(&tid)
                .and_then(|t| t.selection_text())
                .or_else(|| {
                    self.multiplexer_clients
                        .remote_terminals
                        .get(&tid)
                        .and_then(|rt| rt.selection_text())
                })
                .is_some()
        } else {
            self.region().is_some()
        };
        let lsp_ready = !read_only && self.context_menu_lsp_ready();

        // Check for a URL, OSC 8 hyperlink, or file:line target under the right-clicked
        // cell in a terminal pane (local synchronously; remote via cached hover or async query).
        let mut terminal_link = None;
        let mut query_remote_term_link: Option<(u64, usize, usize)> = None;
        if let Some(tid) = terminal_id
            && let Some((row, col, _)) = self.terminal_cell_at(tid, position)
        {
            if let Some(t) = self.terminals.get(&tid) {
                let fallback = PathBuf::from(&self.process_cwd);
                if let Some((target, _, _)) = t.link_at_viewport(row, col, &fallback) {
                    terminal_link = Some(ContextMenuTerminalLink {
                        target,
                        host_alias: None,
                    });
                }
            } else if let Some(host_alias) = self
                .multiplexer_clients
                .remote_terminals
                .get(&tid)
                .map(|rt| rt.host_alias.clone())
            {
                if let Some(h) = self.terminal_hover.as_ref()
                    && h.term_id == tid
                    && h.row == row
                    && col >= h.start_col
                    && col <= h.end_col
                {
                    terminal_link = Some(ContextMenuTerminalLink {
                        target: h.target.clone(),
                        host_alias: Some(host_alias),
                    });
                } else {
                    query_remote_term_link = Some((tid, row, col));
                }
            }
        }

        // Check for a spell or grammar squiggle at the clicked offset.
        let mut prose = ContextMenuProse::None;
        let mut query_prose: Option<(bool, usize, usize, String)> = None;
        if !read_only
            && let Some(off) = offset
            && let Some((is_grammar, range)) = self.prose_overlay_at(off)
        {
            let clamped = self.active.buffer.clamp_range(range);
            let word = self.active.buffer.slice_to_string(clamped.clone());
            prose = ContextMenuProse::Loading {
                is_grammar,
                word: word.clone(),
            };
            query_prose = Some((is_grammar, clamped.start, clamped.end, word));
        }

        // Check for an LSP diagnostic at the clicked offset.
        let mut diagnostic = None;
        let mut query_diag_range: Option<Range<usize>> = None;
        if !read_only
            && let Some(off) = offset
            && let Some(diag) = self.diagnostic_entry_at_offset(off)
        {
            let range = diag.range.clone();
            diagnostic = Some(ContextMenuDiagnostic {
                message: diag.message,
                severity: diag.severity,
                loading_actions: lsp_ready,
                actions: Vec::new(),
            });
            if lsp_ready {
                query_diag_range = Some(range);
            }
        }

        self.context_menu = Some(ContextMenuState {
            seq,
            position,
            kind: ContextMenuKind::Editor(Box::new(EditorContextMenuData {
                buffer_name: self.active.name.clone(),
                buffer_tick: self.active.buffer.tick(),
                prose,
                diagnostic,
                terminal_link,
                lsp_ready,
                read_only,
                is_terminal,
                has_selection,
            })),
            selected: None,
        });
        cx.notify();

        // Kick off asynchronous lookups after installing the menu so immediate
        // replies (e.g. in tests or pipe cache) find the live menu entry.
        if let Some((tid, row, col)) = query_remote_term_link {
            self.multiplexer_client_resolve_term_link_for_context_menu(tid, row, col, seq);
        }
        if let Some((is_grammar, start, end, text)) = query_prose {
            let flag = if is_grammar { "#t" } else { "#f" };
            let quoted = steel_quote(&text);
            self.run_script(
                &format!("(spell--context-menu-query {seq} {flag} {start} {end} {quoted})"),
                cx,
            );
        }
        if let Some(range) = query_diag_range {
            let sent = self.lsp_code_action_for_range(
                range.start,
                range.end,
                PendingRequest::ContextMenuCodeAction { seq },
            );
            if !sent
                && let Some(menu) = self.context_menu.as_mut().filter(|m| m.seq == seq)
                && let ContextMenuKind::Editor(data) = &mut menu.kind
                && let Some(diag) = data.diagnostic.as_mut()
            {
                diag.loading_actions = false;
                cx.notify();
            }
        }
    }

    /// Open a right-click context menu anchored at `position` for a row in the
    /// title-bar buffer switcher dropdown.
    pub(super) fn open_buffer_switcher_context_menu(
        &mut self,
        position: Point<Pixels>,
        target: BufferSwitcherContextTarget,
        cx: &mut Context<Self>,
    ) {
        self.context_menu_seq = self.context_menu_seq.wrapping_add(1);
        let seq = self.context_menu_seq;
        self.context_menu = Some(ContextMenuState {
            seq,
            position,
            kind: ContextMenuKind::BufferSwitcher(target),
            selected: None,
        });
        cx.notify();
    }

    /// Populate the open context menu's spelling or grammar section from Scheme.
    pub(super) fn context_menu_set_prose(
        &mut self,
        args: ContextMenuProseArgs,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.as_mut() else {
            return;
        };
        if menu.seq != args.seq {
            return;
        }
        let ContextMenuKind::Editor(data) = &mut menu.kind else {
            return;
        };
        if data.buffer_name != self.active.name || data.buffer_tick != self.active.buffer.tick() {
            return;
        }
        data.prose = match args.kind.as_str() {
            "spell" => ContextMenuProse::Spell {
                start: args.start,
                end: args.end,
                word: args.text,
                suggestions: args.suggestions,
            },
            "grammar" => ContextMenuProse::Grammar {
                start: args.start,
                end: args.end,
                text: args.text,
                description: args.description,
                suggestions: args.suggestions,
            },
            _ => ContextMenuProse::None,
        };
        cx.notify();
    }

    /// Populate the open context menu's LSP quick fixes once `codeAction` returns.
    pub(super) fn context_menu_set_code_actions(
        &mut self,
        seq: u64,
        actions: Vec<lsp::CodeAction>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.as_mut() else {
            return;
        };
        if menu.seq != seq {
            return;
        }
        let ContextMenuKind::Editor(data) = &mut menu.kind else {
            return;
        };
        if data.buffer_name != self.active.name || data.buffer_tick != self.active.buffer.tick() {
            return;
        }
        if let Some(diag) = data.diagnostic.as_mut() {
            diag.loading_actions = false;
            diag.actions = actions;
        }
        cx.notify();
    }

    /// Populate the open terminal context menu's link section once a remote
    /// `TermResolveLink` reply arrives.
    pub(super) fn context_menu_set_terminal_link(
        &mut self,
        seq: u64,
        host_alias: String,
        target: crate::terminal::TermLinkTarget,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.as_mut() else {
            return;
        };
        if menu.seq != seq {
            return;
        }
        let ContextMenuKind::Editor(data) = &mut menu.kind else {
            return;
        };
        if !data.is_terminal || data.buffer_name != self.active.name {
            return;
        }
        data.terminal_link = Some(ContextMenuTerminalLink {
            target,
            host_alias: Some(host_alias),
        });
        cx.notify();
    }

    /// Move the keyboard highlight within the open context menu by `delta`.
    pub(super) fn context_menu_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.as_mut() else {
            return;
        };
        let ids = menu.enabled_ids();
        if ids.is_empty() {
            return;
        }
        let next = match menu
            .selected
            .and_then(|s| ids.iter().position(|&id| id == s))
        {
            None => {
                if delta < 0 {
                    ids.len() - 1
                } else {
                    0
                }
            }
            Some(pos) => (pos as isize + delta).rem_euclid(ids.len() as isize) as usize,
        };
        menu.selected = Some(ids[next]);
        cx.notify();
    }

    /// Activate the currently keyboard-highlighted action row (Enter).
    pub(super) fn context_menu_select_current(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.context_menu.as_ref().and_then(|m| m.selected) else {
            self.context_menu_close(cx);
            return;
        };
        self.context_menu_click(id, cx);
    }

    /// Execute action `id` from the open context menu, closing the menu first.
    pub fn context_menu_click(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        let (rows, actions) = menu.build();
        let enabled = rows.iter().any(|r| {
            matches!(
                r,
                ContextMenuRow::Action {
                    id: rid,
                    disabled: false,
                    ..
                } if *rid == id
            )
        });
        cx.notify();
        if !enabled {
            return;
        }
        let Some(action) = actions.get(id).cloned() else {
            return;
        };
        let is_buffer_switcher = matches!(menu.kind, ContextMenuKind::BufferSwitcher(_));
        let editor_stamp = match &menu.kind {
            ContextMenuKind::Editor(data) => Some((data.buffer_name.clone(), data.buffer_tick)),
            ContextMenuKind::BufferSwitcher(_) => None,
        };
        if is_buffer_switcher {
            self.buffer_switcher_fold_menu();
        }
        match action {
            ContextMenuAction::ProseReplace {
                start,
                end,
                replacement,
            } => {
                if editor_stamp.as_ref().is_none_or(|(name, tick)| {
                    *name != self.active.name || *tick != self.active.buffer.tick()
                }) {
                    self.echo("Buffer changed; replacement cancelled", cx);
                    return;
                }
                let range = self.active.buffer.clamp_range(start..end);
                self.undo_boundary();
                let cursor = self.edit(range, &replacement);
                self.collapse_to(cursor);
                self.evil_clamp_cursor();
                cx.notify();
                self.run_script("(spell--schedule)", cx);
            }
            ContextMenuAction::SpellLearn(word) => {
                let q = steel_quote(&word);
                self.run_script(&format!("(spell--learn {q})"), cx);
            }
            ContextMenuAction::SpellIgnore(word) => {
                let q = steel_quote(&word);
                self.run_script(&format!("(spell--ignore {q})"), cx);
            }
            ContextMenuAction::GrammarIgnore(text) => {
                let q = steel_quote(&text);
                self.run_script(&format!("(spell--ignore-grammar {q})"), cx);
            }
            ContextMenuAction::ApplyCodeAction(code_action) => {
                if editor_stamp.as_ref().is_none_or(|(name, tick)| {
                    *name != self.active.name || *tick != self.active.buffer.tick()
                }) {
                    self.echo("Buffer changed; code action not applied", cx);
                    return;
                }
                self.apply_code_action(code_action, cx);
            }
            ContextMenuAction::OpenTerminalUrl(url) => {
                self.open_terminal_url(&url, cx);
            }
            ContextMenuAction::OpenTerminalFile {
                path,
                line,
                col,
                host_alias,
            } => {
                if let Some(alias) = host_alias {
                    self.open_remote_term_link_target(
                        &alias,
                        crate::terminal::TermLinkTarget::File { path, line, col },
                        cx,
                    );
                } else {
                    self.open_file_at(path, line, col, cx);
                }
            }
            ContextMenuAction::CopyText { text, echo } => {
                self.set_clipboard(&text, cx);
                self.echo(echo, cx);
            }
            ContextMenuAction::ListDiagnostics => {
                self.run_script("(list-diagnostics)", cx);
            }
            ContextMenuAction::LspGotoDefinition => {
                self.lsp_goto("textDocument/definition", "definition", cx);
            }
            ContextMenuAction::LspFindReferences => {
                self.lsp_references(cx);
            }
            ContextMenuAction::Cut => {
                self.apply_command(EditorCommand::ClipboardCut, cx);
            }
            ContextMenuAction::Copy => {
                self.apply_command(EditorCommand::ClipboardCopy, cx);
            }
            ContextMenuAction::Paste => {
                self.apply_command(EditorCommand::ClipboardPaste, cx);
            }
            ContextMenuAction::SelectAll => {
                self.apply_command(EditorCommand::MarkWholeBuffer, cx);
            }
            ContextMenuAction::BufferSwitchLocal(name) => {
                self.switch_to_buffer(&name, cx);
            }
            ContextMenuAction::BufferOpenRemote { alias, remote_name } => {
                self.multiplexer_open_remote_buffer(&alias, &remote_name, cx);
            }
            ContextMenuAction::BufferOpenSplit { target, axis } => match target {
                BufferSplitTarget::Local(name) => {
                    self.ensure_local_workspace(cx);
                    let new_id = self.next_pane_id;
                    self.split_window_ratio_local(axis, 0.5, cx);
                    self.select_pane(new_id, cx);
                    self.switch_to_buffer_in_current_pane(&name, true, cx);
                }
                BufferSplitTarget::Remote { alias, remote_name } => {
                    if self.active_workspace_host().remote_alias() != Some(alias.as_str()) {
                        self.multiplexer_open_remote_buffer(&alias, &remote_name, cx);
                    } else {
                        let new_id = self.next_pane_id;
                        self.split_window_ratio_local(axis, 0.5, cx);
                        self.select_pane(new_id, cx);
                        self.multiplexer_open_remote_buffer_in_current_pane(
                            &alias,
                            &remote_name,
                            cx,
                        );
                    }
                }
            },
            ContextMenuAction::BufferRenameLocal(name) => {
                let prompt = format!("Rename buffer {name} to: ");
                self.open_minibuffer(
                    &prompt,
                    MinibufferPurpose::RenameBuffer(name.clone()),
                    &name,
                    cx,
                );
            }
            ContextMenuAction::BufferRenameRemote {
                alias,
                buf_id,
                remote_name,
            } => {
                let prompt = format!("Rename {alias}:{remote_name} to: ");
                self.open_minibuffer(
                    &prompt,
                    MinibufferPurpose::RenameRemoteBuffer { alias, buf_id },
                    &remote_name,
                    cx,
                );
            }
            ContextMenuAction::BufferSaveLocal(name) => {
                if self.active.name != name {
                    self.switch_to_buffer(&name, cx);
                }
                if self.active.name == name {
                    self.save_buffer(cx);
                }
            }
            ContextMenuAction::BufferSaveRemote { alias, buf_id } => {
                self.multiplexer_save_remote_buffer(&alias, buf_id, cx);
            }
            ContextMenuAction::BufferRevertLocal(name) => {
                if self.active.name != name {
                    self.switch_to_buffer(&name, cx);
                }
                if self.active.name == name {
                    self.revert_buffer(cx);
                }
            }
            ContextMenuAction::BufferToggleReadOnly(name) => {
                if self.active.name == name {
                    self.toggle_read_only(cx);
                } else if let Some(idx) = self.inactive_index(&name) {
                    if self.inactive[idx].special.is_some()
                        && self.inactive[idx].grid.is_none()
                        && self.inactive[idx].hex.is_none()
                    {
                        self.echo(format!("{name} has its own editing rules"), cx);
                    } else {
                        self.inactive[idx].read_only = !self.inactive[idx].read_only;
                        let state = if self.inactive[idx].read_only {
                            "enabled"
                        } else {
                            "disabled"
                        };
                        self.echo(format!("Read-Only mode {state} in {name}"), cx);
                    }
                }
                cx.notify();
            }
            ContextMenuAction::BufferCloseLocal(name) => {
                if name == self.active.name {
                    self.pane_header_close(self.selected_pane, cx);
                } else if self.doc(&name).is_some_and(buffers::doc_needs_kill_confirm) {
                    self.kill_buffer_and_window_named_confirming(&name, cx);
                } else {
                    self.close_empty_panes_showing_buffer(&name);
                    self.kill_buffer_named(&name, cx);
                    self.sync_tab_groups();
                }
            }
            ContextMenuAction::BufferCloseOtherLocal(keep_name) => {
                if let Some(pane_id) = self.pane_showing_buffer(&keep_name) {
                    if pane_id != self.selected_pane {
                        self.select_pane(pane_id, cx);
                    }
                } else if self.active.name != keep_name && self.has_buffer(&keep_name) {
                    self.switch_to_buffer(&keep_name, cx);
                }
                let others: Vec<(String, bool)> = self
                    .docs()
                    .filter(|d| d.remote.is_none() && d.name != keep_name)
                    .map(|d| (d.name.clone(), buffers::doc_needs_kill_confirm(d)))
                    .collect();
                let mut to_close = Vec::new();
                let mut skipped = 0usize;
                for (name, needs_save) in others {
                    if needs_save {
                        skipped += 1;
                    } else {
                        to_close.push(name);
                    }
                }
                let close_set: std::collections::HashSet<&str> =
                    to_close.iter().map(String::as_str).collect();
                self.close_panes_showing_buffers(&close_set);
                let closed = to_close.len();
                for name in &to_close {
                    self.kill_buffer_named_quiet(name, cx);
                }
                self.sync_tab_groups();
                let msg = match (closed, skipped) {
                    (0, 0) => "No other local buffers to close".to_string(),
                    (0, s) => format!("Skipped {s} modified buffer(s)"),
                    (c, 0) => format!("Closed {c} other buffer(s)"),
                    (c, s) => format!("Closed {c} other buffer(s); skipped {s} modified"),
                };
                self.echo(msg, cx);
            }
            ContextMenuAction::BufferKillRemote {
                alias,
                buf_id,
                full_name,
            } => {
                self.multiplexer_kill_remote_buffer(&alias, buf_id, &full_name, cx);
            }
            ContextMenuAction::HostConnect {
                alias,
                url,
                token,
                fingerprint,
            } => {
                self.multiplexer_connect(alias, url, token, fingerprint, false, cx);
            }
            ContextMenuAction::HostForget(alias) => {
                self.multiplexer_disconnect(&alias, cx);
                let _ = crate::multiplexer::config::remove_host(
                    &crate::multiplexer::multiplexer_state_dir(),
                    &alias,
                );
                self.multiplexer_ui_changed(cx);
                self.echo(format!("multiplexer: forgot host {alias}"), cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui::{TestAppContext, point, px};

    use super::*;

    fn labels(view: &ContextMenuView) -> Vec<String> {
        view.rows
            .iter()
            .filter_map(|r| match r {
                ContextMenuRow::Action { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect()
    }

    fn action_id(view: &ContextMenuView, want: &str) -> Option<usize> {
        view.rows.iter().find_map(|r| match r {
            ContextMenuRow::Action { id, label, .. } if label.as_ref() == want => Some(*id),
            _ => None,
        })
    }

    #[gpui::test]
    fn plain_text_context_menu_tracks_selection_and_readonly(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.replace_whole_buffer("hello world\n", 0, cx);
            e.open_context_menu(point(px(40.), px(60.)), Some(2), cx);
            let view = e.context_menu_view().expect("menu should be open");
            assert_eq!(labels(&view), vec!["Cut", "Copy", "Paste", "Select All"]);
            // Without a selection, Cut and Copy are disabled; Paste and Select All are enabled.
            for row in &view.rows {
                if let ContextMenuRow::Action {
                    label, disabled, ..
                } = row
                {
                    match label.as_ref() {
                        "Cut" | "Copy" => assert!(*disabled, "{label} should be disabled"),
                        "Paste" | "Select All" => assert!(!*disabled, "{label} should be enabled"),
                        _ => {}
                    }
                }
            }

            // Select "hello" and reopen: Cut and Copy are now enabled.
            e.move_to(0, cx);
            e.select_to(5, cx);
            e.open_context_menu(point(px(40.), px(60.)), Some(2), cx);
            let view = e.context_menu_view().unwrap();
            for row in &view.rows {
                if let ContextMenuRow::Action {
                    label, disabled, ..
                } = row
                    && matches!(label.as_ref(), "Cut" | "Copy")
                {
                    assert!(!*disabled, "{label} should be enabled with selection");
                }
            }

            // Keyboard Down skips nothing enabled, Up wraps, Enter triggers Select All.
            let select_all_id = action_id(&view, "Select All").unwrap();
            e.context_menu_move(-1, cx);
            assert_eq!(e.context_menu_view().unwrap().selected, Some(select_all_id));
            e.context_menu_select_current(cx);
            assert!(!e.context_menu_open());
            assert_eq!(e.active.selected_range, 0..12);
        });
    }

    #[gpui::test]
    fn spell_and_grammar_context_menu_replaces_and_rejects_stale_updates(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.replace_whole_buffer("helllo a apple\n", 0, cx);
            e.active
                .overlays
                .faces
                .push((0..6, SharedString::from("spell-error")));
            e.active
                .overlays
                .faces
                .push((7..14, SharedString::from("grammar-error")));

            // Right-click on the misspelled word (including its trailing edge).
            e.open_context_menu(point(px(10.), px(20.)), Some(6), cx);
            let seq = e.context_menu.as_ref().unwrap().seq;
            assert!(matches!(
                e.context_menu.as_ref().unwrap().kind,
                ContextMenuKind::Editor(ref data)
                    if matches!(data.prose, ContextMenuProse::Loading { is_grammar: false, .. })
            ));

            // Stale seq is ignored.
            e.context_menu_set_prose(
                ContextMenuProseArgs {
                    seq: seq + 99,
                    kind: "spell".into(),
                    start: 0,
                    end: 6,
                    text: "helllo".into(),
                    description: String::new(),
                    suggestions: vec!["wrong".into()],
                },
                cx,
            );
            assert!(matches!(
                e.context_menu.as_ref().unwrap().kind,
                ContextMenuKind::Editor(ref data)
                    if matches!(data.prose, ContextMenuProse::Loading { .. })
            ));

            // Fresh seq populates suggestions + dictionary/ignore items.
            e.context_menu_set_prose(
                ContextMenuProseArgs {
                    seq,
                    kind: "spell".into(),
                    start: 0,
                    end: 6,
                    text: "helllo".into(),
                    description: String::new(),
                    suggestions: vec!["hello".into(), "hallo".into()],
                },
                cx,
            );
            let view = e.context_menu_view().unwrap();
            let pick = action_id(&view, "hello").expect("suggestion row present");
            assert!(action_id(&view, "Add \"helllo\" to Dictionary").is_some());
            assert!(action_id(&view, "Ignore \"helllo\"").is_some());

            // Clicking the suggestion replaces the word and closes the menu.
            e.context_menu_click(pick, cx);
            assert!(!e.context_menu_open());
            assert_eq!(e.active.buffer.full_text(), "hello a apple\n");

            // Now right-click the grammar squiggle (shifted by -1 byte to 6..13).
            e.open_context_menu(point(px(50.), px(20.)), Some(8), cx);
            let seq2 = e.context_menu.as_ref().unwrap().seq;
            e.context_menu_set_prose(
                ContextMenuProseArgs {
                    seq: seq2,
                    kind: "grammar".into(),
                    start: 6,
                    end: 13,
                    text: "a apple".into(),
                    description: "Use 'an' before a vowel sound".into(),
                    suggestions: vec!["an apple".into()],
                },
                cx,
            );
            let view2 = e.context_menu_view().unwrap();
            assert!(view2.rows.iter().any(|r| matches!(
                r,
                ContextMenuRow::Heading { text, dot: Some(ContextMenuDot::Info) }
                    if text.contains("Use 'an'")
            )));
            let gpick = action_id(&view2, "an apple").expect("grammar suggestion present");
            e.context_menu_click(gpick, cx);
            assert_eq!(e.active.buffer.full_text(), "hello an apple\n");
        });
    }

    #[gpui::test]
    fn lsp_diagnostic_context_menu_shows_and_applies_quick_fixes(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let path = PathBuf::from("/nonexistent/ctx_test.rs");
            e.active.path = Some(path.clone());
            e.active.name = "ctx_test.rs".into();
            e.replace_whole_buffer("let x = foo;\n", 0, cx);
            let uri = lsp::path_to_uri(&path);

            e.diagnostics.insert(
                uri.clone(),
                vec![RawDiagnostic {
                    start: lsp::Position {
                        line: 0,
                        character: 8,
                    },
                    end: lsp::Position {
                        line: 0,
                        character: 11,
                    },
                    severity: lsp::Severity::Error,
                    message: "cannot find value `foo` in this scope".into(),
                    raw: serde_json::json!({}),
                }],
            );

            // Right-click on `foo` (bytes 8..11).
            e.open_context_menu(point(px(80.), px(20.)), Some(9), cx);
            let seq = e.context_menu.as_ref().unwrap().seq;
            let view = e.context_menu_view().unwrap();
            assert!(view.rows.iter().any(|r| matches!(
                r,
                ContextMenuRow::Heading { text, dot: Some(ContextMenuDot::Error) }
                    if text.contains("cannot find value `foo`")
            )));
            assert!(action_id(&view, "Copy Diagnostic Message").is_some());
            assert!(action_id(&view, "Show All Diagnostics").is_some());

            // Simulate async LSP codeAction reply arriving for this menu.
            let changes = vec![(
                uri,
                vec![lsp::TextEdit {
                    start: lsp::Position {
                        line: 0,
                        character: 8,
                    },
                    end: lsp::Position {
                        line: 0,
                        character: 11,
                    },
                    new_text: "bar".into(),
                }],
            )];
            e.context_menu_set_code_actions(
                seq,
                vec![lsp::CodeAction {
                    title: "Replace with `bar`".into(),
                    edit: Some(lsp::WorkspaceEdit { changes }),
                    command: None,
                    resolve: None,
                }],
                cx,
            );

            let view = e.context_menu_view().unwrap();
            let fix = action_id(&view, "Replace with `bar`").expect("quick fix row present");
            e.context_menu_click(fix, cx);
            assert!(!e.context_menu_open());
            assert_eq!(e.active.buffer.full_text(), "let x = bar;\n");
        });
    }

    #[gpui::test]
    fn buffer_switcher_right_click_local_rename_split_readonly_and_close_others(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Create two additional local buffers: one file-backed, one scratch.
            let mut file_doc = make_document(
                "notes.md".into(),
                Some(PathBuf::from("/tmp/example/notes.md")),
                "hello",
            );
            file_doc.modified = true;
            e.switch_to_doc(file_doc);
            e.switch_to_doc(make_document("work.rs".into(), None, "fn main() {}"));

            // Open the buffer switcher: rows are [0: notes.md, 1: work.rs (active)]
            // (`*scratch*` is a special buffer hidden by default).
            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            assert_eq!(sw.groups[0].rows[0].label.as_ref(), "notes.md");
            let notes_idx = sw.groups[0].rows[0].selectable_index.unwrap();

            // Right-click inactive file-backed buffer `notes.md`.
            e.buffer_switcher_open_context_menu(notes_idx, point(px(120.), px(90.)), cx);
            let menu = e.context_menu_view().expect("context menu should open");
            let got = labels(&menu);
            assert!(got.contains(&"Switch to Buffer".to_string()));
            assert!(got.contains(&"Open in Split Right".to_string()));
            assert!(got.contains(&"Open in Split Below".to_string()));
            assert!(got.contains(&"Rename Buffer…".to_string()));
            assert!(got.contains(&"Save Buffer".to_string()));
            assert!(got.contains(&"Revert Buffer".to_string()));
            assert!(got.contains(&"Make Read-Only".to_string()));
            assert!(got.contains(&"Copy Buffer Name".to_string()));
            assert!(got.contains(&"Copy File Path".to_string()));
            assert!(got.contains(&"Close Buffer".to_string()));
            assert!(got.contains(&"Close Other Buffers".to_string()));

            // Click "Rename Buffer…" on inactive `notes.md` -> opens minibuffer prefilled.
            let rename_id = action_id(&menu, "Rename Buffer…").unwrap();
            e.context_menu_click(rename_id, cx);
            assert!(!e.context_menu_open());
            assert!(!e.titlebar_dropdown_open());
            let mb = e
                .minibuffer
                .as_mut()
                .expect("rename minibuffer should open");
            assert!(
                matches!(mb.purpose, MinibufferPurpose::RenameBuffer(ref n) if n == "notes.md")
            );
            assert_eq!(mb.input, "notes.md");
            mb.set_input("journal.md".into());
            e.mb_submit(cx);
            // Active buffer stayed `work.rs`, while `notes.md` was renamed to `journal.md`!
            assert_eq!(e.buffer_name(), "work.rs");
            assert!(e.has_buffer("journal.md"));
            assert!(!e.has_buffer("notes.md"));

            // Toggle read-only on inactive `journal.md`.
            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            let journal_idx = sw.groups[0]
                .rows
                .iter()
                .find(|r| r.label.as_ref() == "journal.md")
                .unwrap()
                .selectable_index
                .unwrap();
            e.buffer_switcher_open_context_menu(journal_idx, point(px(120.), px(90.)), cx);
            let ro_id = action_id(&e.context_menu_view().unwrap(), "Make Read-Only").unwrap();
            e.context_menu_click(ro_id, cx);
            assert!(e.doc_by_name("journal.md").unwrap().read_only);

            // Open `journal.md` in Split Right -> creates a second pane showing `journal.md`.
            assert_eq!(e.panes.len(), 1);
            e.buffer_switcher_toggle(cx);
            e.buffer_switcher_open_context_menu(journal_idx, point(px(120.), px(90.)), cx);
            let split_id =
                action_id(&e.context_menu_view().unwrap(), "Open in Split Right").unwrap();
            e.context_menu_click(split_id, cx);
            assert_eq!(e.panes.len(), 2);
            assert_eq!(e.buffer_name(), "journal.md");

            // Close Other Buffers keeping `work.rs`: closes unmodified `*scratch*`, preserves modified `journal.md`.
            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            let work_idx = sw.groups[0]
                .rows
                .iter()
                .find(|r| r.label.as_ref() == "work.rs")
                .unwrap()
                .selectable_index
                .unwrap();
            e.buffer_switcher_open_context_menu(work_idx, point(px(120.), px(90.)), cx);
            let close_others_id =
                action_id(&e.context_menu_view().unwrap(), "Close Other Buffers").unwrap();
            e.context_menu_click(close_others_id, cx);
            assert!(e.has_buffer("work.rs"));
            assert!(
                e.has_buffer("journal.md"),
                "modified file buffer must be preserved"
            );
            assert!(
                !e.has_buffer("*scratch*"),
                "unmodified buffer should be closed"
            );
        });
    }

    #[gpui::test]
    fn buffer_switcher_right_click_remote_buffer_and_offline_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Connected remote host with a buffer.
            let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
            e.multiplexer_clients.connections.insert(
                "mac-mini".into(),
                crate::editor::multiplexer_client::MultiplexerHostConnection {
                    conn_id: 1,
                    alias: "mac-mini".into(),
                    url: "https://mac-mini.tail.ts.net".into(),
                    handle,
                    client_id: 1,
                    last_session_id: None,
                    session: None,
                    remote_buffers: vec![crate::multiplexer::protocol::BufferSummary {
                        buf_id: 42,
                        name: "macros".into(),
                        kind: crate::multiplexer::BufferKind::Text,
                        major_mode: "fundamental".into(),
                        path: Some("/Users/dev/macros/README.md".into()),
                        modified: true,
                        read_only: false,
                        rev: 1,
                        special_mode: None,
                        size_hint: 100,
                        command_running: false,
                        has_unread: false,
                    }],
                    remote_tab_groups: Vec::new(),
                    last_active_remote_group_id: None,
                    connected: true,
                    last_error: None,
                },
            );
            // Saved offline host.
            crate::multiplexer::config::upsert_host(
                &crate::multiplexer::multiplexer_state_dir(),
                crate::multiplexer::config::SavedHost {
                    alias: "offline-box".into(),
                    url: "https://offline-box.tail.ts.net".into(),
                    cert_fingerprint: None,
                    token: None,
                },
            )
            .unwrap();

            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            let remote_idx = sw.groups[1].rows[0].selectable_index.unwrap();
            let offline_idx = sw.groups[2].rows[0].selectable_index.unwrap();

            // Right-click remote buffer `macros`: verify Rename, Save, Split, Copy, Kill.
            e.buffer_switcher_open_context_menu(remote_idx, point(px(140.), px(140.)), cx);
            let menu = e.context_menu_view().unwrap();
            let got = labels(&menu);
            assert!(got.contains(&"Open Buffer".to_string()));
            assert!(got.contains(&"Open in Split Right".to_string()));
            assert!(got.contains(&"Open in Split Below".to_string()));
            assert!(got.contains(&"Rename Buffer…".to_string()));
            assert!(got.contains(&"Save Buffer".to_string()));
            assert!(got.contains(&"Copy Buffer Name".to_string()));
            assert!(got.contains(&"Copy File Path".to_string()));
            assert!(got.contains(&"Kill Buffer on Host".to_string()));

            let rename_id = action_id(&menu, "Rename Buffer…").unwrap();
            e.context_menu_click(rename_id, cx);
            let mb = e
                .minibuffer
                .as_ref()
                .expect("remote rename minibuffer should open");
            assert!(matches!(
                mb.purpose,
                MinibufferPurpose::RenameRemoteBuffer { ref alias, buf_id: 42 }
                if alias == "mac-mini"
            ));
            assert_eq!(mb.input, "macros");
            e.minibuffer = None;

            // Right-click offline host row: verify Connect, Copy Host URL, Forget Host.
            e.buffer_switcher_toggle(cx);
            e.buffer_switcher_open_context_menu(offline_idx, point(px(140.), px(200.)), cx);
            let host_menu = e.context_menu_view().unwrap();
            assert_eq!(
                labels(&host_menu),
                vec!["Connect", "Copy Host URL", "Forget Host"]
            );
            let forget_id = action_id(&host_menu, "Forget Host").unwrap();
            e.context_menu_click(forget_id, cx);
            assert!(
                crate::multiplexer::config::load_hosts(
                    &crate::multiplexer::multiplexer_state_dir()
                )
                .is_empty()
            );
        });
    }

    #[gpui::test]
    fn close_other_buffers_on_two_terminal_tab_group_collapses_split_without_messages_pane(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Set up a tab group with two terminal panels and an inactive `*Messages*` buffer.
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            let new_id = e.next_pane_id;
            e.split_window(SplitAxis::Horizontal, cx);
            e.mark_pane_ephemeral(new_id);
            e.select_pane(new_id, cx);
            e.switch_to_doc(make_special_document("*terminal*<2>".into(), "term", ""));
            e.echo("prior log message", cx);
            assert!(e.has_buffer("*Messages*"));
            assert_eq!(e.panes.len(), 2);
            assert_eq!(e.layout.leaves().len(), 2);

            // Right-click the tab group pill in the title bar and click "Close Other Buffers".
            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 1);
            assert_eq!(tabs[0].buffers.len(), 2);
            e.titlebar_tab_open_context_menu(&tabs[0].target, point(px(200.), px(20.)), cx);
            let close_others_id =
                action_id(&e.context_menu_view().unwrap(), "Close Other Buffers").unwrap();
            e.context_menu_click(close_others_id, cx);

            // Only the kept terminal remains in a single pane; `*terminal*` is closed and
            // `*Messages*` is NOT placed in a second pane.
            assert_eq!(
                e.panes.len(),
                1,
                "split pane for closed terminal must collapse"
            );
            assert_eq!(e.layout.leaves().len(), 1);
            assert_eq!(e.active.name, "*terminal*<2>");
            assert_eq!(e.panes[0].buffer, "*terminal*<2>");
            assert!(!e.has_buffer("*terminal*"));
            assert!(
                !e.panes.iter().any(|p| p.buffer == "*Messages*"),
                "*Messages* must not replace the closed terminal pane"
            );
            let tabs_after = e.titlebar_tabs();
            assert_eq!(tabs_after.len(), 1);
            assert_eq!(tabs_after[0].buffers.len(), 1);
            assert_eq!(tabs_after[0].buffers[0].title.as_ref(), "*terminal*<2>");
        });
    }

    #[gpui::test]
    fn close_other_buffers_via_switcher_collapses_non_selected_terminal_and_other_tab_groups(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Tab group 1: two terminals (`*terminal*` and `*terminal*<2>`).
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            let pane2 = e.next_pane_id;
            e.split_window(SplitAxis::Horizontal, cx);
            e.mark_pane_ephemeral(pane2);
            e.select_pane(pane2, cx);
            e.switch_to_doc(make_special_document("*terminal*<2>".into(), "term", ""));

            // Tab group 2: an unmodified terminal (should be dropped entirely).
            e.new_workspace_tab(cx);
            e.switch_to_doc(make_special_document("*terminal*<3>".into(), "term", ""));

            // Tab group 3: a modified file + an unmodified terminal (modified file survives,
            // unmodified terminal pane collapses).
            e.new_workspace_tab(cx);
            let mut dirty = make_document(
                "dirty.rs".into(),
                Some(PathBuf::from("/tmp/dirty.rs")),
                "unsaved",
            );
            dirty.modified = true;
            e.switch_to_doc(dirty);
            let dirty_split = e.next_pane_id;
            e.split_window(SplitAxis::Horizontal, cx);
            e.mark_pane_ephemeral(dirty_split);
            e.select_pane(dirty_split, cx);
            e.switch_to_doc(make_special_document("*terminal*<4>".into(), "term", ""));
            e.echo("seed messages", cx);

            // Switch back to tab group 1 (active pane is `*terminal*<2>`).
            let ws1_id = e.workspace_tabs[0].id;
            e.switch_workspace_tab(ws1_id, cx);
            assert_eq!(e.panes.len(), 2);
            assert_eq!(e.workspace_tabs.len(), 3);

            // Open the buffer switcher, right-click `*terminal*` (the NON-selected pane),
            // and click "Close Other Buffers".
            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            let term1_idx = sw.groups[0]
                .rows
                .iter()
                .find(|r| r.label.as_ref() == "*terminal*")
                .unwrap()
                .selectable_index
                .unwrap();
            e.buffer_switcher_open_context_menu(term1_idx, point(px(120.), px(90.)), cx);
            let close_others_id =
                action_id(&e.context_menu_view().unwrap(), "Close Other Buffers").unwrap();
            e.context_menu_click(close_others_id, cx);

            // Active tab group collapsed to sole `*terminal*` pane.
            assert_eq!(e.active.name, "*terminal*");
            assert_eq!(e.panes.len(), 1);
            assert_eq!(e.layout.leaves().len(), 1);
            assert_eq!(e.panes[0].buffer, "*terminal*");
            assert!(!e.has_buffer("*terminal*<2>"));
            assert!(!e.has_buffer("*terminal*<3>"));
            assert!(!e.has_buffer("*terminal*<4>"));
            assert!(e.has_buffer("dirty.rs"));

            // Tab group 2 (only `*terminal*<3>`) was dropped; tab group 3 survived with
            // only its `dirty.rs` pane.
            assert_eq!(e.workspace_tabs.len(), 2);
            let other_ws = e
                .workspace_tabs
                .iter()
                .enumerate()
                .find(|(i, _)| *i != e.active_workspace_idx)
                .map(|(_, w)| w)
                .unwrap();
            assert_eq!(other_ws.panes.len(), 1);
            assert_eq!(other_ws.panes[0].buffer, "dirty.rs");
            assert_eq!(other_ws.layout.leaves().len(), 1);
        });
    }

    #[gpui::test]
    fn close_buffer_on_split_terminal_collapses_pane_without_messages(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.mark_pane_ephemeral(0);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            let pane2 = e.next_pane_id;
            e.split_window(SplitAxis::Horizontal, cx);
            e.mark_pane_ephemeral(pane2);
            e.select_pane(pane2, cx);
            e.switch_to_doc(make_special_document("*terminal*<2>".into(), "term", ""));
            e.echo("seed messages", cx);

            // Right-click the non-selected `*terminal*` in the buffer switcher and click "Close Buffer".
            e.buffer_switcher_toggle(cx);
            let sw = e.buffer_switcher_view(312.0);
            let term1_idx = sw.groups[0]
                .rows
                .iter()
                .find(|r| r.label.as_ref() == "*terminal*")
                .unwrap()
                .selectable_index
                .unwrap();
            e.buffer_switcher_open_context_menu(term1_idx, point(px(120.), px(90.)), cx);
            let close_id = action_id(&e.context_menu_view().unwrap(), "Close Buffer").unwrap();
            e.context_menu_click(close_id, cx);

            assert_eq!(e.panes.len(), 1);
            assert_eq!(e.layout.leaves().len(), 1);
            assert_eq!(e.active.name, "*terminal*<2>");
            assert!(!e.has_buffer("*terminal*"));
            assert!(!e.panes.iter().any(|p| p.buffer == "*Messages*"));
        });
    }

    #[gpui::test]
    fn terminal_right_click_url_and_plain_text(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let term =
                crate::terminal::Terminal::new_for_test(42, "*terminal*".into(), 80, 24, None);
            term.feed_str_for_test("visit https://macros.dev/docs now\r\n");
            e.terminals.insert(42, term);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            e.set_terminal_geometry(42, point(px(0.), px(0.)), px(10.), px(20.), 80, 24);

            // Right-click on the URL (column 10 -> x = 105, row 0 -> y = 10).
            e.open_context_menu(point(px(105.), px(10.)), None, cx);
            let view = e.context_menu_view().expect("context menu should open");
            assert!(view.rows.iter().any(|r| matches!(
                r,
                ContextMenuRow::Heading { text, dot: None }
                    if text.as_ref() == "https://macros.dev/docs"
            )));
            assert_eq!(
                labels(&view),
                vec!["Open URL in Browser", "Copy URL", "Copy", "Paste"]
            );
            // "Open URL in Browser" is primary and advertises Cmd/Ctrl+Click.
            assert!(view.rows.iter().any(|r| matches!(
                r,
                ContextMenuRow::Action {
                    label,
                    shortcut: Some(_),
                    disabled: false,
                    primary: true,
                    ..
                } if label.as_ref() == "Open URL in Browser"
            )));

            // Clicking "Copy URL" copies the URL and closes the menu.
            let copy_url = action_id(&view, "Copy URL").unwrap();
            e.context_menu_click(copy_url, cx);
            assert!(!e.context_menu_open());
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some("https://macros.dev/docs".to_string())
            );
            assert_eq!(e.status.as_ref(), "Copied URL");

            // Right-click on plain non-URL text ("visit" at col 1 -> x = 15, row 0).
            e.open_context_menu(point(px(15.), px(10.)), None, cx);
            let plain_view = e.context_menu_view().unwrap();
            assert_eq!(labels(&plain_view), vec!["Copy", "Paste"]);
        });
    }

    #[gpui::test]
    fn terminal_right_click_osc8_url_validates_scheme(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let term =
                crate::terminal::Terminal::new_for_test(43, "*terminal*".into(), 80, 24, None);
            // OSC 8 hyperlink with an unsupported scheme so clicking "Open URL in Browser"
            // exercises `open_terminal_url` without spawning an external browser process.
            term.feed_str_for_test("\x1b]8;;javascript:alert(1)\x07clickme\x1b]8;;\x07\r\n");
            e.terminals.insert(43, term);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            e.set_terminal_geometry(43, point(px(0.), px(0.)), px(10.), px(20.), 80, 24);

            e.open_context_menu(point(px(25.), px(10.)), None, cx);
            let view = e.context_menu_view().unwrap();
            let open_id = action_id(&view, "Open URL in Browser").unwrap();
            e.context_menu_click(open_id, cx);
            assert!(!e.context_menu_open());
            assert!(
                e.status.as_ref().starts_with("Failed to open URL:"),
                "unexpected status: {}",
                e.status
            );
        });
    }

    #[gpui::test]
    fn terminal_right_click_file_link_copies_and_opens_at_line(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let dir = std::env::temp_dir().join(format!("macros-ctx-term-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.rs");
        std::fs::write(&file, "line1\nline2\nline3 target\n").unwrap();

        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let term = crate::terminal::Terminal::new_for_test(
                44,
                "*terminal*".into(),
                80,
                24,
                Some(dir.clone()),
            );
            term.feed_str_for_test("error at sample.rs:3:7\r\n");
            e.terminals.insert(44, term);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            e.set_terminal_geometry(44, point(px(0.), px(0.)), px(10.), px(20.), 80, 24);

            // Right-click on "sample.rs:3:7" (starts at col 9 -> x = 115, row 0 -> y = 10).
            e.open_context_menu(point(px(115.), px(10.)), None, cx);
            let view = e.context_menu_view().unwrap();
            assert_eq!(
                labels(&view),
                vec!["Open File", "Copy File Path", "Copy", "Paste"]
            );
            assert!(view.rows.iter().any(|r| matches!(
                r,
                ContextMenuRow::Heading { text, dot: None }
                    if text.ends_with("sample.rs:3:7")
            )));

            // Copy File Path puts the resolved path on the clipboard.
            let copy_path = action_id(&view, "Copy File Path").unwrap();
            e.context_menu_click(copy_path, cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some(file.to_string_lossy().into_owned())
            );

            // Reopen and click "Open File" to visit sample.rs at line 3, col 7.
            e.open_context_menu(point(px(115.), px(10.)), None, cx);
            let open_file = action_id(&e.context_menu_view().unwrap(), "Open File").unwrap();
            e.context_menu_click(open_file, cx);
        });
        cx.run_until_parked();
        ed.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "sample.rs");
            let line = e.active.buffer.line_index_at_byte(e.cursor_offset());
            assert_eq!(line, 2); // 0-based line 2 == 1-based line 3
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn terminal_link_hover_updates_when_link_modifier_toggles(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let term =
                crate::terminal::Terminal::new_for_test(46, "*terminal*".into(), 80, 24, None);
            term.feed_str_for_test("see https://macros.dev/download\r\n");
            e.terminals.insert(46, term);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            let bounds = gpui::Bounds::new(point(px(0.), px(0.)), gpui::size(px(800.), px(480.)));
            e.pane_bounds = vec![(0, bounds)];
            e.set_terminal_geometry(46, point(px(0.), px(0.)), px(10.), px(20.), 80, 24);

            let url_pos = point(px(85.), px(10.));
            assert!(e.terminal_hover_for(46).is_none());

            // Pressing Cmd (macOS) / Ctrl (Linux/Windows) without moving the pointer highlights the link.
            e.terminal_mouse_move(url_pos, true, cx);
            let hover = e
                .terminal_hover_for(46)
                .expect("link should highlight when modifier is pressed");
            assert_eq!(
                hover.target,
                crate::terminal::TermLinkTarget::Url("https://macros.dev/download".into())
            );

            // Releasing the modifier clears the highlight immediately.
            e.terminal_mouse_move(url_pos, false, cx);
            assert!(e.terminal_hover_for(46).is_none());
        });
    }

    #[gpui::test]
    fn remote_terminal_context_menu_populates_async_link_and_ignores_stale_seq(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            let term =
                crate::terminal::Terminal::new_for_test(45, "*terminal*".into(), 80, 24, None);
            e.terminals.insert(45, term);
            e.switch_to_doc(make_special_document("*terminal*".into(), "term", ""));
            e.set_terminal_geometry(45, point(px(0.), px(0.)), px(10.), px(20.), 80, 24);

            // Open over empty cell -> only Copy/Paste initially.
            e.open_context_menu(point(px(15.), px(10.)), None, cx);
            let seq = e.context_menu.as_ref().unwrap().seq;
            assert_eq!(
                labels(&e.context_menu_view().unwrap()),
                vec!["Copy", "Paste"]
            );

            // Stale seq is ignored.
            e.context_menu_set_terminal_link(
                seq + 1,
                "devbox".into(),
                crate::terminal::TermLinkTarget::Url("https://stale.example".into()),
                cx,
            );
            assert_eq!(
                labels(&e.context_menu_view().unwrap()),
                vec!["Copy", "Paste"]
            );

            // Matching seq populates the link actions.
            e.context_menu_set_terminal_link(
                seq,
                "devbox".into(),
                crate::terminal::TermLinkTarget::Url("https://fresh.example".into()),
                cx,
            );
            let view = e.context_menu_view().unwrap();
            assert_eq!(
                labels(&view),
                vec!["Open URL in Browser", "Copy URL", "Copy", "Paste"]
            );
            let copy_id = action_id(&view, "Copy URL").unwrap();
            e.context_menu_click(copy_id, cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some("https://fresh.example".to_string())
            );
        });
    }
}
