//! The mode line (status bar) for [`Editor`]: the Emacs `mode-line-format`
//! analogue. Scheme (`scheme/modeline.scm`) defines an ordered segment list;
//! live fields are resolved from current editor state per frame in Rust,
//! because the renderer can't call Scheme per frame.
//!
//! Both the top per-pane header bar (`mode-line-position = "top"`) and the
//! classic bottom mode line (`mode-line-position = "bottom"`) read directly
//! from `self.mode_line_format` in exact Scheme order, honoring
//! `(ml-align-right)`, `(ml-priority ...)`, `(ml-style ...)`, faces, and
//! custom Scheme slots/literals.

use gpui::SharedString;

use super::*;

/// One field of a mode-line segment — either inert text, an alignment split,
/// or a live value the renderer pulls from current editor state every frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MlField {
    /// Inert text (separators, parens, or custom labels Scheme puts in the format).
    Literal(String),
    /// Right-alignment boundary (`(ml-align-right)`): items before it render
    /// on the left, items after it render on the right.
    AlignRight,
    /// `**` when the buffer is modified, `--` when saved; `%%` (`%*` if
    /// modified) while it's read-only.
    Modified,
    /// The active buffer's name.
    BufferName,
    /// The active mode names, space-joined, then `Narrow` / `Ovwrt` when active.
    Modes,
    /// The evil/helix modal state tag (`<N>`, `<I>`, `<V>`, `<L>`, `<B>`, `<S>`),
    /// "" when modal editing is off.
    EvilMode,
    /// Ready language-server names, space-joined.
    Lsp,
    /// The LSP diagnostic summary ("E:n W:n"), "" when clean.
    Diagnostics,
    /// A grid buffer's range summary (`24 cells · Sum 1,204 · Avg 50.2`),
    /// "" outside a grid or without a multi-cell selection.
    Grid,
    /// The grid cursor's address and column type (`C7 · int`), or the
    /// selected range.
    GridCell,
    /// The grid's active filters and how many rows they show.
    GridFilter,
    /// Active project/toolchain environment reported by shell integration (`venv:.venv`, `nix`, …).
    ShellEnv,
    /// A named register written from Scheme via `set-mode-line-slot`.
    Slot(String),
}

/// Responsive width-shedding priority for a segment in the top pane header.
/// Controlled in Scheme via `(ml-priority 'always|'high|'medium|'low seg)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MlPriority {
    /// Always visible, even in very narrow splits (`< 300px`).
    Always,
    /// Visible in narrow splits and wider (`>= 300px`).
    High,
    /// Visible in medium splits and wider (`>= 460px`).
    Medium,
    /// Visible only in wide panes (`>= 680px`).
    Low,
}

impl MlPriority {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "always" => Some(Self::Always),
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }

    pub fn min_tier(self) -> HeaderWidthTier {
        match self {
            Self::Always => HeaderWidthTier::VeryNarrow,
            Self::High => HeaderWidthTier::Narrow,
            Self::Medium => HeaderWidthTier::Medium,
            Self::Low => HeaderWidthTier::Wide,
        }
    }
}

/// Visual rendering style for a segment in the top pane header.
/// Controlled in Scheme via `(ml-style 'auto|'title|'pill|'text|'muted|'git seg)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MlStyle {
    /// Smart built-in presentation per field/slot.
    #[default]
    Auto,
    /// Primary bright medium-weight title text with ellipsis truncation.
    Title,
    /// Soft-tinted rounded badge pill.
    Pill,
    /// Crisp normal text honoring its face.
    Text,
    /// Secondary muted metadata text.
    Muted,
    /// Git branch icon (`icons/git-branch.svg`) + truncated branch text.
    Git,
}

impl MlStyle {
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "title" => Self::Title,
            "pill" => Self::Pill,
            "text" => Self::Text,
            "muted" => Self::Muted,
            "git" => Self::Git,
            _ => Self::Auto,
        }
    }
}

/// One mode-line segment: a [`MlField`] plus optional styling and responsive
/// priority. `prefix`/`suffix` wrap the resolved value in the bottom bar ONLY
/// when non-empty. `face` names a theme face for the whole span, or `None` for
/// the default color.
#[derive(Clone)]
pub struct MlSeg {
    pub field: MlField,
    pub face: Option<SharedString>,
    pub prefix: String,
    pub suffix: String,
    pub priority: Option<MlPriority>,
    pub style: MlStyle,
}

impl MlSeg {
    pub(super) fn new(field: MlField, face: Option<&str>, prefix: &str, suffix: &str) -> Self {
        MlSeg {
            field,
            face: face.map(|f| SharedString::from(f.to_string())),
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
            priority: None,
            style: MlStyle::Auto,
        }
    }

    fn effective_priority(&self) -> MlPriority {
        if let Some(p) = self.priority {
            return p;
        }
        match &self.field {
            MlField::EvilMode | MlField::Modified | MlField::BufferName => MlPriority::Always,
            MlField::Diagnostics | MlField::GridFilter => MlPriority::High,
            MlField::Slot(k) if k == "dap" || k == "multiplexer-focus" => MlPriority::High,
            MlField::Modes | MlField::GridCell | MlField::Literal(_) => MlPriority::Medium,
            MlField::Slot(k) if k == "project" => MlPriority::Low,
            MlField::Slot(_) => MlPriority::Medium,
            MlField::ShellEnv | MlField::Grid | MlField::Lsp => MlPriority::Low,
            MlField::AlignRight => MlPriority::Always,
        }
    }

    /// Inert ASCII glue literals (whitespace, parens, brackets, separators)
    /// used in the classic bottom mode line are omitted in the top header
    /// unless the user explicitly styled or prioritized them.
    fn is_bottom_glue_literal(&self) -> bool {
        let MlField::Literal(s) = &self.field else {
            return false;
        };
        if self.face.is_some() || self.style != MlStyle::Auto || self.priority.is_some() {
            return false;
        }
        let trimmed = s.trim();
        trimmed.is_empty()
            || trimmed
                .chars()
                .all(|c| matches!(c, '(' | ')' | '[' | ']' | '-' | '|' | ':'))
    }
}

/// The built-in mode-line layout, used before `scheme/modeline.scm` installs its
/// own (and whenever no config does). Mirrors `scheme/modeline.scm`'s default.
pub(super) fn default_mode_line_format() -> Vec<MlSeg> {
    use MlField::*;
    vec![
        MlSeg::new(EvilMode, None, "", "  "),
        MlSeg::new(Modified, None, "", ""),
        MlSeg::new(Literal("  ".into()), None, "", ""),
        MlSeg::new(BufferName, None, "", ""),
        MlSeg::new(AlignRight, None, "", ""),
        MlSeg::new(Diagnostics, None, "  ", ""),
        MlSeg::new(
            Slot("multiplexer-focus".into()),
            Some("magit-label-new"),
            "  [",
            "]",
        ),
        MlSeg::new(GridFilter, Some("warning"), "  [", "]"),
        MlSeg::new(Slot("lsp-progress".into()), None, "  [", "]"),
        MlSeg::new(GridCell, None, "  ", ""),
        MlSeg::new(Grid, None, "  ", ""),
        MlSeg::new(ShellEnv, Some("magit-label-new"), "  [", "]"),
        MlSeg::new(Slot("project".into()), None, "  [", "]"),
        MlSeg::new(Slot("git".into()), Some("magit-branch"), "  git:", ""),
        MlSeg::new(Literal("  (".into()), None, "", ""),
        MlSeg::new(Modes, None, "", ""),
        MlSeg::new(Literal(")".into()), None, "", ""),
        MlSeg::new(Lsp, None, "  lsp ", ""),
    ]
}

/// Parse the `set-mode-line-format` payload into renderable segments. Each token
/// is either a bare string (a literal with the default face) or a tab-joined
/// `kind\tpayload\tface\tprefix\tsuffix[\tpriority[\tstyle]]` produced by
/// `scheme/modeline.scm`'s `ml-*` helpers. An unknown `field` name renders as a
/// visible `?name` marker so a typo in config is obvious rather than silent.
pub(super) fn parse_mode_line_format(tokens: Vec<String>) -> Vec<MlSeg> {
    tokens
        .into_iter()
        .map(|token| {
            if !token.contains('\t') {
                return MlSeg::new(MlField::Literal(token), None, "", "");
            }
            let mut parts = token.splitn(7, '\t');
            let kind = parts.next().unwrap_or("");
            let payload = parts.next().unwrap_or("");
            let face = parts.next().unwrap_or("");
            let prefix = parts.next().unwrap_or("");
            let suffix = parts.next().unwrap_or("");
            let priority = parts.next().unwrap_or("");
            let style = parts.next().unwrap_or("");
            let field = match kind {
                "align-right" => MlField::AlignRight,
                "field" => match payload {
                    "modified" => MlField::Modified,
                    "buffer-name" => MlField::BufferName,
                    "modes" => MlField::Modes,
                    "evil-mode" => MlField::EvilMode,
                    "lsp" => MlField::Lsp,
                    "diagnostics" => MlField::Diagnostics,
                    "grid" => MlField::Grid,
                    "grid-cell" => MlField::GridCell,
                    "grid-filter" => MlField::GridFilter,
                    "shell-env" => MlField::ShellEnv,
                    other => MlField::Literal(format!("?{other}")),
                },
                "slot" => MlField::Slot(payload.to_string()),
                _ => MlField::Literal(payload.to_string()),
            };
            let mut seg = MlSeg::new(field, (!face.is_empty()).then_some(face), prefix, suffix);
            seg.priority = MlPriority::parse(priority);
            seg.style = MlStyle::parse(style);
            seg
        })
        .collect()
}

/// A single rendered `(text, optional_face)` span in the classic bottom mode line.
pub type ModeLineSpan = (SharedString, Option<SharedString>);

impl Editor {
    /// Resolve one segment into a classic bottom-bar `(text, face)` span.
    fn resolve_bottom_segment(&self, id: usize, seg: &MlSeg) -> Option<ModeLineSpan> {
        let doc = self.pane_doc(id);
        let is_selected = id == self.selected_pane;
        let mut dynamic_face: Option<SharedString> = None;
        let value = match &seg.field {
            MlField::AlignRight => return None,
            MlField::Literal(s) => s.clone(),
            // Emacs's `%%` / `%*` for a read-only buffer.
            MlField::Modified => {
                let modified = if is_selected {
                    self.is_modified()
                } else {
                    doc.modified
                };
                match (doc.read_only, modified) {
                    (true, false) => "%%",
                    (true, true) => "%*",
                    (false, true) => "**",
                    (false, false) => "--",
                }
                .to_string()
            }
            MlField::BufferName => {
                if is_selected {
                    self.buffer_name().to_string()
                } else {
                    doc.name.clone()
                }
            }
            MlField::Modes => {
                // Majors render their name; minors their lighter
                // (fallback: the name).
                let mut modes = doc.modes.names_with_lighters();
                if is_selected {
                    // `:global` minors render after the buffer's own.
                    modes.extend(self.global_minor_lighters());
                    if self.is_narrowed() {
                        modes.push("Narrow".to_string());
                    }
                    if self.overwrite_mode_active() {
                        modes.push("Ovwrt".to_string());
                    }
                } else if doc.narrow.is_some() {
                    modes.push("Narrow".to_string());
                }
                modes.join(" ")
            }
            MlField::EvilMode => {
                if is_selected {
                    if let Some((label, face)) = self.evil_mode_indicator() {
                        dynamic_face = Some(SharedString::from(face));
                        label.to_string()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            }
            MlField::Lsp => {
                if is_selected {
                    self.active_lsp_servers().join(" ")
                } else {
                    String::new()
                }
            }
            MlField::Diagnostics => {
                if is_selected {
                    self.diagnostic_summary().unwrap_or_default()
                } else {
                    String::new()
                }
            }
            MlField::Grid => doc
                .grid
                .as_ref()
                .map(|g| g.summary.clone())
                .unwrap_or_default(),
            MlField::GridCell => doc
                .grid
                .as_ref()
                .map(|g| g.cell_status())
                .unwrap_or_default(),
            MlField::GridFilter => doc
                .grid
                .as_ref()
                .map(|g| g.filter_status())
                .unwrap_or_default(),
            MlField::ShellEnv => self
                .pane_terminal_id(id)
                .and_then(|tid| self.terminals.get(&tid))
                .and_then(|t| t.shell_env_label())
                .unwrap_or("")
                .to_string(),
            MlField::Slot(key) => {
                if is_selected {
                    self.mode_line_slots
                        .get(key)
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
        };
        if value.is_empty() {
            return None;
        }
        let text = format!("{}{value}{}", seg.prefix, seg.suffix);
        Some((text.into(), seg.face.clone().or(dynamic_face)))
    }

    /// Resolve the mode-line format into rendered `(text, face)` spans for the
    /// currently selected pane (flat list, omitting `AlignRight` markers).
    #[cfg(test)]
    pub fn mode_line_segments(&self) -> Vec<ModeLineSpan> {
        self.pane_mode_line_segments(self.selected_pane)
    }

    /// Resolve the mode-line format split into `(left, right)` spans around
    /// `(ml-align-right)` for the bottom status bar.
    pub fn mode_line_segments_aligned(&self) -> (Vec<ModeLineSpan>, Vec<ModeLineSpan>) {
        let id = self.selected_pane;
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut on_right = false;
        for seg in &self.mode_line_format {
            if matches!(seg.field, MlField::AlignRight) {
                on_right = true;
                continue;
            }
            if let Some(span) = self.resolve_bottom_segment(id, seg) {
                if on_right {
                    right.push(span);
                } else {
                    left.push(span);
                }
            }
        }
        (left, right)
    }

    /// Resolve the mode-line format into rendered `(text, face)` spans for
    /// pane `id`, dropping any segment whose value is empty.
    #[cfg(test)]
    pub fn pane_mode_line_segments(&self, id: usize) -> Vec<ModeLineSpan> {
        self.mode_line_format
            .iter()
            .filter_map(|seg| self.resolve_bottom_segment(id, seg))
            .collect()
    }

    /// Write (or, on empty, clear) a named mode-line register.
    pub(super) fn set_mode_line_slot(&mut self, key: String, value: String) {
        if value.is_empty() {
            self.mode_line_slots.remove(&key);
        } else {
            self.mode_line_slots.insert(key, value.into());
        }
    }

    /// Build the Scheme-driven, width-responsive layout for pane `id`'s top
    /// header bar. Walks `self.mode_line_format` in exact Scheme order, splits
    /// left/right at `(ml-align-right)`, and honors per-segment `(ml-priority …)`,
    /// `(ml-style …)`, theme faces, custom slots, and custom literals.
    pub fn pane_header_layout(&self, id: usize, pane_width_px: f32) -> PaneHeaderLayout {
        let tier = HeaderWidthTier::from_width(pane_width_px);
        let doc = self.pane_doc(id);
        let is_selected = id == self.selected_pane;

        let buffer_name: SharedString = if is_selected {
            self.buffer_name().to_string().into()
        } else {
            doc.name.clone().into()
        };

        let mut regular_modes = doc.modes.names_with_lighters();
        if is_selected {
            regular_modes.extend(self.global_minor_lighters());
        }
        let all_modes_str = regular_modes.join(" ");
        let is_narrowed = if is_selected {
            self.is_narrowed()
        } else {
            doc.narrow.is_some()
        };
        let is_overwrite = is_selected && self.overwrite_mode_active();

        let lsp_progress_active = is_selected
            && self
                .mode_line_slots
                .get("lsp-progress")
                .is_some_and(|s| !s.trim().is_empty());

        let raw_lsp_servers = if is_selected {
            let s = self.active_lsp_servers().join(", ");
            (!s.is_empty()).then_some(s)
        } else {
            None
        };
        let raw_shell_env = self
            .pane_terminal_id(id)
            .and_then(|tid| self.terminals.get(&tid))
            .and_then(|t| t.shell_env_label())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Full hover summary so shed metadata stays one hover away in narrow splits.
        let mut summary_parts = Vec::new();
        if let Some(path) = doc.path.as_ref() {
            summary_parts.push(path.display().to_string());
        } else if !buffer_name.is_empty() {
            summary_parts.push(buffer_name.to_string());
        }
        if is_selected {
            if let Some(p) = self
                .mode_line_slots
                .get("project")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                summary_parts.push(p.to_string());
            }
            if let Some(g) = self
                .mode_line_slots
                .get("git")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                summary_parts.push(format!("git:{g}"));
            }
        }
        if !all_modes_str.is_empty() {
            summary_parts.push(all_modes_str.clone());
        }
        if let Some(ref l) = raw_lsp_servers {
            summary_parts.push(format!("LSP: {l}"));
        }
        if let Some(ref env) = raw_shell_env {
            summary_parts.push(env.clone());
        }
        let summary_tooltip = SharedString::from(summary_parts.join(" · "));

        let has_explicit_align = self
            .mode_line_format
            .iter()
            .any(|seg| matches!(seg.field, MlField::AlignRight));

        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut on_right = false;
        let mut very_narrow_right_alerts = 0usize;

        for seg in &self.mode_line_format {
            if matches!(seg.field, MlField::AlignRight) {
                on_right = true;
                continue;
            }
            if seg.is_bottom_glue_literal() {
                continue;
            }

            let target_is_right = if has_explicit_align {
                on_right
            } else {
                !matches!(
                    seg.field,
                    MlField::EvilMode | MlField::Modified | MlField::BufferName
                )
            };
            let target = if target_is_right {
                &mut right
            } else {
                &mut left
            };

            let seg_visible = tier >= seg.effective_priority().min_tier();
            let style = seg.style;

            match &seg.field {
                MlField::AlignRight => {}
                MlField::EvilMode => {
                    if !is_selected || !seg_visible {
                        continue;
                    }
                    let Some((full, medium, short, tooltip, default_face)) = self.evil_mode_badge()
                    else {
                        continue;
                    };
                    let label = match tier {
                        HeaderWidthTier::Wide => full,
                        HeaderWidthTier::Medium => medium,
                        HeaderWidthTier::Narrow | HeaderWidthTier::VeryNarrow => short,
                    };
                    let face = seg
                        .face
                        .clone()
                        .or_else(|| Some(SharedString::from(default_face)));
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Pill,
                        SharedString::from(label),
                        face,
                        Some(SharedString::from(tooltip)),
                        None,
                    ));
                }
                MlField::Modified => {
                    if !seg_visible {
                        continue;
                    }
                    let modified = if is_selected {
                        self.is_modified()
                    } else {
                        doc.modified
                    };
                    let read_only = doc.read_only;
                    if !modified && !read_only {
                        continue;
                    }
                    if style == MlStyle::Auto {
                        target.push(HeaderItemKind::Modified {
                            modified,
                            read_only,
                        });
                    } else {
                        let label = match (read_only, modified) {
                            (true, true) => "RO*",
                            (true, false) => "RO",
                            (false, true) => "●",
                            (false, false) => unreachable!(),
                        };
                        target.push(Self::style_header_item(
                            style,
                            MlStyle::Text,
                            SharedString::from(label),
                            seg.face
                                .clone()
                                .or_else(|| Some(SharedString::from("diagnostic-warning"))),
                            Some(SharedString::from(if modified {
                                "Unsaved changes"
                            } else {
                                "Read-only buffer"
                            })),
                            None,
                        ));
                    }
                }
                MlField::BufferName => {
                    if !seg_visible || buffer_name.is_empty() {
                        continue;
                    }
                    let tip = (!summary_tooltip.is_empty()
                        && (summary_tooltip != buffer_name || tier <= HeaderWidthTier::Narrow))
                        .then(|| summary_tooltip.clone());
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Title,
                        buffer_name.clone(),
                        seg.face.clone(),
                        tip,
                        None,
                    ));
                }
                MlField::Diagnostics => {
                    if !is_selected || !seg_visible {
                        continue;
                    }
                    let Some((errors, warnings)) =
                        self.diagnostic_counts().filter(|(e, w)| *e > 0 || *w > 0)
                    else {
                        continue;
                    };
                    if style == MlStyle::Auto {
                        target.push(HeaderItemKind::Diagnostics { errors, warnings });
                    } else {
                        let summary = format!("E:{errors} W:{warnings}");
                        target.push(Self::style_header_item(
                            style,
                            MlStyle::Text,
                            SharedString::from(summary),
                            seg.face.clone(),
                            None,
                            None,
                        ));
                    }
                }
                MlField::Modes => {
                    // High-signal alert states (`Narrow`, `Ovwrt`) stay visible
                    // in narrow splits (and at most 1 in VeryNarrow).
                    let push_alert = |target: &mut Vec<HeaderItemKind>,
                                      counter: &mut usize,
                                      label: &'static str,
                                      tip: &'static str| {
                        if tier == HeaderWidthTier::VeryNarrow {
                            if *counter >= 1 {
                                return;
                            }
                            *counter += 1;
                        }
                        target.push(HeaderItemKind::Pill {
                            label: SharedString::from(label),
                            face: Some(SharedString::from("diagnostic-warning")),
                            tooltip: Some(SharedString::from(tip)),
                        });
                    };
                    if is_narrowed {
                        push_alert(
                            target,
                            &mut very_narrow_right_alerts,
                            "Narrow",
                            "Buffer is narrowed (C-x n w to widen)",
                        );
                    }
                    if is_overwrite {
                        push_alert(
                            target,
                            &mut very_narrow_right_alerts,
                            "Ovwrt",
                            "Overwrite mode active",
                        );
                    }
                    if seg_visible && !all_modes_str.is_empty() {
                        target.push(Self::style_header_item(
                            style,
                            MlStyle::Muted,
                            SharedString::from(all_modes_str.clone()),
                            seg.face.clone(),
                            Some(SharedString::from(format!("Active modes: {all_modes_str}"))),
                            Some(140.0),
                        ));
                    }
                }
                MlField::Lsp => {
                    if !is_selected || !seg_visible || lsp_progress_active {
                        continue;
                    }
                    let Some(ref servers) = raw_lsp_servers else {
                        continue;
                    };
                    if style == MlStyle::Auto {
                        target.push(HeaderItemKind::LspReady {
                            servers: SharedString::from(servers.clone()),
                        });
                    } else {
                        target.push(Self::style_header_item(
                            style,
                            MlStyle::Muted,
                            SharedString::from(servers.clone()),
                            seg.face.clone(),
                            Some(SharedString::from(format!("LSP ready: {servers}"))),
                            Some(140.0),
                        ));
                    }
                }
                MlField::GridFilter => {
                    let Some(val) = doc
                        .grid
                        .as_ref()
                        .map(|g| g.filter_status())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let allow = if seg_visible {
                        true
                    } else if tier == HeaderWidthTier::VeryNarrow && very_narrow_right_alerts == 0 {
                        very_narrow_right_alerts += 1;
                        true
                    } else {
                        false
                    };
                    if !allow {
                        continue;
                    }
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Pill,
                        SharedString::from(val.clone()),
                        seg.face
                            .clone()
                            .or_else(|| Some(SharedString::from("diagnostic-warning"))),
                        Some(SharedString::from(format!("Active grid filter: {val}"))),
                        Some(140.0),
                    ));
                }
                MlField::GridCell => {
                    if !seg_visible {
                        continue;
                    }
                    let Some(val) = doc
                        .grid
                        .as_ref()
                        .map(|g| g.cell_status())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Muted,
                        SharedString::from(val),
                        seg.face.clone(),
                        None,
                        Some(160.0),
                    ));
                }
                MlField::Grid => {
                    if !seg_visible {
                        continue;
                    }
                    let Some(val) = doc
                        .grid
                        .as_ref()
                        .map(|g| g.summary.clone())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Muted,
                        SharedString::from(val),
                        seg.face.clone(),
                        None,
                        Some(180.0),
                    ));
                }
                MlField::ShellEnv => {
                    if !seg_visible {
                        continue;
                    }
                    let Some(ref env) = raw_shell_env else {
                        continue;
                    };
                    target.push(Self::style_header_item(
                        style,
                        MlStyle::Muted,
                        SharedString::from(env.clone()),
                        seg.face.clone(),
                        Some(SharedString::from(format!("Shell environment: {env}"))),
                        Some(140.0),
                    ));
                }
                MlField::Slot(key) => {
                    if !is_selected {
                        continue;
                    }
                    let Some(val) = self
                        .mode_line_slots
                        .get(key)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let is_alert_slot = key == "dap" || key == "multiplexer-focus";
                    let allow = if seg_visible {
                        true
                    } else if is_alert_slot
                        && seg.priority.is_none()
                        && tier == HeaderWidthTier::VeryNarrow
                        && very_narrow_right_alerts == 0
                    {
                        very_narrow_right_alerts += 1;
                        true
                    } else {
                        false
                    };
                    if !allow {
                        continue;
                    }
                    match key.as_str() {
                        "git" => {
                            let max_w = if tier >= HeaderWidthTier::Wide {
                                210.0
                            } else {
                                125.0
                            };
                            if style == MlStyle::Auto || style == MlStyle::Git {
                                target.push(HeaderItemKind::GitBranch {
                                    branch: SharedString::from(val),
                                    face: seg.face.clone(),
                                    max_width_px: max_w,
                                });
                            } else {
                                target.push(Self::style_header_item(
                                    style,
                                    MlStyle::Muted,
                                    SharedString::from(val.clone()),
                                    seg.face.clone(),
                                    Some(SharedString::from(format!("Git branch: {val}"))),
                                    Some(max_w),
                                ));
                            }
                        }
                        "project" => {
                            target.push(Self::style_header_item(
                                style,
                                MlStyle::Muted,
                                SharedString::from(val),
                                seg.face.clone(),
                                None,
                                Some(110.0),
                            ));
                        }
                        "lsp-progress" => {
                            target.push(Self::style_header_item(
                                style,
                                MlStyle::Muted,
                                SharedString::from(val.clone()),
                                seg.face.clone(),
                                Some(SharedString::from(format!("LSP progress: {val}"))),
                                Some(160.0),
                            ));
                        }
                        "dap" | "multiplexer-focus" => {
                            target.push(Self::style_header_item(
                                style,
                                MlStyle::Pill,
                                SharedString::from(val),
                                seg.face.clone(),
                                None,
                                Some(140.0),
                            ));
                        }
                        _ => {
                            target.push(Self::style_header_item(
                                style,
                                MlStyle::Muted,
                                SharedString::from(val),
                                seg.face.clone(),
                                None,
                                Some(160.0),
                            ));
                        }
                    }
                }
                MlField::Literal(s) => {
                    if !seg_visible {
                        continue;
                    }
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let default_style = if seg.face.is_some() {
                        MlStyle::Text
                    } else {
                        MlStyle::Muted
                    };
                    target.push(Self::style_header_item(
                        style,
                        default_style,
                        SharedString::from(trimmed.to_string()),
                        seg.face.clone(),
                        None,
                        Some(160.0),
                    ));
                }
            }
        }

        PaneHeaderLayout {
            tier,
            is_selected,
            left,
            right,
            summary_tooltip,
        }
    }

    fn style_header_item(
        requested: MlStyle,
        default_style: MlStyle,
        text: SharedString,
        face: Option<SharedString>,
        tooltip: Option<SharedString>,
        max_width_px: Option<f32>,
    ) -> HeaderItemKind {
        let effective = if requested == MlStyle::Auto {
            default_style
        } else {
            requested
        };
        match effective {
            MlStyle::Pill => HeaderItemKind::Pill {
                label: text,
                face,
                tooltip,
            },
            MlStyle::Title => HeaderItemKind::Title {
                text,
                face,
                tooltip,
            },
            MlStyle::Git => HeaderItemKind::GitBranch {
                branch: text,
                face,
                max_width_px: max_width_px.unwrap_or(160.0),
            },
            MlStyle::Text => HeaderItemKind::Text {
                text,
                face,
                max_width_px,
                tooltip,
                muted: false,
            },
            MlStyle::Auto | MlStyle::Muted => HeaderItemKind::Text {
                text,
                face,
                max_width_px,
                tooltip,
                muted: true,
            },
        }
    }
}

/// Responsive width breakpoints for the top per-pane header bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeaderWidthTier {
    /// `< 300px`: only `'always` items + at most one urgent alert.
    VeryNarrow,
    /// `300..460px`: adds `'high` items (diagnostics, alerts).
    Narrow,
    /// `460..680px`: adds `'medium` items (git branch, modes, LSP progress, custom slots).
    Medium,
    /// `>= 680px`: adds `'low` items (project, shell env, grid summary, idle LSP).
    Wide,
}

impl HeaderWidthTier {
    pub fn from_width(width_px: f32) -> Self {
        if width_px < 300.0 {
            Self::VeryNarrow
        } else if width_px < 460.0 {
            Self::Narrow
        } else if width_px < 680.0 {
            Self::Medium
        } else {
            Self::Wide
        }
    }
}

/// One resolved visual element in the top pane header, ordered exactly as
/// declared in Scheme's `*mode-line-format*`.
#[derive(Clone, Debug, PartialEq)]
pub enum HeaderItemKind {
    Pill {
        label: SharedString,
        face: Option<SharedString>,
        tooltip: Option<SharedString>,
    },
    Title {
        text: SharedString,
        face: Option<SharedString>,
        tooltip: Option<SharedString>,
    },
    Modified {
        modified: bool,
        read_only: bool,
    },
    Diagnostics {
        errors: usize,
        warnings: usize,
    },
    GitBranch {
        branch: SharedString,
        face: Option<SharedString>,
        max_width_px: f32,
    },
    LspReady {
        servers: SharedString,
    },
    Text {
        text: SharedString,
        face: Option<SharedString>,
        max_width_px: Option<f32>,
        tooltip: Option<SharedString>,
        muted: bool,
    },
}

/// Ordered, width-responsive left/right layout for a pane's top header bar.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneHeaderLayout {
    pub tier: HeaderWidthTier,
    pub is_selected: bool,
    pub left: Vec<HeaderItemKind>,
    pub right: Vec<HeaderItemKind>,
    pub summary_tooltip: SharedString,
}

#[cfg(test)]
mod tests {
    use super::{
        HeaderItemKind, HeaderWidthTier, MlField, MlPriority, MlStyle, default_mode_line_format,
        parse_mode_line_format,
    };

    #[test]
    fn mode_line_format_parses_literals_fields_slots_align_priority_and_style() {
        // A bare string with no tab is an inert literal, default face.
        let segs = parse_mode_line_format(vec!["  (".into()]);
        assert_eq!(segs.len(), 1);
        assert!(matches!(&segs[0].field, MlField::Literal(s) if s == "  ("));
        assert!(segs[0].face.is_none());
        assert_eq!(segs[0].priority, None);
        assert_eq!(segs[0].style, MlStyle::Auto);

        // Legacy 5-part token without priority/style still parses cleanly.
        let segs = parse_mode_line_format(vec!["field\tlsp\tdim\t  lsp \t!".into()]);
        assert!(matches!(segs[0].field, MlField::Lsp));
        assert_eq!(segs[0].face.as_ref().map(|f| f.as_ref()), Some("dim"));
        assert_eq!(segs[0].prefix, "  lsp ");
        assert_eq!(segs[0].suffix, "!");
        assert_eq!(segs[0].priority, None);
        assert_eq!(segs[0].style, MlStyle::Auto);

        // 7-part token with explicit priority and style.
        let segs = parse_mode_line_format(vec![
            "slot\tagent\tevil-insert\t  \t\thigh\tpill".into(),
            "align-right\t\t\t\t\t\t".into(),
        ]);
        assert!(matches!(&segs[0].field, MlField::Slot(k) if k == "agent"));
        assert_eq!(segs[0].priority, Some(MlPriority::High));
        assert_eq!(segs[0].style, MlStyle::Pill);
        assert!(matches!(segs[1].field, MlField::AlignRight));

        // An unknown field name surfaces as a visible marker, not silence.
        let segs = parse_mode_line_format(vec!["field\tbogus\t\t\t".into()]);
        assert!(matches!(&segs[0].field, MlField::Literal(s) if s == "?bogus"));
    }

    #[test]
    fn default_mode_line_format_is_the_known_layout() {
        let segs = default_mode_line_format();
        // Leads with optional modal tag (`<N>`/`<I>`/…), then modified marker,
        // buffer name, right-align split, and metadata fields.
        assert!(matches!(segs[0].field, MlField::EvilMode));
        assert_eq!(segs[0].suffix, "  ");
        assert!(matches!(segs[1].field, MlField::Modified));
        assert!(segs.iter().any(|s| matches!(s.field, MlField::AlignRight)));
        let git = segs
            .iter()
            .find(|s| matches!(&s.field, MlField::Slot(k) if k == "git"))
            .expect("git slot present");
        assert_eq!(git.face.as_ref().map(|f| f.as_ref()), Some("magit-branch"));
        assert_eq!(git.prefix, "  git:");
    }

    #[test]
    fn header_width_tiers_classify_split_breakpoints() {
        assert_eq!(
            HeaderWidthTier::from_width(220.0),
            HeaderWidthTier::VeryNarrow
        );
        assert_eq!(
            HeaderWidthTier::from_width(299.9),
            HeaderWidthTier::VeryNarrow
        );
        assert_eq!(HeaderWidthTier::from_width(300.0), HeaderWidthTier::Narrow);
        assert_eq!(HeaderWidthTier::from_width(459.9), HeaderWidthTier::Narrow);
        assert_eq!(HeaderWidthTier::from_width(460.0), HeaderWidthTier::Medium);
        assert_eq!(HeaderWidthTier::from_width(679.9), HeaderWidthTier::Medium);
        assert_eq!(HeaderWidthTier::from_width(680.0), HeaderWidthTier::Wide);
        assert_eq!(HeaderWidthTier::from_width(1200.0), HeaderWidthTier::Wide);
    }

    #[gpui::test]
    fn pane_header_layout_sheds_metadata_by_width_and_preserves_tooltip(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::{Editor, make_document};

        crate::editor::test_context(cx);
        let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));

        let pane_id = ed.update(vcx, |e, cx| {
            e.switch_to_doc(make_document("modeline.rs".into(), None, "fn main() {}\n"));
            e.active.modified = true;
            e.active.read_only = true;
            e.active.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new("rust"));
            e.evil_enable(cx);
            e.set_mode_line_slot("project".into(), "macros".into());
            e.set_mode_line_slot("git".into(), "feature/responsive-header".into());
            e.set_mode_line_slot("agent".into(), "claude".into());
            e.mode_line_format.push(super::MlSeg::new(
                MlField::Slot("agent".into()),
                None,
                "  ",
                "",
            ));
            e.selected_pane
        });

        ed.read_with(vcx, |e, _| {
            let wide = e.pane_header_layout(pane_id, 900.0);
            assert_eq!(wide.tier, HeaderWidthTier::Wide);
            assert!(matches!(
                &wide.left[0],
                HeaderItemKind::Pill { label, .. } if label.as_ref() == "NORMAL"
            ));
            assert!(matches!(
                &wide.left[1],
                HeaderItemKind::Modified {
                    modified: true,
                    read_only: true
                }
            ));
            assert!(matches!(
                &wide.left[2],
                HeaderItemKind::Title { text, .. } if text.as_ref() == "modeline.rs"
            ));
            assert!(
                wide.right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::Text { text, .. } if text.as_ref() == "macros"))
            );
            assert!(
                wide.right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::GitBranch { branch, .. } if branch.as_ref() == "feature/responsive-header"))
            );
            assert!(
                wide.right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::Text { text, .. } if text.as_ref() == "rust"))
            );
            assert!(
                wide.right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::Text { text, .. } if text.as_ref() == "claude"))
            );

            let medium = e.pane_header_layout(pane_id, 520.0);
            assert_eq!(medium.tier, HeaderWidthTier::Medium);
            assert!(matches!(
                &medium.left[0],
                HeaderItemKind::Pill { label, .. } if label.as_ref() == "NOR"
            ));
            assert!(
                !medium
                    .right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::Text { text, .. } if text.as_ref() == "macros"))
            );
            assert!(
                medium
                    .right
                    .iter()
                    .any(|i| matches!(i, HeaderItemKind::GitBranch { .. }))
            );

            let narrow = e.pane_header_layout(pane_id, 360.0);
            assert_eq!(narrow.tier, HeaderWidthTier::Narrow);
            assert!(matches!(
                &narrow.left[0],
                HeaderItemKind::Pill { label, .. } if label.as_ref() == "N"
            ));
            assert!(narrow.right.is_empty());
            assert!(narrow.summary_tooltip.contains("macros"));
            assert!(narrow.summary_tooltip.contains("feature/responsive-header"));
            assert!(narrow.summary_tooltip.contains("rust"));
        });
    }

    #[gpui::test]
    fn scheme_customizes_top_header_alignment_order_priority_and_style(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::make_document;
        use crate::editor::test_harness::{KeyStyle, headless_editor};

        let ed = headless_editor(cx, KeyStyle::Emacs, "fn main() {}\n");

        let pane_id = ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("app.rs".into(), None, "fn main() {}\n"));
            e.set_mode_line_slot("git".into(), "main".into());
            e.set_mode_line_slot("env".into(), "PROD".into());
            e.status = gpui::SharedString::default();
            e.run_script_blocking(
                r#"(begin
                     (set-mode-line-format
                       (list (ml-field 'buffer-name)
                             (ml-priority 'always (ml-style 'pill (ml-slot* "env" "diagnostic-error" " " "")))
                             (ml-align-right)
                             (ml-priority 'high (ml-text* "LIVE" "evil-insert"))
                             (ml-slot* "git" "magit-branch" "  git:" "")))
                     (mode-line-add-left-segment (ml-priority 'always (ml-text* "LEFT" "keyword"))))"#,
                cx,
            );
            assert!(
                e.status.is_empty(),
                "Scheme customization script failed: {}",
                e.status
            );
            e.selected_pane
        });

        ed.read_with(cx, |e, _| {
            // Even in Narrow (360px), `'always` items on the left and `'high`
            // literal on the right stay visible in exact Scheme order, while
            // default-Medium `git` sheds.
            let narrow = e.pane_header_layout(pane_id, 360.0);
            assert_eq!(narrow.left.len(), 3);
            assert!(matches!(
                &narrow.left[0],
                HeaderItemKind::Title { text, .. } if text.as_ref() == "app.rs"
            ));
            assert!(matches!(
                &narrow.left[1],
                HeaderItemKind::Pill { label, face, .. }
                    if label.as_ref() == "PROD" && face.as_deref() == Some("diagnostic-error")
            ));
            assert!(matches!(
                &narrow.left[2],
                HeaderItemKind::Text { text, face, muted: false, .. }
                    if text.as_ref() == "LEFT" && face.as_deref() == Some("keyword")
            ));
            assert_eq!(narrow.right.len(), 1);
            assert!(matches!(
                &narrow.right[0],
                HeaderItemKind::Text { text, face, .. }
                    if text.as_ref() == "LIVE" && face.as_deref() == Some("evil-insert")
            ));

            // At Medium (520px), `git` appears after `LIVE` on the right.
            let medium = e.pane_header_layout(pane_id, 520.0);
            assert_eq!(medium.right.len(), 2);
            assert!(matches!(
                &medium.right[1],
                HeaderItemKind::GitBranch { branch, .. } if branch.as_ref() == "main"
            ));

            // Bottom mode line also respects `(ml-align-right)`.
            let (bot_left, bot_right) = e.mode_line_segments_aligned();
            let left_str: String = bot_left.iter().map(|(s, _)| s.as_str()).collect();
            let right_str: String = bot_right.iter().map(|(s, _)| s.as_str()).collect();
            assert!(
                left_str.contains("app.rs")
                    && left_str.contains("PROD")
                    && left_str.contains("LEFT")
            );
            assert!(right_str.contains("LIVE") && right_str.contains("git:main"));
        });
    }
}
