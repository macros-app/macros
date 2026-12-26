//! Line-number gutter, fold chevrons, diagnostic dots, and git-gutter bars.

use gpui::{
    Bounds, Corners, Font, HitboxBehavior, Hsla, PaintQuad, Pixels, SharedString, Window, point,
    px, size,
};

use crate::editor::Editor;
use crate::lsp::Severity;
use crate::settings::LineNumbersStyle;
use crate::theme::{Theme, rgb};

use super::{Accum, DIAG_DOT, LineCtx, LineX, plain_run};

/// `diagnostic-hint` (set by every bundled theme), with the previous fixed
/// hexes as fallbacks for themes that don't define them.
#[derive(Clone, Copy)]
pub(super) struct DiagnosticColors {
    error: Hsla,
    warning: Hsla,
    info: Hsla,
    hint: Hsla,
}

impl DiagnosticColors {
    pub(super) fn resolve(theme: &Theme) -> Self {
        let info = theme.color("diagnostic-info", rgb(0x3794ff));
        Self {
            error: theme.color("diagnostic-error", rgb(0xf14c4c)),
            warning: theme.color("diagnostic-warning", rgb(0xcca700)),
            info,
            hint: theme.color("diagnostic-hint", info),
        }
    }

    pub(super) fn for_severity(&self, severity: Severity) -> Hsla {
        match severity {
            Severity::Error => self.error,
            Severity::Warning => self.warning,
            Severity::Info => self.info,
            Severity::Hint => self.hint,
        }
    }
}

/// Gutter configuration resolved once per frame: geometry, colors, and which
/// gutter features are enabled.
pub(super) struct GutterCfg {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) gutter_width: Pixels,
    pub(super) gutter_pad: Pixels,
    /// Width of the fold-chevron column (0 when fold markers are off).
    pub(super) fold_col: Pixels,
    pub(super) chevron_sz: Pixels,
    pub(super) fold_markers: bool,
    pub(super) diag_gutter: bool,
    pub(super) git_gutter: bool,
    pub(super) git_gutter_w: Pixels,
    pub(super) git_gutter_del: bool,
    pub(super) gg_added: Hsla,
    pub(super) gg_modified: Hsla,
    pub(super) gg_removed: Hsla,
    pub(super) number_color: Hsla,
    pub(super) current_number_color: Hsla,
    pub(super) number_style: LineNumbersStyle,
    /// Cursor's buffer line in the selected pane (`None` for inactive panes).
    pub(super) cursor_line: Option<usize>,
    /// Buffer line shown as line 1 — the narrowing's first line, so numbers
    /// count from the accessible portion (Emacs's default).
    pub(super) line_base: usize,
    pub(super) font: Font,
    pub(super) font_size: Pixels,
    pub(super) diag_colors: DiagnosticColors,
}

/// Format the line-number label for buffer line `line_idx` under `style`.
pub(super) fn gutter_line_label(
    line_idx: usize,
    line_base: usize,
    style: LineNumbersStyle,
    cursor_line: Option<usize>,
) -> String {
    match (style, cursor_line) {
        (LineNumbersStyle::Relative, Some(cur)) => line_idx.abs_diff(cur).to_string(),
        (LineNumbersStyle::Hybrid, Some(cur)) if line_idx != cur => {
            line_idx.abs_diff(cur).to_string()
        }
        _ => (line_idx - line_base + 1).to_string(),
    }
}

/// diagnostic dot, and the git-gutter change bar. Only called when the
/// line-number gutter is shown (the other gutter features are gated on it).
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_gutter(
    line: &LineCtx,
    cfg: &GutterCfg,
    editor: &Editor,
    theme: &Theme,
    diagnostics: &[crate::lsp::Diagnostic],
    diff_marks: &std::collections::HashMap<usize, crate::editor::DiffMark>,
    gutter_dots: &std::collections::HashMap<usize, SharedString>,
    window: &mut Window,
    acc: &mut Accum,
) {
    let i = line.i;
    let bounds = cfg.bounds;

    // Line-number label, right-aligned in the gutter. Shares the line's
    // content offset, so on a scaled line it centers to the same midpoint.
    let label = SharedString::from(gutter_line_label(
        i,
        cfg.line_base,
        cfg.number_style,
        cfg.cursor_line,
    ));
    let num_color = if cfg.cursor_line == Some(i) {
        cfg.current_number_color
    } else {
        cfg.number_color
    };
    let n = label.len();
    let shaped_num = window.text_system().shape_line(
        label,
        cfg.font_size,
        &[plain_run(n, cfg.font.clone(), num_color)],
    );
    let nx = bounds.left() + cfg.gutter_width - cfg.gutter_pad - shaped_num.x_for_index(n);
    acc.gutter.push((shaped_num, point(nx, line.line_origin.y)));

    // Fold chevron, centered in its reserved gutter column for any line Scheme
    // marked foldable: down = open (expanded), right = collapsed. The whole
    // column is the clickable/hover region, which is reported back so a click
    // toggles the fold.
    let marker = cfg.fold_markers.then(|| editor.fold_marker_at(i)).flatten();
    // Worst diagnostic severity on this line (error > warning > info/hint).
    // A diagnostic's end is exclusive, so one that stops at this line's first
    // byte (a whole-line range ending at the next line's column 0) belongs to
    // the line above only — unless it is empty and sits right here.
    let worst = cfg
        .diag_gutter
        .then(|| {
            diagnostics
                .iter()
                .filter(|d| {
                    d.range.start <= line.range.end
                        && (d.range.end > line.range.start || d.range.start >= line.range.start)
                })
                .map(|d| d.severity)
                .min()
        })
        .flatten();
    if let Some(open) = marker {
        let glyph = Bounds::new(
            point(
                bounds.left() + (cfg.fold_col - cfg.chevron_sz) / 2.0,
                bounds.top() + line.top + (line.line_h - cfg.chevron_sz) / 2.0,
            ),
            size(cfg.chevron_sz, cfg.chevron_sz),
        );
        let name = if open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        acc.fold_chevrons.push((
            glyph,
            SharedString::from(format!("icons/{name}.svg")),
            // The chevron sits in the diagnostic dot's column, so on a
            // foldable line (a `fn …(` / `if … {` header — where syntax
            // errors usually land) it carries the severity color instead of
            // hiding the diagnostic from the gutter.
            worst.map_or(cfg.number_color, |s| cfg.diag_colors.for_severity(s)),
        ));
        let hit = Bounds::new(
            point(bounds.left(), bounds.top() + line.top),
            size(cfg.fold_col, line.line_h),
        );
        acc.fold_hitboxes.push(crate::editor::FoldHitbox {
            bounds: hit,
            line: i,
        });
        acc.fold_cursors
            .push(window.insert_hitbox(hit, HitboxBehavior::Normal));
    }

    // Breakpoint gutter dot (`set-gutter-dot`, dap.scm) wins over a diagnostic
    // gutter dot on the same line (the diagnostic still shows via underline).
    let dot_color = gutter_dots
        .get(&i)
        .map(|face| theme.color(face, cfg.gg_removed))
        .or_else(|| {
            marker
                .is_none()
                .then_some(worst)
                .flatten()
                .map(|severity| cfg.diag_colors.for_severity(severity))
        });
    if let Some(color) = dot_color {
        let dot = px(DIAG_DOT);
        let dx = bounds.left() + px(3.);
        let dy = bounds.top() + line.top + px((f32::from(line.line_h) - DIAG_DOT) / 2.0);
        let mut quad = PaintQuad::new(Bounds::new(point(dx, dy), size(dot, dot))).background(color);
        quad.corner_radii = Corners::all(dot / 2.0);
        acc.diagnostics.push(quad);
    }

    // git-gutter (diff-hl): a full-height change bar at the gutter's left edge
    // for added/modified lines; a short top-edge bar for a deletion that
    // happened just above this line. Sits left of the diagnostic dot column,
    // so the two can coexist on a line.
    if cfg.git_gutter {
        use crate::editor::DiffMark;
        let gx = bounds.left() + px(1.);
        let gy = bounds.top() + line.top;
        match diff_marks.get(&i) {
            Some(DiffMark::Removed) if cfg.git_gutter_del => {
                let w = (cfg.git_gutter_w * 2.0).min(px(8.));
                let bar = Bounds::new(point(gx, gy), size(w, px(2.)));
                acc.git_gutter
                    .push(PaintQuad::new(bar).background(cfg.gg_removed));
            }
            Some(mark @ (DiffMark::Added | DiffMark::Modified)) => {
                let color = if *mark == DiffMark::Added {
                    cfg.gg_added
                } else {
                    cfg.gg_modified
                };
                let bar = Bounds::new(point(gx, gy), size(cfg.git_gutter_w, line.line_h));
                acc.git_gutter.push(PaintQuad::new(bar).background(color));
            }
            // A deletion mark with the deleted-wedge option off, or no mark.
            Some(DiffMark::Removed) | None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::gutter_line_label;
    use crate::settings::LineNumbersStyle;

    #[test]
    fn gutter_line_labels_support_absolute_relative_and_hybrid() {
        assert_eq!(
            gutter_line_label(9, 0, LineNumbersStyle::Absolute, Some(5)),
            "10"
        );
        assert_eq!(
            gutter_line_label(5, 0, LineNumbersStyle::Relative, Some(5)),
            "0"
        );
        assert_eq!(
            gutter_line_label(8, 0, LineNumbersStyle::Relative, Some(5)),
            "3"
        );
        assert_eq!(
            gutter_line_label(2, 0, LineNumbersStyle::Relative, Some(5)),
            "3"
        );
        assert_eq!(
            gutter_line_label(5, 0, LineNumbersStyle::Hybrid, Some(5)),
            "6"
        );
        assert_eq!(
            gutter_line_label(7, 0, LineNumbersStyle::Hybrid, Some(5)),
            "2"
        );
        // Narrowing base shifts absolute numbers, including hybrid cursor line.
        assert_eq!(
            gutter_line_label(15, 10, LineNumbersStyle::Hybrid, Some(15)),
            "6"
        );
        // Inactive panes (no cursor_line) always fall back to absolute.
        assert_eq!(
            gutter_line_label(5, 0, LineNumbersStyle::Relative, None),
            "6"
        );
    }
}
