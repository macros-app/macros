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
}

/// Live state for the editor's floating right-click context menu.
#[derive(Clone, Debug)]
pub(super) struct ContextMenuState {
    pub(super) seq: u64,
    pub(super) position: Point<Pixels>,
    pub(super) buffer_name: String,
    pub(super) buffer_tick: u64,
    pub(super) prose: ContextMenuProse,
    pub(super) diagnostic: Option<ContextMenuDiagnostic>,
    pub(super) lsp_ready: bool,
    pub(super) read_only: bool,
    pub(super) is_terminal: bool,
    pub(super) has_selection: bool,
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

impl ContextMenuState {
    /// Materialize the ordered rows and parallel action table for rendering and
    /// dispatch.
    pub(super) fn build(&self) -> (Vec<ContextMenuRow>, Vec<ContextMenuAction>) {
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
        match &self.prose {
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
                            self.read_only,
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
                            self.read_only,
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
        if let Some(diag) = &self.diagnostic {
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
                        self.read_only,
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
        if self.lsp_ready && !self.read_only && !self.is_terminal {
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

        // 4. Standard edit actions.
        if !rows.is_empty() {
            rows.push(ContextMenuRow::Separator);
        }
        if self.is_terminal {
            push_action(
                &mut rows,
                &mut actions,
                "Copy".to_string(),
                edit_shortcut("⌘C"),
                !self.has_selection,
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
                self.read_only || !self.has_selection,
                false,
                ContextMenuAction::Cut,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Copy".to_string(),
                edit_shortcut("⌘C"),
                !self.has_selection,
                false,
                ContextMenuAction::Copy,
            );
            push_action(
                &mut rows,
                &mut actions,
                "Paste".to_string(),
                edit_shortcut("⌘V"),
                self.read_only,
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
        self.context_menu_seq = self.context_menu_seq.wrapping_add(1);
        let seq = self.context_menu_seq;
        let is_terminal = self.pane_terminal_id(self.selected_pane).is_some();
        let read_only = is_terminal || self.active.special.is_some();
        let has_selection = if is_terminal {
            self.pane_terminal_id(self.selected_pane)
                .and_then(|tid| self.terminals.get(&tid))
                .and_then(|t| t.selection_text())
                .is_some()
        } else {
            self.region().is_some()
        };
        let lsp_ready = !read_only && self.context_menu_lsp_ready();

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
            buffer_name: self.active.name.clone(),
            buffer_tick: self.active.buffer.tick(),
            prose,
            diagnostic,
            lsp_ready,
            read_only,
            is_terminal,
            has_selection,
            selected: None,
        });
        cx.notify();

        // Kick off asynchronous lookups after installing the menu so immediate
        // replies (e.g. in tests or pipe cache) find the live menu entry.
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
                && let Some(diag) = menu.diagnostic.as_mut()
            {
                diag.loading_actions = false;
                cx.notify();
            }
        }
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
        if menu.seq != args.seq
            || menu.buffer_name != self.active.name
            || menu.buffer_tick != self.active.buffer.tick()
        {
            return;
        }
        menu.prose = match args.kind.as_str() {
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
        if menu.seq != seq
            || menu.buffer_name != self.active.name
            || menu.buffer_tick != self.active.buffer.tick()
        {
            return;
        }
        if let Some(diag) = menu.diagnostic.as_mut() {
            diag.loading_actions = false;
            diag.actions = actions;
        }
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
        match action {
            ContextMenuAction::ProseReplace {
                start,
                end,
                replacement,
            } => {
                if menu.buffer_name != self.active.name
                    || menu.buffer_tick != self.active.buffer.tick()
                {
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
                if menu.buffer_name != self.active.name
                    || menu.buffer_tick != self.active.buffer.tick()
                {
                    self.echo("Buffer changed; code action not applied", cx);
                    return;
                }
                self.apply_code_action(code_action, cx);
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
                e.context_menu.as_ref().unwrap().prose,
                ContextMenuProse::Loading {
                    is_grammar: false,
                    ..
                }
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
                e.context_menu.as_ref().unwrap().prose,
                ContextMenuProse::Loading { .. }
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
}
