//! [`TerminalElement`]: the GPUI element that draws an embedded terminal.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    ColorExt, Corners, CursorStyle, Hitbox, HitboxBehavior, Path, RenderImage, StrikethroughStyle,
};

use crate::terminal::{TermCursorShape, TermLineSize, TermPromptMark, TermUnderline};

use super::terminal_glyphs::{CellGrid, emit_procedural_glyph};
use super::*;

/// Width of the narrow left gutter painted for OSC 133 semantic prompt marks.
const PROMPT_GUTTER_W: Pixels = px(6.);

/// The `(row, first_col, last_col)` cell spans (inclusive) a terminal
/// selection covers within the visible `rows` x `cols` viewport. Rows are
/// viewport-relative and may be negative (scrolled above) or past the bottom:
/// those are clipped, and a selection lying entirely outside the viewport yields
/// nothing (rather than a phantom band clamped onto row 0). Block selections
/// use the same columns on every row; a simple selection runs start..eol on its
/// first row, full width in between, and 0..end on its last — with a clipped
/// end row taking the full width it would have had.
fn terminal_selection_spans(
    sel: &crate::terminal::TermSelection,
    rows: usize,
    cols: usize,
) -> Vec<(usize, usize, usize)> {
    let mut spans = Vec::new();
    if rows == 0 || cols == 0 || sel.end_row < 0 || sel.start_row >= rows as i32 {
        return spans;
    }
    let first = sel.start_row.max(0) as usize;
    let last = (sel.end_row as usize).min(rows - 1);
    for r in first..=last {
        let (c0, c1) = if sel.is_block {
            (sel.start_col, sel.end_col)
        } else {
            let c0 = if sel.start_row == r as i32 {
                sel.start_col
            } else {
                0
            };
            let c1 = if sel.end_row == r as i32 {
                sel.end_col
            } else {
                cols - 1
            };
            (c0, c1)
        };
        let c1 = c1.min(cols - 1);
        if c1 < c0 {
            continue;
        }
        spans.push((r, c0, c1));
    }
    spans
}

/// The custom GPUI element that draws an embedded terminal grid. Like
/// [`EditorElement`] it shapes and paints text itself, but over a fixed
/// `cols × rows` cell grid read from the rustty backend (via a plain-data
/// [`TermSnapshot`](crate::terminal::TermSnapshot)) rather than a rope.
pub struct TerminalElement {
    pub editor: Entity<Editor>,
    pub pane: usize,
    /// The backing terminal id.
    pub id: u64,
}

/// What `TerminalElement::prepaint` hands to `paint`: background fills, shaped
/// glyph rows, Kitty graphics images, search/selection highlights, and cursor.
pub struct TerminalPrepaint {
    gutter_marks: Vec<PaintQuad>,
    cell_backgrounds: Vec<PaintQuad>,
    images_below: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    search_highlights: Vec<PaintQuad>,
    /// Selection highlight quads, painted over cell backgrounds, under glyphs.
    selection: Vec<PaintQuad>,
    /// Procedurally rendered block elements and orthogonal box-drawing quads.
    glyph_quads: Vec<PaintQuad>,
    /// Procedurally rendered box-drawing arcs and diagonals.
    glyph_paths: Vec<(Path<Pixels>, Hsla)>,
    rows: Vec<(Arc<ShapedLine>, Point<Pixels>)>,
    /// Clipped scaled text runs (`DECDHL` top/bottom halves and Kitty `OSC 66` scaled text blocks).
    clipped_rows: Vec<(Bounds<Pixels>, ShapedLine, Point<Pixels>, Pixels)>,
    /// Custom underline quads (`Double`, `Dotted`, `Dashed`) not covered by GPUI's `UnderlineStyle`.
    decorations: Vec<PaintQuad>,
    images_above: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    cursor: Option<PaintQuad>,
    hover_hitbox: Option<Hitbox>,
    retired_images: Vec<Arc<RenderImage>>,
    line_height: Pixels,
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let theme = cx.global::<Theme>();
        // Terminal default colors: dedicated `terminal-*` faces, else the editor's
        // foreground/background.
        let default_fg = theme.color("terminal-foreground", theme.foreground());
        let default_bg = theme.color("terminal-background", theme.background());
        let cursor_color = theme.color("cursor", rgb(0x528bff));
        let selection_color = theme.color(
            "terminal-selection",
            theme.color("region", rgba(0x3a5fcd55)),
        );
        let dfg = hsla_to_rgb_u32(default_fg);
        let dbg = hsla_to_rgb_u32(default_bg);
        // The 16 ANSI system colors: `terminal-color-0`…`15` faces, else defaults.
        let ansi: [u32; 16] = std::array::from_fn(|i| {
            let fallback = crate::terminal::DEFAULT_ANSI16[i];
            hsla_to_rgb_u32(theme.color(&format!("terminal-color-{i}"), rgb(fallback)))
        });

        let settings = cx.global::<crate::settings::Settings>();
        let cursor_width = px(settings.cursor_width());
        let show_prompt_gutter = settings.terminal_prompt_gutter();
        let bold_is_bright = settings.terminal_bold_is_bright();
        let prompt_ok_color = theme.color(
            "terminal-prompt-ok",
            theme.color("magit-gutter-added", rgb(0x3fb950)),
        );
        let prompt_err_color = theme.color(
            "terminal-prompt-error",
            theme.color("diagnostic-error", rgb(0xf85149)),
        );
        let prompt_neutral_color = theme.color(
            "terminal-prompt",
            theme.color("diagnostic-info", default_fg.opacity(0.45)),
        );
        let search_color = theme.color("search", rgba(0xffc83d66));
        let mut isearch_color = theme.color("isearch", cursor_color);
        if isearch_color.alpha > 0.75 {
            isearch_color.alpha = 0.55;
        }

        let style = window.text_style();
        let base_font_size = style.font_size.to_pixels(window.rem_size());
        let base_line_height = window.line_height();
        let font_size = px(settings.effective_terminal_font_size(f32::from(base_font_size)));
        let line_height = px(settings.effective_terminal_line_height(f32::from(base_line_height)));
        let term_font = settings.terminal_font();
        let mk_run = |len: usize, color: Hsla| plain_run(len, term_font.clone(), color);
        // One monospace cell advance.
        let em = window
            .text_system()
            .shape_line(SharedString::from("0"), font_size, &[mk_run(1, default_fg)])
            .x_for_index(1);

        let id = self.id;
        // Reserve a stable prompt gutter whenever `terminal-prompt-gutter` is
        // enabled so scrolling past OSC 133 prompt marks never toggles `cols`
        // and fires phantom PTY resizes / reflows.
        let gutter_w = if show_prompt_gutter {
            PROMPT_GUTTER_W
        } else {
            px(0.)
        };
        let snapshot = self
            .editor
            .read(cx)
            .terminal_snapshot(id, dfg, dbg, &ansi, bold_is_bright);
        let origin_x = bounds.left() + gutter_w;
        let usable_w = (bounds.size.width - gutter_w).max(px(0.));

        // Cell grid that fits the viewport, and re-fit the backend to it.
        let cols = if em > px(0.) {
            (usable_w / em) as usize
        } else {
            0
        };
        let rows = if line_height > px(0.) {
            (bounds.size.height / line_height) as usize
        } else {
            0
        };
        let resized = snapshot
            .as_ref()
            .is_some_and(|s| s.cols != cols.max(1) || s.rows != rows.max(1));
        self.editor.update(cx, |editor, _| {
            editor.terminal_resize_fit(
                id,
                cols.max(1),
                rows.max(1),
                f32::from(em).max(1.0) as u16,
                f32::from(line_height).max(1.0) as u16,
            );
        });
        let snapshot = if resized {
            self.editor
                .read(cx)
                .terminal_snapshot(id, dfg, dbg, &ansi, bold_is_bright)
        } else {
            snapshot
        };
        let retired_images = self
            .editor
            .update(cx, |editor, _| editor.drain_retired_terminal_images(id));
        let hover_link = self
            .editor
            .read(cx)
            .terminal_hover_for(id)
            .map(|h| (h.row, h.start_col, h.end_col));
        let search_matches: Option<(Vec<rustty::SearchMatch>, Option<usize>)> = self
            .editor
            .read(cx)
            .terminal_search_for(id)
            .map(|s| (s.matches.clone(), s.current));

        let mut gutter_marks = Vec::new();
        let mut cell_backgrounds = Vec::new();
        let mut images_below = Vec::new();
        let mut images_above = Vec::new();
        let mut search_highlights = Vec::new();
        let mut selection: Vec<PaintQuad> = Vec::new();
        let mut glyph_quads = Vec::new();
        let mut glyph_paths = Vec::new();
        let mut shaped_rows = Vec::new();
        let mut clipped_rows = Vec::new();
        let mut decorations = Vec::new();
        let mut cursor = None;
        let mut hover_hitbox = None;
        let scale = window.scale_factor().max(1.0);

        if let Some(snapshot) = snapshot {
            // Reassemble the sparse cell list into dense rows so column positions
            // line up (gaps are spaces over the default background).
            let cols = snapshot.cols;
            let rows = snapshot.rows;

            if show_prompt_gutter {
                for (r, mark) in snapshot.prompt_marks.iter().enumerate().take(rows) {
                    if let Some(mark) = mark {
                        let color = match mark {
                            TermPromptMark::Success => prompt_ok_color,
                            TermPromptMark::Failure(_) => prompt_err_color,
                            TermPromptMark::Prompt => prompt_neutral_color,
                        };
                        let y = bounds.top() + line_height * r as f32 + px(2.);
                        let h = (line_height - px(4.)).max(px(4.));
                        gutter_marks.push(
                            PaintQuad::new(Bounds::new(
                                point(bounds.left() + px(1.5), y),
                                size(px(3.), h),
                            ))
                            .background(color),
                        );
                    }
                }
            }

            // Kitty Graphics placements sorted by z-index.
            if !snapshot.images.is_empty() {
                let mut sorted: Vec<_> = snapshot.images.iter().collect();
                sorted.sort_by_key(|p| p.z_index);
                for pl in sorted {
                    let nat_w = px(pl.pixel_width as f32 / scale);
                    let nat_h = px(pl.pixel_height as f32 / scale);
                    let (w, h) = match (pl.columns, pl.rows) {
                        (Some(c), Some(r)) => (em * c as f32, line_height * r as f32),
                        (Some(c), None) => {
                            let target_w = em * c as f32;
                            let ratio = if pl.pixel_width > 0 {
                                pl.pixel_height as f32 / pl.pixel_width as f32
                            } else {
                                1.0
                            };
                            (target_w, target_w * ratio)
                        }
                        (None, Some(r)) => {
                            let target_h = line_height * r as f32;
                            let ratio = if pl.pixel_height > 0 {
                                pl.pixel_width as f32 / pl.pixel_height as f32
                            } else {
                                1.0
                            };
                            (target_h * ratio, target_h)
                        }
                        (None, None) => (nat_w, nat_h),
                    };
                    let x = origin_x + em * pl.col as f32 + px(pl.cell_x_offset as f32 / scale);
                    let y = bounds.top()
                        + line_height * pl.row as f32
                        + px(pl.cell_y_offset as f32 / scale);
                    let img_bounds = Bounds::new(point(x, y), size(w, h));
                    // Skip images completely above or below the viewport.
                    if img_bounds.bottom() < bounds.top() || img_bounds.top() > bounds.bottom() {
                        continue;
                    }
                    if pl.z_index < 0 {
                        images_below.push((img_bounds, pl.image.clone()));
                    } else {
                        images_above.push((img_bounds, pl.image.clone()));
                    }
                }
            }

            // Scrollback search highlights.
            if let Some((matches, current)) = &search_matches {
                let viewport_top = snapshot
                    .scrollback_count
                    .saturating_sub(snapshot.display_offset);
                let viewport_end = viewport_top + rows;
                for (idx, m) in matches.iter().enumerate() {
                    if m.line < viewport_top || m.line >= viewport_end {
                        continue;
                    }
                    let vr = m.line - viewport_top;
                    let c0 = m.start_col.min(cols);
                    let c1 = (m.start_col + m.length).min(cols);
                    if c0 >= c1 {
                        continue;
                    }
                    let x0 = origin_x + em * c0 as f32;
                    let x1 = origin_x + em * c1 as f32;
                    let y = bounds.top() + line_height * vr as f32;
                    let bg = if *current == Some(idx) {
                        isearch_color
                    } else {
                        search_color
                    };
                    search_highlights.push(
                        PaintQuad::new(Bounds::from_corners(
                            point(x0, y),
                            point(x1, y + line_height),
                        ))
                        .background(bg),
                    );
                }
            }

            // Hovered link pointer hitbox.
            if let Some((hrow, c0, c1)) = hover_link
                && hrow < rows
                && c0 <= c1
                && c0 < cols
            {
                let x0 = origin_x + em * c0 as f32;
                let x1 = origin_x + em * (c1.min(cols - 1) + 1) as f32;
                let y = bounds.top() + line_height * hrow as f32;
                let hb = Bounds::from_corners(point(x0, y), point(x1, y + line_height));
                hover_hitbox = Some(window.insert_hitbox(hb, HitboxBehavior::Normal));
            }

            // Single flat grid (len rows*cols), indexed `r*cols + c`, instead of a
            // per-row Vec to avoid the per-row allocation each frame.
            let mut grid: Vec<Option<&crate::terminal::TermCell>> = vec![None; rows * cols];
            for cell in &snapshot.cells {
                if cell.row < rows && cell.col < cols {
                    grid[cell.row * cols + cell.col] = Some(cell);
                }
            }

            if rows > 0 && cols > 0 {
                let cell_grid = CellGrid {
                    origin: point(origin_x, bounds.top()),
                    em,
                    line_height,
                    scale,
                };
                for (r, row_cells) in grid.chunks(cols).enumerate() {
                    let y = bounds.top() + line_height * r as f32;
                    let line_size = snapshot
                        .row_line_sizes
                        .get(r)
                        .copied()
                        .unwrap_or(TermLineSize::Single);

                    if line_size != TermLineSize::Single {
                        let eff_cols = (cols / 2).max(1);
                        let row_clip =
                            Bounds::new(point(origin_x, y), size(em * cols as f32, line_height));
                        let is_double_height = matches!(
                            line_size,
                            TermLineSize::DoubleHeightTop | TermLineSize::DoubleHeightBottom
                        );
                        let glyph_font_size = if is_double_height {
                            font_size * 2.0
                        } else {
                            font_size
                        };
                        let glyph_lh = if is_double_height {
                            line_height * 2.0
                        } else {
                            line_height
                        };
                        let glyph_y = if line_size == TermLineSize::DoubleHeightBottom {
                            y - line_height
                        } else {
                            y
                        };
                        for (c, cell) in row_cells.iter().enumerate().take(eff_cols) {
                            let Some(cell) = cell else {
                                continue;
                            };
                            let span = if cell.wide { 2 } else { 1 };
                            if let Some(bg) = cell.bg {
                                let cell_bounds = cell_grid.cell_bounds(r, c * 2, span * 2);
                                cell_backgrounds.push(
                                    PaintQuad::new(cell_bounds).background(Hsla::from(rgb(bg))),
                                );
                            }
                            let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                            let grapheme_str = cell.grapheme.as_deref();
                            if ch == ' ' && grapheme_str.is_none() {
                                continue;
                            }
                            let fg = Hsla::from(rgb(cell.fg));
                            let mut f = term_font.clone();
                            if cell.bold {
                                f.weight = FontWeight::BOLD;
                            }
                            if cell.italic {
                                f.style = FontStyle::Italic;
                            }
                            let cell_text = match grapheme_str {
                                Some(s) => SharedString::from(s.to_string()),
                                None => SharedString::from(ch.to_string()),
                            };
                            let run = TextRun {
                                len: cell_text.len(),
                                font: f,
                                color: fg,
                                background_color: None,
                                underline: None,
                                strikethrough: cell.strikethrough.then(|| StrikethroughStyle {
                                    thickness: px(1.),
                                    color: Some(fg),
                                }),
                                letter_spacing: None,
                            };
                            let shaped =
                                window
                                    .text_system()
                                    .shape_line(cell_text, glyph_font_size, &[run]);
                            let cell_x = origin_x + em * (c * 2) as f32;
                            if is_double_height {
                                clipped_rows.push((
                                    row_clip,
                                    shaped,
                                    point(cell_x, glyph_y),
                                    glyph_lh,
                                ));
                            } else {
                                shaped_rows.push((Arc::new(shaped), point(cell_x, y)));
                            }
                        }
                        continue;
                    }

                    // Background fills first, snapped to physical pixels so adjacent
                    // cells and procedural block/box elements share exact edges.
                    for (c, cell) in row_cells.iter().enumerate() {
                        if let Some(cell) = cell
                            && let Some(bg) = cell.bg
                        {
                            let span = if cell.wide { 2 } else { 1 };
                            let cell_bounds = cell_grid.cell_bounds(r, c, span);
                            cell_backgrounds
                                .push(PaintQuad::new(cell_bounds).background(Hsla::from(rgb(bg))));
                        }
                    }

                    let row_hover =
                        hover_link.and_then(|(hr, c0, c1)| (hr == r).then_some((c0, c1)));
                    let row_hash = hash_terminal_row(row_cells, row_hover);
                    let cache_cfg = ShapeCacheConfig {
                        cols,
                        font_family: term_font.family.clone(),
                        font_size_bits: f32::from(font_size).to_bits(),
                        default_fg: dfg,
                    };

                    // Emit custom underline decorations and procedural box/block glyphs for this
                    // row (fast pure-Rust geometry), while checking if shaped text segments can
                    // be reused verbatim from the per-row shaping cache.
                    let cached_segments = lookup_cached_shaped_row(id, &cache_cfg, r, row_hash);
                    if let Some(segments) = cached_segments {
                        for (c, cell) in row_cells.iter().enumerate() {
                            let hovered = row_hover.is_some_and(|(c0, c1)| c >= c0 && c <= c1);
                            let (ch, color, ul_style, ul_color, wide, grapheme_str) = match cell {
                                Some(cell) => {
                                    let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                                    let fg = Hsla::from(rgb(cell.fg));
                                    let ul_col = cell
                                        .underline_color
                                        .map(|hex| Hsla::from(rgb(hex)))
                                        .unwrap_or(fg);
                                    let eff_ul = if hovered {
                                        TermUnderline::Single
                                    } else if cell.underline_style != TermUnderline::None {
                                        cell.underline_style
                                    } else if cell.has_hyperlink {
                                        TermUnderline::Dotted
                                    } else {
                                        TermUnderline::None
                                    };
                                    (ch, fg, eff_ul, ul_col, cell.wide, cell.grapheme.as_deref())
                                }
                                None => (
                                    ' ',
                                    default_fg,
                                    if hovered {
                                        TermUnderline::Single
                                    } else {
                                        TermUnderline::None
                                    },
                                    default_fg,
                                    false,
                                    None,
                                ),
                            };
                            let cell_w = if wide { em * 2. } else { em };
                            let cell_x = origin_x + em * c as f32;
                            emit_custom_underline(
                                ul_style,
                                ul_color,
                                cell_x,
                                y,
                                cell_w,
                                line_height,
                                &mut decorations,
                            );
                            if grapheme_str.is_none() && ch != ' ' {
                                let span = if wide { 2 } else { 1 };
                                let cell_bounds = cell_grid.cell_bounds(r, c, span);
                                emit_procedural_glyph(
                                    ch,
                                    cell_bounds,
                                    color,
                                    font_size,
                                    scale,
                                    &mut glyph_quads,
                                    &mut glyph_paths,
                                );
                            }
                        }
                        for (seg_col, shaped) in segments {
                            shaped_rows.push((shaped, point(origin_x + em * seg_col as f32, y)));
                        }
                        continue;
                    }

                    // Cache miss: build the row as grid-anchored segments of styled runs and
                    // store the resulting `Arc<ShapedLine>` segments for future frames.
                    let mut text = String::with_capacity(cols);
                    let mut runs: Vec<TextRun> = Vec::with_capacity(cols);
                    let mut row_segments: Vec<(usize, Arc<ShapedLine>)> = Vec::with_capacity(2);
                    let mut seg_col = 0usize;
                    let mut skip_spacer = false;
                    for (c, cell) in row_cells.iter().enumerate() {
                        if skip_spacer {
                            skip_spacer = false;
                            seg_col = c + 1;
                            continue;
                        }
                        let hovered = row_hover.is_some_and(|(c0, c1)| c >= c0 && c <= c1);
                        let (ch, color, bold, italic, ul_style, ul_color, strikethrough) =
                            match cell {
                                Some(cell) => {
                                    let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                                    let fg = Hsla::from(rgb(cell.fg));
                                    let ul_col = cell
                                        .underline_color
                                        .map(|hex| Hsla::from(rgb(hex)))
                                        .unwrap_or(fg);
                                    let eff_ul = if hovered {
                                        TermUnderline::Single
                                    } else if cell.underline_style != TermUnderline::None {
                                        cell.underline_style
                                    } else if cell.has_hyperlink {
                                        TermUnderline::Dotted
                                    } else {
                                        TermUnderline::None
                                    };
                                    (
                                        ch,
                                        fg,
                                        cell.bold,
                                        cell.italic,
                                        eff_ul,
                                        ul_col,
                                        cell.strikethrough,
                                    )
                                }
                                None => (
                                    ' ',
                                    default_fg,
                                    false,
                                    false,
                                    if hovered {
                                        TermUnderline::Single
                                    } else {
                                        TermUnderline::None
                                    },
                                    default_fg,
                                    false,
                                ),
                            };
                        let wide = cell.is_some_and(|c| c.wide);
                        let cell_w = if wide { em * 2. } else { em };
                        let cell_x = origin_x + em * c as f32;
                        let gpui_underline = match ul_style {
                            TermUnderline::None => None,
                            TermUnderline::Single => Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(ul_color),
                                wavy: false,
                            }),
                            TermUnderline::Curly => Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(ul_color),
                                wavy: true,
                            }),
                            TermUnderline::Double
                            | TermUnderline::Dotted
                            | TermUnderline::Dashed => {
                                emit_custom_underline(
                                    ul_style,
                                    ul_color,
                                    cell_x,
                                    y,
                                    cell_w,
                                    line_height,
                                    &mut decorations,
                                );
                                None
                            }
                        };
                        let span = if wide { 2 } else { 1 };
                        let cell_bounds = cell_grid.cell_bounds(r, c, span);
                        let grapheme_str = cell.and_then(|cell| cell.grapheme.as_deref());
                        let display_ch = if grapheme_str.is_none()
                            && emit_procedural_glyph(
                                ch,
                                cell_bounds,
                                color,
                                font_size,
                                scale,
                                &mut glyph_quads,
                                &mut glyph_paths,
                            ) {
                            ' '
                        } else {
                            ch
                        };
                        let mut f = term_font.clone();
                        if bold {
                            f.weight = FontWeight::BOLD;
                        }
                        if italic {
                            f.style = FontStyle::Italic;
                        }
                        let run_len = grapheme_str.map_or_else(|| display_ch.len_utf8(), str::len);
                        let run = TextRun {
                            len: run_len,
                            font: f,
                            color,
                            background_color: None,
                            underline: gpui_underline,
                            strikethrough: strikethrough.then(|| StrikethroughStyle {
                                thickness: px(1.),
                                color: Some(color),
                            }),
                            letter_spacing: None,
                        };
                        if wide || grapheme_str.is_some() || !display_ch.is_ascii() {
                            // Flush any preceding ASCII segment, then anchor this
                            // non-ASCII / grapheme / wide glyph to its exact grid column so
                            // fallback fonts with non-`em` advances never drift
                            // subsequent columns off the monospace grid.
                            if !text.is_empty() {
                                let shaped = Arc::new(window.text_system().shape_line(
                                    SharedString::from(std::mem::take(&mut text)),
                                    font_size,
                                    &std::mem::take(&mut runs),
                                ));
                                row_segments.push((seg_col, Arc::clone(&shaped)));
                                shaped_rows
                                    .push((shaped, point(origin_x + em * seg_col as f32, y)));
                            }
                            let cell_text = match grapheme_str {
                                Some(s) => SharedString::from(s.to_string()),
                                None => SharedString::from(display_ch.to_string()),
                            };
                            let shaped = Arc::new(window.text_system().shape_line(
                                cell_text,
                                font_size,
                                &[run],
                            ));
                            row_segments.push((c, Arc::clone(&shaped)));
                            shaped_rows.push((shaped, point(origin_x + em * c as f32, y)));
                            if wide {
                                skip_spacer = true;
                                seg_col = c + 2;
                            } else {
                                seg_col = c + 1;
                            }
                        } else {
                            text.push(display_ch);
                            runs.push(run);
                        }
                    }
                    if !text.is_empty() {
                        let shaped = Arc::new(window.text_system().shape_line(
                            SharedString::from(text),
                            font_size,
                            &runs,
                        ));
                        row_segments.push((seg_col, Arc::clone(&shaped)));
                        shaped_rows.push((shaped, point(origin_x + em * seg_col as f32, y)));
                    }
                    store_cached_shaped_row(id, cache_cfg, rows, r, row_hash, row_segments);
                }
            }

            // Kitty `OSC 66` scaled text blocks.
            for st in &snapshot.scaled_texts {
                let box_x = origin_x + em * st.col as f32;
                let box_y = bounds.top() + line_height * st.row as f32;
                let box_w = em * st.span_cols as f32;
                let box_h = line_height * st.span_rows as f32;
                let box_bounds = Bounds::new(point(box_x, box_y), size(box_w, box_h));
                if let Some(bg) = st.bg {
                    cell_backgrounds
                        .push(PaintQuad::new(box_bounds).background(Hsla::from(rgb(bg))));
                }
                let fg = Hsla::from(rgb(st.fg));
                let ul_col = st
                    .underline_color
                    .map(|hex| Hsla::from(rgb(hex)))
                    .unwrap_or(fg);
                let gpui_underline = match st.underline_style {
                    TermUnderline::None => None,
                    TermUnderline::Curly => Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(ul_col),
                        wavy: true,
                    }),
                    _ => Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(ul_col),
                        wavy: false,
                    }),
                };
                let mut f = term_font.clone();
                if st.bold {
                    f.weight = FontWeight::BOLD;
                }
                if st.italic {
                    f.style = FontStyle::Italic;
                }
                let scaled_font_size = font_size * st.font_scale;
                let scaled_lh = line_height * st.font_scale;
                let run = TextRun {
                    len: st.text.len(),
                    font: f,
                    color: fg,
                    background_color: None,
                    underline: gpui_underline,
                    strikethrough: st.strikethrough.then(|| StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(fg),
                    }),
                    letter_spacing: None,
                };
                let shaped = window.text_system().shape_line(
                    SharedString::from(st.text.clone()),
                    scaled_font_size,
                    &[run],
                );
                let text_x = match st.h_align {
                    1 => box_x + (box_w - shaped.width).max(px(0.)),
                    2 => box_x + (box_w - shaped.width).max(px(0.)) * 0.5,
                    _ => box_x,
                };
                let text_y = match st.v_align {
                    1 => box_y + (box_h - scaled_lh).max(px(0.)),
                    2 => box_y + (box_h - scaled_lh).max(px(0.)) * 0.5,
                    _ => box_y,
                };
                clipped_rows.push((box_bounds, shaped, point(text_x, text_y), scaled_lh));
            }

            // Selection highlight: one quad per visible row the range covers.
            if let Some(sel) = &snapshot.selection {
                for (r, c0, c1) in terminal_selection_spans(sel, rows, cols) {
                    let x0 = origin_x + em * c0 as f32;
                    let x1 = origin_x + em * (c1 + 1) as f32;
                    let y = bounds.top() + line_height * r as f32;
                    selection.push(
                        PaintQuad::new(Bounds::from_corners(
                            point(x0, y),
                            point(x1, y + line_height),
                        ))
                        .background(selection_color),
                    );
                }
            }

            if let Some(cur) = snapshot.cursor {
                let x = origin_x + em * cur.col as f32;
                let y = bounds.top() + line_height * cur.row as f32;
                let (cur_bounds, color) = match cur.shape {
                    TermCursorShape::Block => {
                        let mut c = cursor_color;
                        // A block cursor is translucent so the glyph under it stays legible.
                        c.alpha *= BLOCK_CURSOR_ALPHA;
                        (Bounds::new(point(x, y), size(em, line_height)), c)
                    }
                    TermCursorShape::Bar => (
                        Bounds::new(point(x, y), size(cursor_width, line_height)),
                        cursor_color,
                    ),
                    TermCursorShape::Underline => {
                        let h = cursor_width.min(line_height);
                        (
                            Bounds::new(point(x, y + line_height - h), size(em, h)),
                            cursor_color,
                        )
                    }
                };
                cursor = Some(PaintQuad::new(cur_bounds).background(color));
            }
        }

        // Report the painted geometry so the editor can map mouse positions to
        // grid cells for selection and link clicks.
        self.editor.update(cx, |editor, _| {
            editor.set_terminal_geometry(
                id,
                point(origin_x, bounds.top()),
                em,
                line_height,
                cols.max(1),
                rows.max(1),
            );
        });

        TerminalPrepaint {
            gutter_marks,
            cell_backgrounds,
            images_below,
            search_highlights,
            selection,
            glyph_quads,
            glyph_paths,
            rows: shaped_rows,
            clipped_rows,
            decorations,
            images_above,
            cursor,
            hover_hitbox,
            retired_images,
            line_height,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.editor.read(cx).focus_handle.clone();

        // Claim the IME/typed-text input handler for the selected terminal pane,
        // just like `EditorElement`. Live terminal keys are grabbed in
        // `on_key_down` (which sends PTY bytes and stops propagation before the
        // IME), so this only matters when an overlay is open over the terminal —
        // e.g. helm/minibuffer, which let plain text fall through to the IME.
        // Without a handler here that text would be dropped, so typing to filter
        // M-x wouldn't work after the shell exits and the terminal is still shown.
        if self.editor.read(cx).pane_is_selected(self.pane) {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.editor.clone()),
                cx,
            );
        }

        // Free evicted Kitty Graphics textures from GPUI's GPU sprite atlas.
        for img in prepaint.retired_images.drain(..) {
            let _ = window.drop_image(img);
        }
        if let Some(hitbox) = prepaint.hover_hitbox.as_ref() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        let line_height = prepaint.line_height;
        window.with_content_mask(
            Some(ContentMask {
                bounds,
                ..Default::default()
            }),
            |window| {
                for quad in prepaint.gutter_marks.drain(..) {
                    window.paint_quad(quad);
                }
                for quad in prepaint.cell_backgrounds.drain(..) {
                    window.paint_quad(quad);
                }
                for (img_bounds, data) in prepaint.images_below.drain(..) {
                    let _ = window.paint_image(
                        img_bounds,
                        img_bounds,
                        Corners::default(),
                        0.0,
                        data,
                        0,
                        false,
                    );
                }
                for quad in prepaint.search_highlights.drain(..) {
                    window.paint_quad(quad);
                }
                for quad in prepaint.selection.drain(..) {
                    window.paint_quad(quad);
                }
                if focus_handle.is_focused(window)
                    && let Some(cursor) = prepaint.cursor.take()
                {
                    window.paint_quad(cursor);
                }
                for quad in prepaint.glyph_quads.drain(..) {
                    window.paint_quad(quad);
                }
                for (path, color) in prepaint.glyph_paths.drain(..) {
                    window.paint_path(path, color);
                }
                for (line, origin) in prepaint.rows.drain(..) {
                    line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                for (clip, line, origin, lh) in prepaint.clipped_rows.drain(..) {
                    window.with_content_mask(
                        Some(ContentMask {
                            bounds: clip,
                            ..Default::default()
                        }),
                        |window| {
                            line.paint(origin, lh, TextAlign::Left, None, window, cx)
                                .ok();
                        },
                    );
                }
                for quad in prepaint.decorations.drain(..) {
                    window.paint_quad(quad);
                }
                for (img_bounds, data) in prepaint.images_above.drain(..) {
                    let _ = window.paint_image(
                        img_bounds,
                        img_bounds,
                        Corners::default(),
                        0.0,
                        data,
                        0,
                        false,
                    );
                }
            },
        );
        // Report bounds so click-to-focus routes to this pane like any other.
        let pane = self.pane;
        self.editor.update(cx, |editor, _| {
            editor.report_pane_bounds(pane, bounds);
        });
    }
}

/// Pack a [`Hsla`] into a `0xRRGGBB` value for the terminal color resolver.
fn hsla_to_rgb_u32(color: Hsla) -> u32 {
    let rgba = gpui::hsla_to_rgba(color);
    let to_u8 = |v: f32| (v.clamp(0., 1.) * 255.0).round() as u32;
    (to_u8(rgba.color.red) << 16) | (to_u8(rgba.color.green) << 8) | to_u8(rgba.color.blue)
}

#[derive(Clone, PartialEq, Eq)]
struct ShapeCacheConfig {
    cols: usize,
    font_family: SharedString,
    font_size_bits: u32,
    default_fg: u32,
}

struct CachedShapedRow {
    hash: u64,
    segments: Vec<(usize, Arc<ShapedLine>)>,
}

struct TerminalRowShapeCache {
    config: ShapeCacheConfig,
    rows: Vec<Option<CachedShapedRow>>,
}

const MAX_CACHED_TERMINALS: usize = 64;

thread_local! {
    static ROW_SHAPE_CACHE: RefCell<HashMap<u64, TerminalRowShapeCache>> =
        RefCell::new(HashMap::new());
}

fn lookup_cached_shaped_row(
    term_id: u64,
    cfg: &ShapeCacheConfig,
    row: usize,
    row_hash: u64,
) -> Option<Vec<(usize, Arc<ShapedLine>)>> {
    ROW_SHAPE_CACHE.with(|cache| {
        let map = cache.borrow();
        let entry = map.get(&term_id)?;
        if entry.config != *cfg {
            return None;
        }
        let cached = entry.rows.get(row)?.as_ref()?;
        (cached.hash == row_hash).then(|| cached.segments.clone())
    })
}

fn store_cached_shaped_row(
    term_id: u64,
    cfg: ShapeCacheConfig,
    total_rows: usize,
    row: usize,
    row_hash: u64,
    segments: Vec<(usize, Arc<ShapedLine>)>,
) {
    ROW_SHAPE_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_CACHED_TERMINALS && !map.contains_key(&term_id) {
            map.clear();
        }
        let entry = map.entry(term_id).or_insert_with(|| TerminalRowShapeCache {
            config: cfg.clone(),
            rows: Vec::new(),
        });
        if entry.config != cfg {
            entry.config = cfg;
            entry.rows.clear();
        }
        if entry.rows.len() != total_rows {
            entry.rows.resize_with(total_rows, || None);
        }
        if let Some(slot) = entry.rows.get_mut(row) {
            *slot = Some(CachedShapedRow {
                hash: row_hash,
                segments,
            });
        }
    });
}

fn emit_custom_underline(
    ul_style: TermUnderline,
    ul_color: Hsla,
    cell_x: Pixels,
    y: Pixels,
    cell_w: Pixels,
    line_height: Pixels,
    decorations: &mut Vec<PaintQuad>,
) {
    match ul_style {
        TermUnderline::Double => {
            let y1 = y + line_height - px(3.);
            let y2 = y + line_height - px(1.);
            decorations.push(
                PaintQuad::new(Bounds::new(point(cell_x, y1), size(cell_w, px(1.))))
                    .background(ul_color),
            );
            decorations.push(
                PaintQuad::new(Bounds::new(point(cell_x, y2), size(cell_w, px(1.))))
                    .background(ul_color),
            );
        }
        TermUnderline::Dotted => {
            let uy = y + line_height - px(1.5);
            let mut dx = px(0.);
            while dx + px(1.5) <= cell_w {
                decorations.push(
                    PaintQuad::new(Bounds::new(point(cell_x + dx, uy), size(px(1.5), px(1.))))
                        .background(ul_color),
                );
                dx += px(3.5);
            }
        }
        TermUnderline::Dashed => {
            let uy = y + line_height - px(1.5);
            let dash_w = (cell_w * 0.6).max(px(2.));
            decorations.push(
                PaintQuad::new(Bounds::new(
                    point(cell_x + (cell_w - dash_w) * 0.5, uy),
                    size(dash_w, px(1.)),
                ))
                .background(ul_color),
            );
        }
        _ => {}
    }
}

fn hash_terminal_row(
    row_cells: &[Option<&crate::terminal::TermCell>],
    row_hover: Option<(usize, usize)>,
) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    #[inline(always)]
    fn mix(mut h: u64, v: u64) -> u64 {
        h ^= v;
        h.wrapping_mul(FNV_PRIME)
    }

    let mut h = mix(FNV_OFFSET, row_cells.len() as u64);
    if let Some((c0, c1)) = row_hover {
        h = mix(h, 0xFFFF_FFFF);
        h = mix(h, c0 as u64);
        h = mix(h, c1 as u64);
    }
    for (c, cell) in row_cells.iter().enumerate() {
        let Some(cell) = cell else {
            continue;
        };
        h = mix(h, c as u64);
        h = mix(h, cell.ch as u64);
        h = mix(h, u64::from(cell.fg));
        let attr = u64::from(cell.bold)
            | (u64::from(cell.italic) << 1)
            | (u64::from(cell.strikethrough) << 2)
            | (u64::from(cell.has_hyperlink) << 3)
            | (u64::from(cell.wide) << 4)
            | (u64::from(cell.underline_style as u8) << 5);
        h = mix(h, attr);
        if let Some(ul) = cell.underline_color {
            h = mix(h, u64::from(ul) | (1u64 << 32));
        }
        if let Some(ref g) = cell.grapheme {
            for &b in g.as_bytes() {
                h = mix(h, u64::from(b));
            }
            h = mix(h, 0xFF00);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_selection_outside_viewport_paints_nothing() {
        use crate::terminal::TermSelection;
        let sel = |start_row, start_col, end_row, end_col| TermSelection {
            start_row,
            start_col,
            end_row,
            end_col,
            is_block: false,
        };
        // Entirely above the viewport: no phantom band on row 0.
        assert!(terminal_selection_spans(&sel(-5, 3, -2, 4), 10, 80).is_empty());
        // Entirely below.
        assert!(terminal_selection_spans(&sel(12, 0, 14, 4), 10, 80).is_empty());
        // Starting above: row 0 is a full-width continuation up to the end.
        assert_eq!(
            terminal_selection_spans(&sel(-3, 5, 1, 4), 10, 80),
            vec![(0, 0, 79), (1, 0, 4)]
        );
        // Running past the bottom: the last visible row is full width.
        assert_eq!(
            terminal_selection_spans(&sel(8, 2, 20, 4), 10, 80),
            vec![(8, 2, 79), (9, 0, 79)]
        );
    }

    #[test]
    fn row_hash_detects_text_style_and_hover_changes() {
        use crate::terminal::TermCell;
        let base = TermCell {
            col: 0,
            row: 0,
            ch: 'a',
            grapheme: None,
            fg: 0xECEFF4,
            bg: None,
            bold: false,
            italic: false,
            underline_style: TermUnderline::None,
            underline_color: None,
            strikethrough: false,
            has_hyperlink: false,
            wide: false,
        };
        let row_a = [Some(&base), None];
        let h_base = hash_terminal_row(&row_a, None);
        assert_eq!(h_base, hash_terminal_row(&row_a, None));
        assert_ne!(h_base, hash_terminal_row(&row_a, Some((0, 0))));

        let mut bold_cell = base.clone();
        bold_cell.bold = true;
        assert_ne!(h_base, hash_terminal_row(&[Some(&bold_cell), None], None));

        let mut other_char = base.clone();
        other_char.ch = 'b';
        assert_ne!(h_base, hash_terminal_row(&[Some(&other_char), None], None));
    }
}
