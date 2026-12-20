//! Cursors, selection/search/diagnostic quads, avy hints, and scrollbar thumb geometry.

use gpui::{Bounds, Font, Hsla, PaintQuad, Pixels, Point, SharedString, Window, point, px, size};

use crate::editor::Editor;
use crate::theme::Theme;

use super::{
    Accum, BLOCK_CURSOR_ALPHA, DiagnosticColors, ICON_SCALE, LineCtx, SCROLLBAR_MIN_THUMB,
    WrappedLine, plain_run, to_display,
};

/// Cursor styling resolved once per frame, shared by the primary and
/// secondary (multiple-cursors) carets.
pub(super) struct CursorCfg {
    pub(super) block: bool,
    pub(super) width: Pixels,
    pub(super) shown: bool,
    /// One monospace advance — block-cursor width past EOL.
    pub(super) char_advance: Pixels,
    pub(super) color: Hsla,
    pub(super) secondary_color: Hsla,
}

/// Lay out the primary cursor on this line: its pixel origin (the completion-
/// popup anchor, tracked even when blinked off) plus the paint quad when the
/// cursor is currently shown. `None` when the cursor isn't on this line.
pub(super) fn layout_cursor(
    line: &LineCtx,
    buffer: &crate::buffer::Buffer,
    cursor: usize,
    cfg: &CursorCfg,
) -> Option<(Point<Pixels>, Option<PaintQuad>)> {
    if cursor < line.range.start || cursor > line.range.end {
        return None;
    }
    let cpos = line
        .wrapped
        .position_for_index(line.disp(cursor), line.line_height)
        .unwrap_or_default();
    let origin = point(line.line_origin.x + cpos.x, line.line_origin.y + cpos.y);
    let (width, color) = if cfg.block {
        // Width of the grapheme under the cursor (or one char at EOL), but
        // only if it sits on the same visual row. With ghost text at point the
        // next buffer grapheme renders past the whole suggestion — measuring
        // to it would stretch the block across the ghost, so fall back to one
        // character's advance (the block sits over the ghost's first char).
        let ghost_at_cursor = line.ghost.is_some_and(|(at, _)| line.disp(cursor) == at);
        let next = buffer.next_grapheme(cursor);
        let npos = (!ghost_at_cursor && next > cursor && next <= line.range.end)
            .then(|| {
                line.wrapped
                    .position_for_index(line.disp(next), line.line_height)
            })
            .flatten();
        let width = match npos {
            Some(np) if np.y == cpos.y && np.x > cpos.x => np.x - cpos.x,
            _ => cfg.char_advance,
        };
        // Translucent so the character under the block stays readable.
        let mut color = cfg.color;
        color.alpha *= BLOCK_CURSOR_ALPHA;
        (width, color)
    } else {
        (cfg.width, cfg.color)
    };
    let quad = cfg.shown.then(|| {
        PaintQuad::new(Bounds::new(origin, size(width, line.line_height))).background(color)
    });
    Some((origin, quad))
}

/// Secondary cursors (multiple-cursors): a thin caret at each position that
/// falls on this line.
pub(super) fn layout_extra_cursors(
    line: &LineCtx,
    positions: &[usize],
    cfg: &CursorCfg,
    out: &mut Vec<PaintQuad>,
) {
    for &ec in positions {
        if ec >= line.range.start && ec <= line.range.end {
            let cpos = line
                .wrapped
                .position_for_index(line.disp(ec), line.line_height)
                .unwrap_or_default();
            let origin = point(line.line_origin.x + cpos.x, line.line_origin.y + cpos.y);
            out.push(
                PaintQuad::new(Bounds::new(origin, size(cfg.width, line.line_height)))
                    .background(cfg.secondary_color),
            );
        }
    }
}

/// Lay out one line's decorations: the file-tree icon, diagnostic underlines,
/// virtual suffix text (inlay hints / blame), and avy jump hints. The latter
/// two only exist on the selected pane.
#[allow(clippy::too_many_arguments)] // one call site; bundles a paint pass
pub(super) fn layout_decorations(
    line: &LineCtx,
    editor: &Editor,
    pane: usize,
    selected: bool,
    theme: &Theme,
    text_color: Hsla,
    font: &Font,
    font_size: Pixels,
    em: Pixels,
    diagnostics: &[crate::lsp::Diagnostic],
    diag_colors: DiagnosticColors,
    window: &mut Window,
    acc: &mut Accum,
) {
    let i = line.i;
    let range = &line.range;

    // File-tree icons, painted in reserved columns (the Scheme renders leading
    // space at `col` so they don't overlap the label).
    for (col, name, face) in editor.pane_line_icons(pane, i) {
        let ipos = line
            .wrapped
            .position_for_index(
                to_display(col.min(range.end - range.start), line.holes),
                line.line_height,
            )
            .unwrap_or_default();
        let lh_f = f32::from(line.line_height);
        let sz = lh_f * ICON_SCALE;
        let pad = (lh_f - sz) / 2.0;
        let origin = point(
            line.line_origin.x + ipos.x,
            line.line_origin.y + ipos.y + px(pad),
        );
        let color = face
            .or_else(|| editor.pane_line_face(pane, i))
            .map_or(text_color, |f| theme.color(f, text_color));
        acc.icons.push((
            Bounds::new(origin, size(px(sz), px(sz))),
            SharedString::from(format!("icons/{name}.svg")),
            color,
        ));
    }

    // Diagnostic underlines: a 2px bar along each diagnostic's span. Drawn as
    // a thin band at the bottom of each visual row the span covers.
    for diagnostic in diagnostics {
        let (d0, d1) = (diagnostic.range.start, diagnostic.range.end);
        if d0 <= range.end && d1 >= range.start {
            let color = diag_colors.for_severity(diagnostic.severity);
            let mut bars = Vec::new();
            line.push_range(&mut bars, d0, d1, color, px(4.));
            // Keep only the bottom 2px of each row's quad.
            for quad in bars {
                let b = quad.bounds;
                acc.diagnostics.push(
                    PaintQuad::new(Bounds::from_corners(
                        point(b.left(), b.bottom() - px(2.)),
                        point(b.right(), b.bottom()),
                    ))
                    .background(color),
                );
            }
        }
    }

    // Virtual suffix text (inlay hint / blame), after the line content.
    if selected && let Some((suffix, face)) = editor.line_suffix(i) {
        let color = theme.color(face, theme.color("dim", text_color));
        // Inlay-hint / code-lens text is LSP-sourced; collapse any newline so the
        // single-line `shape_line` below can't panic and abort the editor.
        let suffix = if suffix.contains(['\n', '\r']) {
            crate::util::single_line(suffix)
        } else {
            suffix.to_string()
        };
        let label = SharedString::from(format!("  {suffix}"));
        let n = label.len();
        let shaped_suffix =
            window
                .text_system()
                .shape_line(label, font_size, &[plain_run(n, font.clone(), color)]);
        let epos = line
            .wrapped
            .position_for_index(line.disp_end(), line.line_height)
            .unwrap_or_default();
        acc.virtual_text.push((
            shaped_suffix,
            point(line.line_origin.x + epos.x, line.line_origin.y + epos.y),
        ));
    }

    // avy hints: paint each candidate's label over the buffer at its byte
    // position (e.g. "a", "sd"). Only the focused pane carries hints.
    if selected {
        let hint_bg = theme.color("avy-hint-bg", gpui::hsla(0.13, 0.95, 0.55, 1.0));
        let hint_fg = theme.color("avy-hint-fg", gpui::hsla(0.0, 0.0, 0.05, 1.0));
        for (byte, label) in editor.avy_hints() {
            if *byte >= range.start && *byte <= range.end {
                let pos = line
                    .wrapped
                    .position_for_index(line.disp(*byte), line.line_height)
                    .unwrap_or_default();
                let origin = point(line.line_origin.x + pos.x, line.line_origin.y + pos.y);
                let shaped = window.text_system().shape_line(
                    label.clone(),
                    font_size,
                    &[plain_run(label.len(), font.clone(), hint_fg)],
                );
                let w = shaped.width.max(em);
                let bg = PaintQuad::new(Bounds::new(origin, size(w, line.line_height)))
                    .background(hint_bg);
                acc.avy.push((bg, shaped, origin));
            }
        }
    }
}

/// Emit one background-fill quad per visual row that the display-text byte
/// range `[disp_start, disp_end)` covers within a (possibly wrapped) line.
/// Indices are relative to the line's display text (holes already spliced
/// out — see [`LineCtx::disp`]). `origin` is the line's top-left in window
/// space (text x already shifted for horizontal scroll). `min_width` widens a
/// zero/near-zero span so it stays visible (used for diagnostics).
#[allow(clippy::too_many_arguments)] // a focused per-row highlight helper
pub(super) fn push_range_quads(
    out: &mut Vec<PaintQuad>,
    wrapped: &WrappedLine,
    disp_start: usize,
    disp_end: usize,
    origin: Point<Pixels>,
    line_height: Pixels,
    color: Hsla,
    min_width: Pixels,
) {
    if disp_end <= disp_start {
        return;
    }
    let local_s = disp_start;
    let local_e = disp_end;
    let len = wrapped.len();
    // Byte index where each visual row (after the first) begins.
    let boundaries = wrapped.row_starts();
    let mut row_start = 0usize;
    for row in 0..=boundaries.len() {
        let row_end = boundaries.get(row).copied().unwrap_or(len);
        let a = local_s.max(row_start);
        let b = local_e.min(row_end);
        if b > a {
            // Row-local x: `a` attaches downstream (start of its row), `b`
            // upstream, so an end on a wrap boundary stays on this row.
            let x0 = wrapped.caret_x(a, false, line_height);
            let mut x1 = wrapped.caret_x(b, true, line_height);
            if x1 - x0 < min_width {
                x1 = x0 + min_width;
            }
            let y = origin.y + px(row as f32 * f32::from(line_height));
            out.push(
                PaintQuad::new(Bounds::from_corners(
                    point(origin.x + x0, y),
                    point(origin.x + x1, y + line_height),
                ))
                .background(color),
            );
        }
        row_start = row_end;
    }
}

/// Scroll-bar thumb `(top offset, height)` in pixels within a track of
/// `viewport_h`, or `None` when everything fits.
///
/// `scroll` is in display-row units × `lh` and `display_count` is the total
/// display rows. `painted` holds each laid-out line's `(top, height, extra)`:
/// `extra` is the pixel height its soft-wrap rows add beyond the one display
/// row the scroll model counts. The visible span is measured in display rows
/// by discounting that wrap excess for the part of each line on screen, so a
/// pane of long wrapped lines doesn't report (nearly) the whole buffer visible.
pub(super) fn scrollbar_thumb(
    scroll: f32,
    lh: f32,
    viewport_h: f32,
    display_count: usize,
    painted: &[(f32, f32, f32)],
) -> Option<(f32, f32)> {
    if lh <= 0.0 || viewport_h <= 0.0 {
        return None;
    }
    let wrap_px: f32 = painted
        .iter()
        .filter(|&&(_, h, extra)| h > 0.0 && extra > 0.0)
        .map(|&(top, h, extra)| {
            let overlap = (top + h).min(viewport_h) - top.max(0.0);
            overlap.max(0.0) * extra.min(h) / h
        })
        .sum();
    let visible_rows = ((viewport_h - wrap_px) / lh).max(1.0);
    let top_row = (scroll / lh).max(0.0);
    // Under wrapping the scroll may legitimately run past `display_count`
    // rows (see `reconcile_cursor_scroll`); grow the total to cover it.
    let total_rows = (display_count as f32).max(top_row + visible_rows);
    if total_rows <= visible_rows + 1.0 / lh.max(1.0) {
        return None;
    }
    let thumb_h = (visible_rows / total_rows * viewport_h)
        .max(SCROLLBAR_MIN_THUMB)
        .min(viewport_h);
    let t = (top_row / (total_rows - visible_rows)).clamp(0.0, 1.0);
    Some((t * (viewport_h - thumb_h), thumb_h))
}
