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
    /// Monochrome SVG icon for the buffer's file type, special buffer kind, or
    /// running terminal CLI tool (`assets/icons/filetypes/` or `assets/icons/cli/`).
    Icon,
    /// Compact buffer state indicator emitted only when non-clean: `•` when
    /// modified, and a small monochrome lock icon when a writable-class buffer
    /// is read-only. Emits nothing for clean writable buffers.
    Status,
    /// Legacy Emacs indicator: `**` when the buffer is modified, `--` when saved;
    /// `%%` (`%*` if modified) while it's read-only. Kept available for custom
    /// `*mode-line-format*` configs that prefer the classic marker.
    Modified,
    /// The active buffer's name.
    BufferName,
    /// The active mode names, space-joined, then `Narrow` while the buffer
    /// is narrowed (as Emacs shows it).
    Modes,
    /// The evil (modal) state name — "Normal"/"Insert"/…, "" when evil is off.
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

/// One resolved mode-line span ready for painting in a buffer header or status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MlSpan {
    /// Styled text span.
    Text {
        text: SharedString,
        face: Option<SharedString>,
    },
    /// Bundled monochrome SVG icon (`"icons/..."`), tinted with `face` (or the
    /// default mode-line foreground). `trailing_gap` adds spacing after a
    /// leading buffer icon; compact inline icons (like read-only lock) set it false.
    Icon {
        path: SharedString,
        face: Option<SharedString>,
        leading: bool,
    },
}

/// The built-in mode-line layout, used before `scheme/modeline.scm` installs its
/// own (and whenever no config does). Mirrors that file's default so behavior is
/// identical with or without Scheme: `[icon] name [status] (modes) [project] git:branch lsp … E:n W:n`.
pub(super) fn default_mode_line_format() -> Vec<MlSeg> {
    use MlField::*;
    vec![
        MlSeg::new(Icon, None, "", ""),
        MlSeg::new(BufferName, None, "", ""),
        MlSeg::new(Status, None, "", ""),
        MlSeg::new(Literal("  (".into()), None, "", ""),
        MlSeg::new(Modes, None, "", ""),
        MlSeg::new(Literal(")".into()), None, "", ""),
        MlSeg::new(Slot("project".into()), None, "  [", "]"),
        MlSeg::new(Slot("git".into()), Some("magit-branch"), "  git:", ""),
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
                    "icon" => MlField::Icon,
                    "status" => MlField::Status,
                    "modified" => MlField::Modified,
                    "buffer-name" => MlField::BufferName,
                    "modes" => MlField::Modes,
                    "evil-mode" => MlField::EvilMode,
                    "lsp" => MlField::Lsp,
                    "diagnostics" => MlField::Diagnostics,
                    "grid" => MlField::Grid,
                    "grid-cell" => MlField::GridCell,
                    "grid-filter" => MlField::GridFilter,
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
    /// Resolve the mode-line format into rendered [`MlSpan`] items (icons and
    /// text spans) for the currently selected pane.
    pub fn mode_line_spans(&self) -> Vec<MlSpan> {
        self.pane_mode_line_spans(self.selected_pane)
    }

    /// Resolve the mode-line format into rendered `(text, face)` spans for the
    /// currently selected pane (text spans only; used by tests that inspect
    /// text fields while renderers use [`Self::mode_line_spans`]).
    #[cfg(test)]
    pub fn mode_line_segments(&self) -> Vec<(SharedString, Option<SharedString>)> {
        self.pane_mode_line_segments(self.selected_pane)
    }

    /// Resolve the mode-line format into text-only `(text, face)` spans for
    /// pane `id`.
    #[cfg(test)]
    pub fn pane_mode_line_segments(&self, id: usize) -> Vec<(SharedString, Option<SharedString>)> {
        self.pane_mode_line_spans(id)
            .into_iter()
            .filter_map(|span| match span {
                MlSpan::Text { text, face } => Some((text, face)),
                MlSpan::Icon { .. } => None,
            })
            .collect()
    }

    /// Resolve the mode-line format into rendered [`MlSpan`] items for pane
    /// `id`, dropping any segment whose value is empty (so optional fields and
    /// their separators vanish when there's nothing to show). Per-buffer fields
    /// (`icon`, `status`, `modified`, `buffer-name`, `modes`, `grid*`) reflect
    /// pane `id`'s own document; global/active-only fields (`evil-mode`, `lsp`,
    /// `diagnostics`, Scheme slots) render on the selected pane so unfocused
    /// splits don't display another buffer's git branch or diagnostics.
    pub fn pane_mode_line_spans(&self, id: usize) -> Vec<MlSpan> {
        let doc = self.pane_doc(id);
        let is_selected = id == self.selected_pane;
        let term_id = self.pane_terminal_id(id);
        let local_term = term_id.and_then(|tid| self.terminals.get(&tid));
        let remote_term = term_id.and_then(|tid| {
            if local_term.is_some() {
                None
            } else {
                self.multiplexer_clients.remote_terminals.get(&tid)
            }
        });
        let is_terminal = local_term.is_some() || remote_term.is_some();

        let mut out = Vec::with_capacity(self.mode_line_format.len());
        for seg in &self.mode_line_format {
            match &seg.field {
                MlField::Icon => {
                    let terminal_ctx = if let Some(t) = local_term {
                        Some(crate::icons::TerminalIconContext {
                            title: &t.title,
                            foreground_args: &t.foreground_args,
                            launched_program: t.launched_program.as_deref(),
                        })
                    } else {
                        remote_term.map(|rt| crate::icons::TerminalIconContext {
                            title: &rt.title,
                            foreground_args: &[],
                            launched_program: None,
                        })
                    };
                    let buf_name = if is_selected {
                        self.buffer_name()
                    } else {
                        doc.name.as_str()
                    };
                    let icon_path =
                        crate::icons::buffer_icon_path(crate::icons::BufferIconContext {
                            name: buf_name,
                            path: doc.path.as_deref(),
                            major_mode: doc.modes.major(),
                            is_grid: doc.grid.is_some(),
                            is_hex: doc.hex.is_some(),
                            terminal: terminal_ctx,
                        });
                    out.push(MlSpan::Icon {
                        path: SharedString::from(icon_path),
                        face: seg.face.clone(),
                        leading: true,
                    });
                }
                MlField::Status => {
                    let modified = if is_selected {
                        self.is_modified()
                    } else {
                        doc.modified
                    };
                    if modified {
                        out.push(MlSpan::Text {
                            text: SharedString::from(" •"),
                            face: seg.face.clone(),
                        });
                    }
                    // Show a subtle lock icon only on read-only file/editable
                    // buffers, not terminals or inherently read-only special views.
                    if doc.read_only && doc.special.is_none() && !is_terminal {
                        out.push(MlSpan::Icon {
                            path: SharedString::from("icons/lock.svg"),
                            face: seg.face.clone(),
                            leading: false,
                        });
                    }
                }
                _ => {
                    let value = match &seg.field {
                        MlField::Icon | MlField::Status => unreachable!(),
                        MlField::Literal(s) => s.clone(),
                        // Legacy Emacs `%%` / `%*` / `**` / `--` marker.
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
                                self.evil_mode_name().unwrap_or("").to_string()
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
                    if !value.is_empty() {
                        let text = format!("{}{value}{}", seg.prefix, seg.suffix);
                        out.push(MlSpan::Text {
                            text: text.into(),
                            face: seg.face.clone(),
                        });
                    }
                }
            }
        }
        out
    }

    /// Write (or, on empty, clear) a named mode-line register.
    pub(super) fn set_mode_line_slot(&mut self, key: String, value: String) {
        if value.is_empty() {
            self.mode_line_slots.remove(&key);
        } else {
            self.mode_line_slots.insert(key, value.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MlField, default_mode_line_format, parse_mode_line_format};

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
        // Leads with the monochrome filetype/CLI icon, buffer name, and compact
        // status indicator, and ends with diagnostics and grid fields.
        assert!(matches!(segs.first().unwrap().field, MlField::Icon));
        assert!(matches!(segs[1].field, MlField::BufferName));
        assert!(matches!(segs[2].field, MlField::Status));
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
}
