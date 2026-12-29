//! The mode line (status bar) for [`Editor`]: the Emacs `mode-line-format`
//! analogue. Scheme (scheme/modeline.scm) defines an ordered segment list; the
//! live fields are resolved from current editor state per frame in Rust,
//! because the renderer can't call Scheme per frame.

use gpui::SharedString;

use super::*;

/// One field of a mode-line segment — either inert text or a live value the
/// renderer pulls from current editor state every frame (the threading forbids
/// calling Scheme per frame, so volatile values like the modified marker and the
/// mode stack are resolved here, in Rust, not pushed from Scheme).
#[derive(Clone)]
pub enum MlField {
    /// Inert text (separators, parens, labels Scheme bakes into the format).
    Literal(String),
    /// `**` when the buffer is modified, `--` when saved; `%%` (`%*` if
    /// modified) while it's read-only.
    Modified,
    /// The active buffer's name.
    BufferName,
    /// The active mode names, space-joined, then `Narrow` while the buffer
    /// is narrowed (as Emacs shows it).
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

/// One mode-line segment: a [`MlField`] plus optional styling. `prefix`/`suffix`
/// wrap the resolved value and are emitted ONLY when the value is non-empty, so
/// an absent optional field takes its separators with it. `face` names a theme
/// face for the whole span, or `None` for the default mode-line color.
#[derive(Clone)]
pub struct MlSeg {
    pub field: MlField,
    pub face: Option<SharedString>,
    pub prefix: String,
    pub suffix: String,
}

impl MlSeg {
    pub(super) fn new(field: MlField, face: Option<&str>, prefix: &str, suffix: &str) -> Self {
        MlSeg {
            field,
            face: face.map(|f| SharedString::from(f.to_string())),
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
        }
    }
}

/// The built-in mode-line layout, used before `scheme/modeline.scm` installs its
/// own (and whenever no config does). Mirrors that file's default so behavior is
/// identical with or without Scheme: `[<N>  ]--  name  (modes)  [project]  git:branch  lsp …  E:n W:n`.
pub(super) fn default_mode_line_format() -> Vec<MlSeg> {
    use MlField::*;
    vec![
        MlSeg::new(EvilMode, None, "", "  "),
        MlSeg::new(Modified, None, "", ""),
        MlSeg::new(Literal("  ".into()), None, "", ""),
        MlSeg::new(BufferName, None, "", ""),
        MlSeg::new(Literal("  (".into()), None, "", ""),
        MlSeg::new(Modes, None, "", ""),
        MlSeg::new(Literal(")".into()), None, "", ""),
        MlSeg::new(Slot("project".into()), None, "  [", "]"),
        MlSeg::new(Slot("git".into()), Some("magit-branch"), "  git:", ""),
        MlSeg::new(ShellEnv, Some("magit-label-new"), "  [", "]"),
        MlSeg::new(Lsp, None, "  lsp ", ""),
        MlSeg::new(Slot("lsp-progress".into()), None, "  [", "]"),
        MlSeg::new(Diagnostics, None, "  ", ""),
        MlSeg::new(GridCell, None, "  ", ""),
        MlSeg::new(GridFilter, Some("warning"), "  [", "]"),
        MlSeg::new(Grid, None, "  ", ""),
    ]
}

/// Parse the `set-mode-line-format` payload into renderable segments. Each token
/// is either a bare string (a literal with the default face) or a tab-joined
/// `kind\tpayload\tface\tprefix\tsuffix` produced by modeline.scm's `ml-*`
/// helpers. An unknown `field` name renders as a visible `?name` marker so a
/// typo in config is obvious rather than silent.
pub(super) fn parse_mode_line_format(tokens: Vec<String>) -> Vec<MlSeg> {
    tokens
        .into_iter()
        .map(|token| {
            if !token.contains('\t') {
                return MlSeg::new(MlField::Literal(token), None, "", "");
            }
            let mut parts = token.splitn(5, '\t');
            let kind = parts.next().unwrap_or("");
            let payload = parts.next().unwrap_or("");
            let face = parts.next().unwrap_or("");
            let prefix = parts.next().unwrap_or("");
            let suffix = parts.next().unwrap_or("");
            let field = match kind {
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
            MlSeg::new(field, (!face.is_empty()).then_some(face), prefix, suffix)
        })
        .collect()
}

impl Editor {
    /// Resolve the mode-line format into rendered `(text, face)` spans for the
    /// currently selected pane.
    pub fn mode_line_segments(&self) -> Vec<(SharedString, Option<SharedString>)> {
        self.pane_mode_line_segments(self.selected_pane)
    }

    /// Resolve the mode-line format into rendered `(text, face)` spans for
    /// pane `id`, dropping any segment whose value is empty (so optional fields
    /// and their separators vanish when there's nothing to show). Per-buffer
    /// fields (`modified`, `buffer-name`, `modes`, `grid*`) reflect pane `id`'s
    /// own document; global/active-only fields (`evil-mode`, `lsp`,
    /// `diagnostics`, Scheme slots) render on the selected pane so unfocused
    /// splits don't display another buffer's git branch or diagnostics.
    pub fn pane_mode_line_segments(&self, id: usize) -> Vec<(SharedString, Option<SharedString>)> {
        let doc = self.pane_doc(id);
        let is_selected = id == self.selected_pane;
        self.mode_line_format
            .iter()
            .filter_map(|seg| {
                let mut dynamic_face: Option<SharedString> = None;
                let value = match &seg.field {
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
            })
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

    /// Build the structured, width-responsive data model for pane `id`'s top
    /// header bar. Honors which fields/slots are enabled in
    /// `self.mode_line_format` (including any custom slots added via
    /// `(mode-line-add-segment ...)`), while stripping classic ASCII chrome
    /// (`--`, `(…)`, `[…]`, `git:`) and progressively shedding lower-priority
    /// metadata as a split pane narrows.
    pub fn pane_header_data(&self, id: usize, pane_width_px: f32) -> PaneHeaderData {
        let tier = HeaderWidthTier::from_width(pane_width_px);
        let doc = self.pane_doc(id);
        let is_selected = id == self.selected_pane;

        let has_field = |pred: &dyn Fn(&MlField) -> bool| {
            self.mode_line_format.iter().any(|seg| pred(&seg.field))
        };
        let has_slot = |name: &str| {
            self.mode_line_format
                .iter()
                .any(|seg| matches!(&seg.field, MlField::Slot(k) if k == name))
        };

        let show_evil = has_field(&|f| matches!(f, MlField::EvilMode));
        let show_modified = has_field(&|f| matches!(f, MlField::Modified));
        let show_buffer_name = has_field(&|f| matches!(f, MlField::BufferName));
        let show_modes = has_field(&|f| matches!(f, MlField::Modes));
        let show_lsp = has_field(&|f| matches!(f, MlField::Lsp));
        let show_diagnostics = has_field(&|f| matches!(f, MlField::Diagnostics));
        let show_grid = has_field(&|f| matches!(f, MlField::Grid));
        let show_grid_cell = has_field(&|f| matches!(f, MlField::GridCell));
        let show_grid_filter = has_field(&|f| matches!(f, MlField::GridFilter));
        let show_shell_env = has_field(&|f| matches!(f, MlField::ShellEnv));

        let modal = if is_selected && show_evil {
            self.evil_mode_badge()
                .map(|(full, medium, short, tooltip, face)| {
                    let label = match tier {
                        HeaderWidthTier::Wide => full,
                        HeaderWidthTier::Medium => medium,
                        HeaderWidthTier::Narrow | HeaderWidthTier::VeryNarrow => short,
                    };
                    ModalBadge {
                        label: SharedString::from(label),
                        tooltip: SharedString::from(tooltip),
                        face: SharedString::from(face),
                    }
                })
        } else {
            None
        };

        let buffer_name: SharedString = if show_buffer_name {
            if is_selected {
                self.buffer_name().to_string().into()
            } else {
                doc.name.clone().into()
            }
        } else {
            SharedString::default()
        };

        let modified = show_modified
            && if is_selected {
                self.is_modified()
            } else {
                doc.modified
            };
        let read_only = show_modified && doc.read_only;

        // Split regular modes from high-signal warning states (`Narrow`, `Ovwrt`).
        let mut regular_modes = Vec::new();
        let mut alert_chips = Vec::new();
        if show_modes {
            regular_modes = doc.modes.names_with_lighters();
            if is_selected {
                regular_modes.extend(self.global_minor_lighters());
            }
            let narrowed = if is_selected {
                self.is_narrowed()
            } else {
                doc.narrow.is_some()
            };
            if narrowed {
                alert_chips.push(HeaderChip {
                    text: SharedString::from("Narrow"),
                    face: Some(SharedString::from("diagnostic-warning")),
                    tooltip: Some(SharedString::from("Buffer is narrowed (C-x n w to widen)")),
                });
            }
            if is_selected && self.overwrite_mode_active() {
                alert_chips.push(HeaderChip {
                    text: SharedString::from("Ovwrt"),
                    face: Some(SharedString::from("diagnostic-warning")),
                    tooltip: Some(SharedString::from("Overwrite mode active")),
                });
            }
        }
        let all_modes_str = regular_modes.join(" ");

        // Global/active-pane metadata values (collected before tier filtering
        // so the hover summary tooltip always retains full context even when
        // a split pane is narrow).
        let slot_val = |key: &str| -> Option<String> {
            if !is_selected || !has_slot(key) {
                return None;
            }
            self.mode_line_slots
                .get(key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let raw_project = slot_val("project");
        let raw_git = slot_val("git");
        let raw_lsp_progress = slot_val("lsp-progress");
        let raw_mux_focus = slot_val("multiplexer-focus");

        let raw_lsp_servers = if is_selected && show_lsp {
            let s = self.active_lsp_servers().join(", ");
            (!s.is_empty()).then_some(s)
        } else {
            None
        };

        let raw_diagnostics = if is_selected && show_diagnostics {
            self.diagnostic_counts()
                .filter(|(errors, warnings)| *errors > 0 || *warnings > 0)
        } else {
            None
        };

        let raw_shell_env = if show_shell_env {
            self.pane_terminal_id(id)
                .and_then(|tid| self.terminals.get(&tid))
                .and_then(|t| t.shell_env_label())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let raw_grid_filter = if show_grid_filter {
            doc.grid
                .as_ref()
                .map(|g| g.filter_status())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let raw_grid_cell = if show_grid_cell {
            doc.grid
                .as_ref()
                .map(|g| g.cell_status())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let raw_grid_summary = if show_grid {
            doc.grid
                .as_ref()
                .map(|g| g.summary.clone())
                .filter(|s| !s.is_empty())
        } else {
            None
        };

        if let Some(ref f) = raw_grid_filter {
            alert_chips.push(HeaderChip {
                text: SharedString::from(f.clone()),
                face: Some(SharedString::from("diagnostic-warning")),
                tooltip: Some(SharedString::from(format!("Active grid filter: {f}"))),
            });
        }
        if let Some(ref m) = raw_mux_focus {
            alert_chips.push(HeaderChip {
                text: SharedString::from(m.clone()),
                face: Some(SharedString::from("magit-label-new")),
                tooltip: None,
            });
        }

        // Collect custom Scheme slots added via `mode-line-add-segment`
        // (e.g. `dap` from `ui-dap.scm` or user plugins like `agent`).
        let mut custom_chips = Vec::new();
        if is_selected {
            for seg in &self.mode_line_format {
                let MlField::Slot(key) = &seg.field else {
                    continue;
                };
                if matches!(
                    key.as_str(),
                    "project" | "git" | "lsp-progress" | "multiplexer-focus"
                ) {
                    continue;
                }
                let Some(val) = self.mode_line_slots.get(key) else {
                    continue;
                };
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let chip = HeaderChip {
                    text: SharedString::from(trimmed.to_string()),
                    face: seg.face.clone(),
                    tooltip: None,
                };
                if key == "dap" {
                    alert_chips.push(chip);
                } else {
                    custom_chips.push(chip);
                }
            }
        }

        // Apply responsive width tier shedding.
        let diagnostics = if tier >= HeaderWidthTier::Narrow {
            raw_diagnostics
        } else {
            None
        };

        if tier == HeaderWidthTier::VeryNarrow {
            // Keep only the single highest-priority alert if one exists.
            alert_chips.truncate(1);
        }

        let mut context_chips = Vec::new();
        if tier >= HeaderWidthTier::Medium {
            if let Some(ref p) = raw_lsp_progress {
                context_chips.push(HeaderChip {
                    text: SharedString::from(p.clone()),
                    face: None,
                    tooltip: Some(SharedString::from(format!("LSP progress: {p}"))),
                });
            }
            if let Some(ref c) = raw_grid_cell {
                context_chips.push(HeaderChip {
                    text: SharedString::from(c.clone()),
                    face: None,
                    tooltip: None,
                });
            }
            context_chips.extend(custom_chips);
        }
        if tier >= HeaderWidthTier::Wide {
            if let Some(ref s) = raw_shell_env {
                context_chips.push(HeaderChip {
                    text: SharedString::from(s.clone()),
                    face: Some(SharedString::from("magit-label-new")),
                    tooltip: Some(SharedString::from(format!("Shell environment: {s}"))),
                });
            }
            if let Some(ref g) = raw_grid_summary {
                context_chips.push(HeaderChip {
                    text: SharedString::from(g.clone()),
                    face: None,
                    tooltip: None,
                });
            }
        }

        let project = if tier >= HeaderWidthTier::Wide {
            raw_project.clone().map(SharedString::from)
        } else {
            None
        };
        let git_branch = if tier >= HeaderWidthTier::Medium {
            raw_git.clone().map(SharedString::from)
        } else {
            None
        };
        let modes = if tier >= HeaderWidthTier::Medium && !all_modes_str.is_empty() {
            Some(SharedString::from(all_modes_str.clone()))
        } else {
            None
        };
        let lsp_servers = if tier >= HeaderWidthTier::Wide && raw_lsp_progress.is_none() {
            raw_lsp_servers.clone().map(SharedString::from)
        } else {
            None
        };

        // Full hover summary so shed metadata stays one hover away in narrow splits.
        let mut summary_parts = Vec::new();
        if let Some(path) = doc.path.as_ref() {
            summary_parts.push(path.display().to_string());
        } else if !buffer_name.is_empty() {
            summary_parts.push(buffer_name.to_string());
        }
        if let Some(ref p) = raw_project {
            summary_parts.push(p.clone());
        }
        if let Some(ref g) = raw_git {
            summary_parts.push(format!("git:{g}"));
        }
        if !all_modes_str.is_empty() {
            summary_parts.push(all_modes_str);
        }
        if let Some(ref l) = raw_lsp_servers {
            summary_parts.push(format!("LSP: {l}"));
        }
        if let Some(ref env) = raw_shell_env {
            summary_parts.push(env.clone());
        }
        let summary_tooltip = SharedString::from(summary_parts.join(" · "));

        PaneHeaderData {
            tier,
            is_selected,
            modal,
            buffer_name,
            modified,
            read_only,
            diagnostics,
            alert_chips,
            context_chips,
            project,
            git_branch,
            modes,
            lsp_servers,
            summary_tooltip,
        }
    }
}

/// Responsive width breakpoints for the top per-pane header bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeaderWidthTier {
    /// `< 300px`: icon, compact modal badge, truncated title, dirty/RO marker.
    VeryNarrow,
    /// `300..460px`: adds diagnostics and high-signal state alerts.
    Narrow,
    /// `460..680px`: adds git branch (truncated), modes, LSP progress, grid cell.
    Medium,
    /// `>= 680px`: adds full modal badge, project, wider git branch, shell env, idle LSP dot.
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

/// Modal state pill shown in the top pane header when Evil/Helix is enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModalBadge {
    pub label: SharedString,
    pub tooltip: SharedString,
    pub face: SharedString,
}

/// A compact metadata or alert badge rendered on the right side of the header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderChip {
    pub text: SharedString,
    pub face: Option<SharedString>,
    pub tooltip: Option<SharedString>,
}

/// Structured, width-aware view model for a pane's top header bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneHeaderData {
    pub tier: HeaderWidthTier,
    pub is_selected: bool,
    pub modal: Option<ModalBadge>,
    pub buffer_name: SharedString,
    pub modified: bool,
    pub read_only: bool,
    pub diagnostics: Option<(usize, usize)>,
    pub alert_chips: Vec<HeaderChip>,
    pub context_chips: Vec<HeaderChip>,
    pub project: Option<SharedString>,
    pub git_branch: Option<SharedString>,
    pub modes: Option<SharedString>,
    pub lsp_servers: Option<SharedString>,
    pub summary_tooltip: SharedString,
}

#[cfg(test)]
mod tests {
    use super::{HeaderWidthTier, MlField, default_mode_line_format, parse_mode_line_format};

    #[test]
    fn mode_line_format_parses_literals_fields_slots_and_styling() {
        // A bare string with no tab is an inert literal, default face.
        let segs = parse_mode_line_format(vec!["  (".into()]);
        assert_eq!(segs.len(), 1);
        assert!(matches!(&segs[0].field, MlField::Literal(s) if s == "  ("));
        assert!(segs[0].face.is_none());

        // A tab-encoded field with face/prefix/suffix.
        let segs = parse_mode_line_format(vec!["field\tlsp\tdim\t  lsp \t!".into()]);
        assert!(matches!(segs[0].field, MlField::Lsp));
        assert_eq!(segs[0].face.as_ref().map(|f| f.as_ref()), Some("dim"));
        assert_eq!(segs[0].prefix, "  lsp ");
        assert_eq!(segs[0].suffix, "!");

        // Empty face stays None; a slot carries its key.
        let segs = parse_mode_line_format(vec!["slot\tgit\t\t  git:\t".into()]);
        assert!(matches!(&segs[0].field, MlField::Slot(k) if k == "git"));
        assert!(segs[0].face.is_none());
        assert_eq!(segs[0].prefix, "  git:");

        // An unknown field name surfaces as a visible marker, not silence.
        let segs = parse_mode_line_format(vec!["field\tbogus\t\t\t".into()]);
        assert!(matches!(&segs[0].field, MlField::Literal(s) if s == "?bogus"));
    }

    #[test]
    fn default_mode_line_format_is_the_known_layout() {
        let segs = default_mode_line_format();
        // Leads with the optional modal tag (`<N>`/`<I>`/…, omitted in plain
        // Emacs mode) then the modified marker, and ends with diagnostics +
        // grid fields (all empty outside a grid).
        assert!(matches!(segs.first().unwrap().field, MlField::EvilMode));
        assert_eq!(segs.first().unwrap().suffix, "  ");
        assert!(matches!(segs[1].field, MlField::Modified));
        assert!(matches!(segs[segs.len() - 4].field, MlField::Diagnostics));
        assert!(matches!(segs[segs.len() - 3].field, MlField::GridCell));
        assert!(matches!(segs[segs.len() - 2].field, MlField::GridFilter));
        assert!(matches!(segs.last().unwrap().field, MlField::Grid));
        // The git slot is colored with the magit branch face.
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
    fn pane_header_data_sheds_metadata_by_width_and_preserves_tooltip(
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
            let wide = e.pane_header_data(pane_id, 900.0);
            assert_eq!(wide.tier, HeaderWidthTier::Wide);
            assert_eq!(
                wide.modal.as_ref().map(|m| m.label.as_ref()),
                Some("NORMAL")
            );
            assert_eq!(wide.buffer_name.as_ref(), "modeline.rs");
            assert!(wide.modified);
            assert!(wide.read_only);
            assert_eq!(wide.project.as_deref(), Some("macros"));
            assert_eq!(
                wide.git_branch.as_deref(),
                Some("feature/responsive-header")
            );
            assert_eq!(wide.modes.as_deref(), Some("rust"));
            assert!(
                wide.context_chips
                    .iter()
                    .any(|c| c.text.as_ref() == "claude")
            );

            let medium = e.pane_header_data(pane_id, 520.0);
            assert_eq!(medium.tier, HeaderWidthTier::Medium);
            assert_eq!(medium.modal.as_ref().map(|m| m.label.as_ref()), Some("NOR"));
            assert_eq!(medium.project, None);
            assert_eq!(
                medium.git_branch.as_deref(),
                Some("feature/responsive-header")
            );
            assert_eq!(medium.modes.as_deref(), Some("rust"));

            let narrow = e.pane_header_data(pane_id, 360.0);
            assert_eq!(narrow.tier, HeaderWidthTier::Narrow);
            assert_eq!(narrow.modal.as_ref().map(|m| m.label.as_ref()), Some("N"));
            assert_eq!(narrow.project, None);
            assert_eq!(narrow.git_branch, None);
            assert_eq!(narrow.modes, None);
            // Full summary tooltip still retains shed metadata.
            assert!(narrow.summary_tooltip.contains("macros"));
            assert!(narrow.summary_tooltip.contains("feature/responsive-header"));
            assert!(narrow.summary_tooltip.contains("rust"));

            let very_narrow = e.pane_header_data(pane_id, 220.0);
            assert_eq!(very_narrow.tier, HeaderWidthTier::VeryNarrow);
            assert_eq!(
                very_narrow.modal.as_ref().map(|m| m.label.as_ref()),
                Some("N")
            );
            assert_eq!(very_narrow.buffer_name.as_ref(), "modeline.rs");
            assert!(very_narrow.modified);
            assert!(very_narrow.read_only);
        });
    }
}
