//! Procedural GPU rendering for Unicode Block Elements (`U+2580..=U+259F`),
//! Box Drawing (`U+2500..=U+257F`), and Powerline / Powerline Extra separators
//! (`U+E0B0..=U+E0BF`) in [`super::TerminalElement`].
//!
//! Font-shaped block, box, and Powerline glyphs are sized to the font's
//! ascent/descent box, which is shorter than `window.line_height()`. Painting
//! cell backgrounds at full `line_height` while shaping `▀`/`▄`/`█`/`│`/``/``
//! as font glyphs causes background color bleed above `▀`, dark horizontal gaps
//! between rows, broken vertical bars, and Powerline triangles/caps shorter
//! than their segment background. Drawing these characters directly as
//! pixel-snapped quads and paths aligned to the terminal cell grid eliminates
//! all metric mismatches and subpixel seams.

use gpui::{Bounds, ColorExt, Hsla, PaintQuad, Path, PathBuilder, Pixels, point, px};

/// Snap a logical coordinate to the nearest physical pixel boundary for `scale`.
#[inline]
pub(crate) fn snap_px(v: Pixels, scale: f32) -> Pixels {
    px((f32::from(v) * scale).round() / scale)
}

/// Terminal cell grid geometry used to snap cell backgrounds and procedural
/// block/box glyphs to shared physical-pixel boundaries.
#[derive(Clone, Copy)]
pub(crate) struct CellGrid {
    pub origin: gpui::Point<Pixels>,
    pub em: Pixels,
    pub line_height: Pixels,
    pub scale: f32,
}

impl CellGrid {
    /// Pixel-snapped bounds for grid cell `(row, col)` spanning `col_span` columns.
    ///
    /// Adjacent cells evaluate the exact same boundary expression for shared edges,
    /// so cell backgrounds, block elements, and box-drawing strokes meet with zero
    /// subpixel seams.
    #[inline]
    pub(crate) fn cell_bounds(self, row: usize, col: usize, col_span: usize) -> Bounds<Pixels> {
        let x0 = snap_px(self.origin.x + self.em * col as f32, self.scale);
        let x1 = snap_px(
            self.origin.x + self.em * (col + col_span) as f32,
            self.scale,
        );
        let y0 = snap_px(self.origin.y + self.line_height * row as f32, self.scale);
        let y1 = snap_px(
            self.origin.y + self.line_height * (row + 1) as f32,
            self.scale,
        );
        Bounds::from_corners(point(x0, y0), point(x1, y1))
    }
}

/// Returns `true` if `ch` is rendered procedurally instead of via font shaping.
#[inline]
pub(crate) fn is_procedural_glyph(ch: char) -> bool {
    matches!(ch, '\u{2500}'..='\u{259F}' | '\u{E0B0}'..='\u{E0BF}')
}

/// Emit procedural quads/paths for `ch` within `cell` (which should already be
/// pixel-snapped via [`CellGrid::cell_bounds`]). Returns `true` if `ch` was
/// handled (the caller should emit `' '` in the text run instead of `ch`).
pub(crate) fn emit_procedural_glyph(
    ch: char,
    cell: Bounds<Pixels>,
    color: Hsla,
    font_size: Pixels,
    scale: f32,
    quads: &mut Vec<PaintQuad>,
    paths: &mut Vec<(Path<Pixels>, Hsla)>,
) -> bool {
    if !is_procedural_glyph(ch) {
        return false;
    }
    if cell.size.width <= px(0.) || cell.size.height <= px(0.) {
        return true;
    }
    match ch {
        '\u{2580}'..='\u{259F}' => emit_block_element(ch, cell, color, scale, quads),
        '\u{2500}'..='\u{257F}' => {
            emit_box_drawing(ch, cell, color, font_size, scale, quads, paths);
        }
        '\u{E0B0}'..='\u{E0BF}' => {
            emit_powerline(ch, cell, color, font_size, scale, paths);
        }
        _ => return false,
    }
    true
}

#[inline]
fn push_rect(
    quads: &mut Vec<PaintQuad>,
    x0: Pixels,
    y0: Pixels,
    x1: Pixels,
    y1: Pixels,
    color: Hsla,
) {
    if x1 > x0 && y1 > y0 {
        quads.push(
            PaintQuad::new(Bounds::from_corners(point(x0, y0), point(x1, y1))).background(color),
        );
    }
}

/// Render all 32 Unicode Block Elements (`U+2580..=U+259F`).
fn emit_block_element(
    ch: char,
    cell: Bounds<Pixels>,
    color: Hsla,
    scale: f32,
    quads: &mut Vec<PaintQuad>,
) {
    let x0 = cell.left();
    let x1 = cell.right();
    let y0 = cell.top();
    let y1 = cell.bottom();
    let w = x1 - x0;
    let h = y1 - y0;
    let min_px = px(1.0 / scale);

    let frac_x = |num: u8, den: u8| snap_px(x0 + w * (f32::from(num) / f32::from(den)), scale);
    let frac_y = |num: u8, den: u8| snap_px(y0 + h * (f32::from(num) / f32::from(den)), scale);

    let xm = frac_x(1, 2).clamp(x0, x1);
    let ym = frac_y(1, 2).clamp(y0, y1);

    match ch {
        // Upper half block ▀
        '\u{2580}' => {
            let bot = ym.max(y0 + min_px).min(y1);
            push_rect(quads, x0, y0, x1, bot, color);
        }
        // Lower 1/8 .. 7/8 blocks ▁▂▃▄▅▆▇
        '\u{2581}'..='\u{2587}' => {
            let eighths = (ch as u32 - 0x2580) as u8; // 1..=7
            let top = frac_y(8 - eighths, 8).min(y1 - min_px).max(y0);
            push_rect(quads, x0, top, x1, y1, color);
        }
        // Full block █
        '\u{2588}' => push_rect(quads, x0, y0, x1, y1, color),
        // Left 7/8 .. 1/8 blocks ▉▊▋▌▍▎▏
        '\u{2589}'..='\u{258F}' => {
            let eighths = (0x2590 - ch as u32) as u8; // 7 down to 1
            let right = frac_x(eighths, 8).max(x0 + min_px).min(x1);
            push_rect(quads, x0, y0, right, y1, color);
        }
        // Right half block ▐
        '\u{2590}' => {
            let left = xm.min(x1 - min_px).max(x0);
            push_rect(quads, left, y0, x1, y1, color);
        }
        // Shades ░▒▓
        '\u{2591}' => push_rect(quads, x0, y0, x1, y1, color.opacity(0.25)),
        '\u{2592}' => push_rect(quads, x0, y0, x1, y1, color.opacity(0.50)),
        '\u{2593}' => push_rect(quads, x0, y0, x1, y1, color.opacity(0.75)),
        // Upper 1/8 block ▔
        '\u{2594}' => {
            let bot = frac_y(1, 8).max(y0 + min_px).min(y1);
            push_rect(quads, x0, y0, x1, bot, color);
        }
        // Right 1/8 block ▕
        '\u{2595}' => {
            let left = frac_x(7, 8).min(x1 - min_px).max(x0);
            push_rect(quads, left, y0, x1, y1, color);
        }
        // Quadrants ▖▗▘▙▚▛▜▝▞▟ (emitted as non-overlapping rects)
        '\u{2596}' => push_rect(quads, x0, ym, xm, y1, color), // BL
        '\u{2597}' => push_rect(quads, xm, ym, x1, y1, color), // BR
        '\u{2598}' => push_rect(quads, x0, y0, xm, ym, color), // TL
        '\u{2599}' => {
            // TL + BL + BR
            push_rect(quads, x0, y0, xm, y1, color);
            push_rect(quads, xm, ym, x1, y1, color);
        }
        '\u{259A}' => {
            // TL + BR
            push_rect(quads, x0, y0, xm, ym, color);
            push_rect(quads, xm, ym, x1, y1, color);
        }
        '\u{259B}' => {
            // TL + TR + BL
            push_rect(quads, x0, y0, x1, ym, color);
            push_rect(quads, x0, ym, xm, y1, color);
        }
        '\u{259C}' => {
            // TL + TR + BR
            push_rect(quads, x0, y0, x1, ym, color);
            push_rect(quads, xm, ym, x1, y1, color);
        }
        '\u{259D}' => push_rect(quads, xm, y0, x1, ym, color), // TR
        '\u{259E}' => {
            // TR + BL
            push_rect(quads, xm, y0, x1, ym, color);
            push_rect(quads, x0, ym, xm, y1, color);
        }
        '\u{259F}' => {
            // TR + BL + BR
            push_rect(quads, xm, y0, x1, ym, color);
            push_rect(quads, x0, ym, x1, y1, color);
        }
        _ => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    None,
    Light,
    Heavy,
    Double,
}

/// Precomputed pixel-snapped stroke coordinates inside a single cell.
struct BoxMetrics {
    x0: Pixels,
    x1: Pixels,
    y0: Pixels,
    y1: Pixels,
    light: Pixels,
    // Light centerline band
    lx0: Pixels,
    lx1: Pixels,
    ly0: Pixels,
    ly1: Pixels,
    // Heavy centerline band
    hx0: Pixels,
    hx1: Pixels,
    hy0: Pixels,
    hy1: Pixels,
    // Double vertical pair (left bar and right bar)
    dx_l0: Pixels,
    dx_l1: Pixels,
    dx_r0: Pixels,
    dx_r1: Pixels,
    // Double horizontal pair (top bar and bottom bar)
    dy_t0: Pixels,
    dy_t1: Pixels,
    dy_b0: Pixels,
    dy_b1: Pixels,
    // Exact center point (for arcs & diagonals)
    mid_x: Pixels,
    mid_y: Pixels,
}

impl BoxMetrics {
    fn new(cell: Bounds<Pixels>, font_size: Pixels, scale: f32) -> Self {
        let x0 = cell.left();
        let x1 = cell.right();
        let y0 = cell.top();
        let y1 = cell.bottom();
        let w = x1 - x0;
        let h = y1 - y0;

        let light_phys = (f32::from(font_size) * 0.075 * scale).round().max(1.0);
        let heavy_phys = light_phys * 2.0;
        let w_phys = (f32::from(w) * scale).round().max(1.0);
        let h_phys = (f32::from(h) * scale).round().max(1.0);
        let max_gap_phys = (w_phys.min(h_phys) - 2.0 * light_phys).max(1.0);
        let gap_phys = light_phys.min(max_gap_phys).max(1.0);

        let light = px(light_phys / scale);
        let heavy = px(heavy_phys / scale);
        let gap = px(gap_phys / scale);

        let lx0 = snap_px(x0 + (w - light) * 0.5, scale);
        let lx1 = lx0 + light;
        let ly0 = snap_px(y0 + (h - light) * 0.5, scale);
        let ly1 = ly0 + light;

        let mid_x = (lx0 + lx1) * 0.5;
        let mid_y = (ly0 + ly1) * 0.5;

        let hx0 = snap_px(mid_x - heavy * 0.5, scale);
        let hx1 = hx0 + heavy;
        let hy0 = snap_px(mid_y - heavy * 0.5, scale);
        let hy1 = hy0 + heavy;

        let dbl_total = light * 2.0 + gap;
        let dx_l0 = snap_px(mid_x - dbl_total * 0.5, scale);
        let dx_l1 = dx_l0 + light;
        let dx_r0 = dx_l1 + gap;
        let dx_r1 = dx_r0 + light;

        let dy_t0 = snap_px(mid_y - dbl_total * 0.5, scale);
        let dy_t1 = dy_t0 + light;
        let dy_b0 = dy_t1 + gap;
        let dy_b1 = dy_b0 + light;

        Self {
            x0,
            x1,
            y0,
            y1,
            light,
            lx0,
            lx1,
            ly0,
            ly1,
            hx0,
            hx1,
            hy0,
            hy1,
            dx_l0,
            dx_l1,
            dx_r0,
            dx_r1,
            dy_t0,
            dy_t1,
            dy_b0,
            dy_b1,
            mid_x,
            mid_y,
        }
    }

    fn v_band(&self, style: Line) -> (Pixels, Pixels) {
        match style {
            Line::Heavy => (self.hx0, self.hx1),
            Line::Double => (self.dx_l0, self.dx_r1),
            Line::Light | Line::None => (self.lx0, self.lx1),
        }
    }

    fn h_band(&self, style: Line) -> (Pixels, Pixels) {
        match style {
            Line::Heavy => (self.hy0, self.hy1),
            Line::Double => (self.dy_t0, self.dy_b1),
            Line::Light | Line::None => (self.ly0, self.ly1),
        }
    }
}

/// Render Powerline and Powerline Extra separators (`U+E0B0..=U+E0BF`) aligned
/// flush to the full pixel-snapped terminal cell height so colored prompt
/// segments (Starship, Powerlevel10k, tmux, lualine) join without gaps.
fn emit_powerline(
    ch: char,
    cell: Bounds<Pixels>,
    color: Hsla,
    font_size: Pixels,
    scale: f32,
    paths: &mut Vec<(Path<Pixels>, Hsla)>,
) {
    // Quarter-ellipse cubic Bezier constant: 4/3 * (sqrt(2) - 1) ≈ 0.5522848.
    const KAPPA: f32 = 0.552_284_8;

    let x0 = cell.left();
    let x1 = cell.right();
    let y0 = cell.top();
    let y1 = cell.bottom();
    let mid_y = (y0 + y1) * 0.5;
    let rx = x1 - x0;
    let ry = (y1 - y0) * 0.5;
    let stroke_w = px((f32::from(font_size) * 0.075 * scale).round().max(1.0) / scale);

    let filled_tri = |a: gpui::Point<Pixels>, b: gpui::Point<Pixels>, c: gpui::Point<Pixels>| {
        let mut builder = PathBuilder::fill();
        builder.move_to(a);
        builder.line_to(b);
        builder.line_to(c);
        builder.close();
        builder.build().ok()
    };

    let stroke_polyline = |pts: &[gpui::Point<Pixels>]| {
        if pts.len() < 2 {
            return None;
        }
        let mut builder = PathBuilder::stroke(stroke_w);
        builder.move_to(pts[0]);
        for &pt in &pts[1..] {
            builder.line_to(pt);
        }
        builder.build().ok()
    };

    let path = match ch {
        //  Right-pointing solid triangle
        '\u{E0B0}' => filled_tri(point(x0, y0), point(x1, mid_y), point(x0, y1)),
        //  Right-pointing thin chevron
        '\u{E0B1}' => stroke_polyline(&[point(x0, y0), point(x1, mid_y), point(x0, y1)]),
        //  Left-pointing solid triangle
        '\u{E0B2}' => filled_tri(point(x1, y0), point(x0, mid_y), point(x1, y1)),
        //  Left-pointing thin chevron
        '\u{E0B3}' => stroke_polyline(&[point(x1, y0), point(x0, mid_y), point(x1, y1)]),
        //  Right-pointing solid half-pill cap
        '\u{E0B4}' => {
            let mut builder = PathBuilder::fill();
            builder.move_to(point(x0, y0));
            builder.cubic_bezier_to(
                point(x1, mid_y),
                point(x0 + rx * KAPPA, y0),
                point(x1, mid_y - ry * KAPPA),
            );
            builder.cubic_bezier_to(
                point(x0, y1),
                point(x1, mid_y + ry * KAPPA),
                point(x0 + rx * KAPPA, y1),
            );
            builder.close();
            builder.build().ok()
        }
        //  Right-pointing thin rounded separator
        '\u{E0B5}' => {
            let mut builder = PathBuilder::stroke(stroke_w);
            builder.move_to(point(x0, y0));
            builder.cubic_bezier_to(
                point(x1, mid_y),
                point(x0 + rx * KAPPA, y0),
                point(x1, mid_y - ry * KAPPA),
            );
            builder.cubic_bezier_to(
                point(x0, y1),
                point(x1, mid_y + ry * KAPPA),
                point(x0 + rx * KAPPA, y1),
            );
            builder.build().ok()
        }
        //  Left-pointing solid half-pill cap
        '\u{E0B6}' => {
            let mut builder = PathBuilder::fill();
            builder.move_to(point(x1, y0));
            builder.cubic_bezier_to(
                point(x0, mid_y),
                point(x1 - rx * KAPPA, y0),
                point(x0, mid_y - ry * KAPPA),
            );
            builder.cubic_bezier_to(
                point(x1, y1),
                point(x0, mid_y + ry * KAPPA),
                point(x1 - rx * KAPPA, y1),
            );
            builder.close();
            builder.build().ok()
        }
        //  Left-pointing thin rounded separator
        '\u{E0B7}' => {
            let mut builder = PathBuilder::stroke(stroke_w);
            builder.move_to(point(x1, y0));
            builder.cubic_bezier_to(
                point(x0, mid_y),
                point(x1 - rx * KAPPA, y0),
                point(x0, mid_y - ry * KAPPA),
            );
            builder.cubic_bezier_to(
                point(x1, y1),
                point(x0, mid_y + ry * KAPPA),
                point(x1 - rx * KAPPA, y1),
            );
            builder.build().ok()
        }
        //  Lower-left solid triangle
        '\u{E0B8}' => filled_tri(point(x0, y0), point(x1, y1), point(x0, y1)),
        //  /  Backslash thin separator
        '\u{E0B9}' | '\u{E0BF}' => stroke_polyline(&[point(x0, y0), point(x1, y1)]),
        //  Lower-right solid triangle
        '\u{E0BA}' => filled_tri(point(x1, y0), point(x1, y1), point(x0, y1)),
        //  /  Forward-slash thin separator
        '\u{E0BB}' | '\u{E0BD}' => stroke_polyline(&[point(x0, y1), point(x1, y0)]),
        //  Upper-left solid triangle
        '\u{E0BC}' => filled_tri(point(x0, y0), point(x1, y0), point(x0, y1)),
        //  Upper-right solid triangle
        '\u{E0BE}' => filled_tri(point(x0, y0), point(x1, y0), point(x1, y1)),
        _ => None,
    };
    if let Some(path) = path {
        paths.push((path, color));
    }
}

/// Render all 128 Unicode Box Drawing characters (`U+2500..=U+257F`).
fn emit_box_drawing(
    ch: char,
    cell: Bounds<Pixels>,
    color: Hsla,
    font_size: Pixels,
    scale: f32,
    quads: &mut Vec<PaintQuad>,
    paths: &mut Vec<(Path<Pixels>, Hsla)>,
) {
    let m = BoxMetrics::new(cell, font_size, scale);

    // Dashed lines (U+2504..=U+250B, U+254C..=U+254F)
    if let Some((dashes, vertical, heavy)) = dashed_line_spec(ch) {
        emit_dashed_line(&m, dashes, vertical, heavy, color, scale, quads);
        return;
    }

    // Rounded corners (U+256D..=U+2570) and diagonals (U+2571..=U+2573)
    match ch {
        '\u{256D}' | '\u{256E}' | '\u{256F}' | '\u{2570}' => {
            emit_rounded_corner(ch, &m, color, paths);
            return;
        }
        '\u{2571}' | '\u{2572}' | '\u{2573}' => {
            emit_diagonal(ch, &m, color, paths);
            return;
        }
        _ => {}
    }

    if let Some((left, right, up, down)) = box_arms(ch) {
        emit_arms(&m, left, right, up, down, color, quads);
    }
}

fn dashed_line_spec(ch: char) -> Option<(u8, bool, bool)> {
    Some(match ch {
        '\u{2504}' => (3, false, false), // ┄ light triple dash H
        '\u{2505}' => (3, false, true),  // ┅ heavy triple dash H
        '\u{2506}' => (3, true, false),  // ┆ light triple dash V
        '\u{2507}' => (3, true, true),   // ┇ heavy triple dash V
        '\u{2508}' => (4, false, false), // ┈ light quadruple dash H
        '\u{2509}' => (4, false, true),  // ┉ heavy quadruple dash H
        '\u{250A}' => (4, true, false),  // ┊ light quadruple dash V
        '\u{250B}' => (4, true, true),   // ┋ heavy quadruple dash V
        '\u{254C}' => (2, false, false), // ╌ light double dash H
        '\u{254D}' => (2, false, true),  // ╍ heavy double dash H
        '\u{254E}' => (2, true, false),  // ╎ light double dash V
        '\u{254F}' => (2, true, true),   // ╏ heavy double dash V
        _ => return None,
    })
}

fn emit_dashed_line(
    m: &BoxMetrics,
    dashes: u8,
    vertical: bool,
    heavy: bool,
    color: Hsla,
    scale: f32,
    quads: &mut Vec<PaintQuad>,
) {
    let min_px = px(1.0 / scale);
    let count = f32::from(dashes);
    // 65% duty cycle with symmetric 17.5% edge margins so gaps stay uniform
    // across adjacent cells.
    if vertical {
        let (x0, x1) = if heavy {
            (m.hx0, m.hx1)
        } else {
            (m.lx0, m.lx1)
        };
        let span = m.y1 - m.y0;
        for i in 0..dashes {
            let t0 = (f32::from(i) + 0.175) / count;
            let t1 = (f32::from(i) + 0.825) / count;
            let dy0 = snap_px(m.y0 + span * t0, scale).clamp(m.y0, m.y1);
            let dy1 = snap_px(m.y0 + span * t1, scale).max(dy0 + min_px).min(m.y1);
            push_rect(quads, x0, dy0, x1, dy1, color);
        }
    } else {
        let (y0, y1) = if heavy {
            (m.hy0, m.hy1)
        } else {
            (m.ly0, m.ly1)
        };
        let span = m.x1 - m.x0;
        for i in 0..dashes {
            let t0 = (f32::from(i) + 0.175) / count;
            let t1 = (f32::from(i) + 0.825) / count;
            let dx0 = snap_px(m.x0 + span * t0, scale).clamp(m.x0, m.x1);
            let dx1 = snap_px(m.x0 + span * t1, scale).max(dx0 + min_px).min(m.x1);
            push_rect(quads, dx0, y0, dx1, y1, color);
        }
    }
}

fn emit_rounded_corner(
    ch: char,
    m: &BoxMetrics,
    color: Hsla,
    paths: &mut Vec<(Path<Pixels>, Hsla)>,
) {
    // Quarter-circle cubic Bezier constant: 4/3 * (sqrt(2) - 1) ≈ 0.5522848.
    const KAPPA: f32 = 0.552_284_8;
    let r = ((m.x1 - m.mid_x).min(m.mid_x - m.x0))
        .min((m.y1 - m.mid_y).min(m.mid_y - m.y0))
        .max(px(0.));
    let k = r * KAPPA;

    let mut builder = PathBuilder::stroke(m.light);
    match ch {
        // ╭ down and right
        '\u{256D}' => {
            builder.move_to(point(m.x1, m.mid_y));
            builder.line_to(point(m.mid_x + r, m.mid_y));
            builder.cubic_bezier_to(
                point(m.mid_x, m.mid_y + r),
                point(m.mid_x + r - k, m.mid_y),
                point(m.mid_x, m.mid_y + r - k),
            );
            builder.line_to(point(m.mid_x, m.y1));
        }
        // ╮ down and left
        '\u{256E}' => {
            builder.move_to(point(m.x0, m.mid_y));
            builder.line_to(point(m.mid_x - r, m.mid_y));
            builder.cubic_bezier_to(
                point(m.mid_x, m.mid_y + r),
                point(m.mid_x - r + k, m.mid_y),
                point(m.mid_x, m.mid_y + r - k),
            );
            builder.line_to(point(m.mid_x, m.y1));
        }
        // ╯ up and left
        '\u{256F}' => {
            builder.move_to(point(m.x0, m.mid_y));
            builder.line_to(point(m.mid_x - r, m.mid_y));
            builder.cubic_bezier_to(
                point(m.mid_x, m.mid_y - r),
                point(m.mid_x - r + k, m.mid_y),
                point(m.mid_x, m.mid_y - r + k),
            );
            builder.line_to(point(m.mid_x, m.y0));
        }
        // ╰ up and right
        '\u{2570}' => {
            builder.move_to(point(m.x1, m.mid_y));
            builder.line_to(point(m.mid_x + r, m.mid_y));
            builder.cubic_bezier_to(
                point(m.mid_x, m.mid_y - r),
                point(m.mid_x + r - k, m.mid_y),
                point(m.mid_x, m.mid_y - r + k),
            );
            builder.line_to(point(m.mid_x, m.y0));
        }
        _ => return,
    }
    if let Ok(path) = builder.build() {
        paths.push((path, color));
    }
}

fn emit_diagonal(ch: char, m: &BoxMetrics, color: Hsla, paths: &mut Vec<(Path<Pixels>, Hsla)>) {
    let mut push_line = |a: gpui::Point<Pixels>, b: gpui::Point<Pixels>| {
        let mut builder = PathBuilder::stroke(m.light);
        builder.move_to(a);
        builder.line_to(b);
        if let Ok(path) = builder.build() {
            paths.push((path, color));
        }
    };
    match ch {
        '\u{2571}' => push_line(point(m.x0, m.y1), point(m.x1, m.y0)), // ╱
        '\u{2572}' => push_line(point(m.x0, m.y0), point(m.x1, m.y1)), // ╲
        '\u{2573}' => {
            push_line(point(m.x0, m.y1), point(m.x1, m.y0));
            push_line(point(m.x0, m.y0), point(m.x1, m.y1));
        }
        _ => {}
    }
}

/// Draw orthogonal `(left, right, up, down)` box-drawing arms with clean
/// mitered corners and open double-line intersections.
fn emit_arms(
    m: &BoxMetrics,
    left: Line,
    right: Line,
    up: Line,
    down: Line,
    color: Hsla,
    quads: &mut Vec<PaintQuad>,
) {
    let has_v = up != Line::None || down != Line::None;
    let has_h = left != Line::None || right != Line::None;
    let v_double = up == Line::Double || down == Line::Double;
    let h_double = left == Line::Double || right == Line::Double;

    let v_dom = match (up, down) {
        (Line::Double, _) | (_, Line::Double) => Line::Double,
        (Line::Heavy, _) | (_, Line::Heavy) => Line::Heavy,
        (Line::Light, _) | (_, Line::Light) => Line::Light,
        _ => Line::None,
    };
    let h_dom = match (left, right) {
        (Line::Double, _) | (_, Line::Double) => Line::Double,
        (Line::Heavy, _) | (_, Line::Heavy) => Line::Heavy,
        (Line::Light, _) | (_, Line::Light) => Line::Light,
        _ => Line::None,
    };
    let (jx0, jx1) = m.v_band(v_dom);
    let (jy0, jy1) = m.h_band(h_dom);

    // --- Horizontal arms ---
    if left == right && matches!(left, Line::Light | Line::Heavy) {
        let (y0, y1) = m.h_band(left);
        push_rect(quads, m.x0, y0, m.x1, y1, color);
    } else if left == Line::Double && right == Line::Double && !v_double {
        // Straight double horizontal (═, ╤, ╧, ╪): both bars run full cell width.
        push_rect(quads, m.x0, m.dy_t0, m.x1, m.dy_t1, color);
        push_rect(quads, m.x0, m.dy_b0, m.x1, m.dy_b1, color);
    } else {
        // Left arm
        match left {
            Line::None => {}
            Line::Light | Line::Heavy => {
                let (y0, y1) = m.h_band(left);
                let end_x = if v_double && right == Line::None {
                    m.dx_l1
                } else if has_v {
                    jx1
                } else if left == Line::Heavy {
                    m.hx1
                } else {
                    m.lx1
                };
                push_rect(quads, m.x0, y0, end_x, y1, color);
            }
            Line::Double => {
                // Top bar
                let top_end = if up == Line::Double {
                    m.dx_l1
                } else if up == Line::Light {
                    m.lx1
                } else if right == Line::Double {
                    // Continuous top outer bar across ╦
                    m.x1
                } else if down == Line::Double {
                    m.dx_r1
                } else {
                    m.lx1
                };
                push_rect(quads, m.x0, m.dy_t0, top_end, m.dy_t1, color);

                // Bottom bar
                let bot_end = if down == Line::Double {
                    m.dx_l1
                } else if down == Line::Light {
                    m.lx1
                } else if right == Line::Double {
                    // Continuous bottom outer bar across ╩
                    m.x1
                } else if up == Line::Double {
                    m.dx_r1
                } else {
                    m.lx1
                };
                push_rect(quads, m.x0, m.dy_b0, bot_end, m.dy_b1, color);
            }
        }

        // Right arm
        match right {
            Line::None => {}
            Line::Light | Line::Heavy => {
                let (y0, y1) = m.h_band(right);
                let start_x = if v_double && left == Line::None {
                    m.dx_r0
                } else if has_v {
                    jx0
                } else if right == Line::Heavy {
                    m.hx0
                } else {
                    m.lx0
                };
                push_rect(quads, start_x, y0, m.x1, y1, color);
            }
            Line::Double => {
                // Top bar (skip if already drawn end-to-end by left == Double above)
                if !(left == Line::Double && up == Line::None) {
                    let top_start = if up == Line::Double {
                        m.dx_r0
                    } else if up == Line::Light {
                        m.lx0
                    } else if down == Line::Double {
                        m.dx_l0
                    } else {
                        m.lx0
                    };
                    push_rect(quads, top_start, m.dy_t0, m.x1, m.dy_t1, color);
                }

                // Bottom bar (skip if already drawn end-to-end by left == Double above)
                if !(left == Line::Double && down == Line::None) {
                    let bot_start = if down == Line::Double {
                        m.dx_r0
                    } else if down == Line::Light {
                        m.lx0
                    } else if up == Line::Double {
                        m.dx_l0
                    } else {
                        m.lx0
                    };
                    push_rect(quads, bot_start, m.dy_b0, m.x1, m.dy_b1, color);
                }
            }
        }
    }

    // --- Vertical arms ---
    if up == down && matches!(up, Line::Light | Line::Heavy) {
        let (x0, x1) = m.v_band(up);
        push_rect(quads, x0, m.y0, x1, m.y1, color);
    } else if up == Line::Double && down == Line::Double && !h_double {
        // Straight double vertical (║, ╟, ╢, ╫): both bars run full cell height.
        push_rect(quads, m.dx_l0, m.y0, m.dx_l1, m.y1, color);
        push_rect(quads, m.dx_r0, m.y0, m.dx_r1, m.y1, color);
    } else {
        // Up arm
        match up {
            Line::None => {}
            Line::Light | Line::Heavy => {
                let (x0, x1) = m.v_band(up);
                let end_y = if h_double && down == Line::None {
                    m.dy_t1
                } else if has_h {
                    jy1
                } else if up == Line::Heavy {
                    m.hy1
                } else {
                    m.ly1
                };
                push_rect(quads, x0, m.y0, x1, end_y, color);
            }
            Line::Double => {
                // Left bar
                let left_end = if left == Line::Double {
                    m.dy_t1
                } else if left == Line::Light {
                    m.ly1
                } else if down == Line::Double {
                    // Continuous left outer bar across ╠
                    m.y1
                } else if right == Line::Double {
                    m.dy_b1
                } else {
                    m.ly1
                };
                push_rect(quads, m.dx_l0, m.y0, m.dx_l1, left_end, color);

                // Right bar
                let right_end = if right == Line::Double {
                    m.dy_t1
                } else if right == Line::Light {
                    m.ly1
                } else if down == Line::Double {
                    // Continuous right outer bar across ╣
                    m.y1
                } else if left == Line::Double {
                    m.dy_b1
                } else {
                    m.ly1
                };
                push_rect(quads, m.dx_r0, m.y0, m.dx_r1, right_end, color);
            }
        }

        // Down arm
        match down {
            Line::None => {}
            Line::Light | Line::Heavy => {
                let (x0, x1) = m.v_band(down);
                let start_y = if h_double && up == Line::None {
                    m.dy_b0
                } else if has_h {
                    jy0
                } else if down == Line::Heavy {
                    m.hy0
                } else {
                    m.ly0
                };
                push_rect(quads, x0, start_y, x1, m.y1, color);
            }
            Line::Double => {
                // Left bar (skip if already drawn end-to-end by up == Double above)
                if !(up == Line::Double && left == Line::None) {
                    let left_start = if left == Line::Double {
                        m.dy_b0
                    } else if left == Line::Light {
                        m.ly0
                    } else if right == Line::Double {
                        m.dy_t0
                    } else {
                        m.ly0
                    };
                    push_rect(quads, m.dx_l0, left_start, m.dx_l1, m.y1, color);
                }

                // Right bar (skip if already drawn end-to-end by up == Double above)
                if !(up == Line::Double && right == Line::None) {
                    let right_start = if right == Line::Double {
                        m.dy_b0
                    } else if right == Line::Light {
                        m.ly0
                    } else if left == Line::Double {
                        m.dy_t0
                    } else {
                        m.ly0
                    };
                    push_rect(quads, m.dx_r0, right_start, m.dx_r1, m.y1, color);
                }
            }
        }
    }
}

/// Map orthogonal Unicode Box Drawing characters to `(left, right, up, down)`.
fn box_arms(ch: char) -> Option<(Line, Line, Line, Line)> {
    use Line::{Double as D, Heavy as H, Light as L, None as N};
    Some(match ch {
        // Straight lines
        '\u{2500}' => (L, L, N, N), // ─
        '\u{2501}' => (H, H, N, N), // ━
        '\u{2502}' => (N, N, L, L), // │
        '\u{2503}' => (N, N, H, H), // ┃

        // Down and right corners
        '\u{250C}' => (N, L, N, L), // ┌
        '\u{250D}' => (N, H, N, L), // ┍
        '\u{250E}' => (N, L, N, H), // ┎
        '\u{250F}' => (N, H, N, H), // ┏

        // Down and left corners
        '\u{2510}' => (L, N, N, L), // ┐
        '\u{2511}' => (H, N, N, L), // ┑
        '\u{2512}' => (L, N, N, H), // ┒
        '\u{2513}' => (H, N, N, H), // ┓

        // Up and right corners
        '\u{2514}' => (N, L, L, N), // └
        '\u{2515}' => (N, H, L, N), // ┕
        '\u{2516}' => (N, L, H, N), // ┖
        '\u{2517}' => (N, H, H, N), // ┗

        // Up and left corners
        '\u{2518}' => (L, N, L, N), // ┘
        '\u{2519}' => (H, N, L, N), // ┙
        '\u{251A}' => (L, N, H, N), // ┚
        '\u{251B}' => (H, N, H, N), // ┛

        // Vertical and right tees
        '\u{251C}' => (N, L, L, L), // ├
        '\u{251D}' => (N, H, L, L), // ┝
        '\u{251E}' => (N, L, H, L), // ┞
        '\u{251F}' => (N, L, L, H), // ┟
        '\u{2520}' => (N, L, H, H), // ┠
        '\u{2521}' => (N, H, H, L), // ┡
        '\u{2522}' => (N, H, L, H), // ┢
        '\u{2523}' => (N, H, H, H), // ┣

        // Vertical and left tees
        '\u{2524}' => (L, N, L, L), // ┤
        '\u{2525}' => (H, N, L, L), // ┥
        '\u{2526}' => (L, N, H, L), // ┦
        '\u{2527}' => (L, N, L, H), // ┧
        '\u{2528}' => (L, N, H, H), // ┨
        '\u{2529}' => (H, N, H, L), // ┩
        '\u{252A}' => (H, N, L, H), // ┪
        '\u{252B}' => (H, N, H, H), // ┫

        // Down and horizontal tees
        '\u{252C}' => (L, L, N, L), // ┬
        '\u{252D}' => (H, L, N, L), // ┭
        '\u{252E}' => (L, H, N, L), // ┮
        '\u{252F}' => (H, H, N, L), // ┯
        '\u{2530}' => (L, L, N, H), // ┰
        '\u{2531}' => (H, L, N, H), // ┱
        '\u{2532}' => (L, H, N, H), // ┲
        '\u{2533}' => (H, H, N, H), // ┳

        // Up and horizontal tees
        '\u{2534}' => (L, L, L, N), // ┴
        '\u{2535}' => (H, L, L, N), // ┵
        '\u{2536}' => (L, H, L, N), // ┶
        '\u{2537}' => (H, H, L, N), // ┷
        '\u{2538}' => (L, L, H, N), // ┸
        '\u{2539}' => (H, L, H, N), // ┹
        '\u{253A}' => (L, H, H, N), // ┺
        '\u{253B}' => (H, H, H, N), // ┻

        // Vertical and horizontal crosses
        '\u{253C}' => (L, L, L, L), // ┼
        '\u{253D}' => (H, L, L, L), // ┽
        '\u{253E}' => (L, H, L, L), // ┾
        '\u{253F}' => (H, H, L, L), // ┿
        '\u{2540}' => (L, L, H, L), // ╀
        '\u{2541}' => (L, L, L, H), // ╁
        '\u{2542}' => (L, L, H, H), // ╂
        '\u{2543}' => (H, L, H, L), // ╃
        '\u{2544}' => (L, H, H, L), // ╄
        '\u{2545}' => (H, L, L, H), // ╅
        '\u{2546}' => (L, H, L, H), // ╆
        '\u{2547}' => (H, H, H, L), // ╇
        '\u{2548}' => (H, H, L, H), // ╈
        '\u{2549}' => (H, L, H, H), // ╉
        '\u{254A}' => (L, H, H, H), // ╊
        '\u{254B}' => (H, H, H, H), // ╋

        // Double and mixed single/double lines
        '\u{2550}' => (D, D, N, N), // ═
        '\u{2551}' => (N, N, D, D), // ║
        '\u{2552}' => (N, D, N, L), // ╒
        '\u{2553}' => (N, L, N, D), // ╓
        '\u{2554}' => (N, D, N, D), // ╔
        '\u{2555}' => (D, N, N, L), // ╕
        '\u{2556}' => (L, N, N, D), // ╖
        '\u{2557}' => (D, N, N, D), // ╗
        '\u{2558}' => (N, D, L, N), // ╘
        '\u{2559}' => (N, L, D, N), // ╙
        '\u{255A}' => (N, D, D, N), // ╚
        '\u{255B}' => (D, N, L, N), // ╛
        '\u{255C}' => (L, N, D, N), // ╜
        '\u{255D}' => (D, N, D, N), // ╝
        '\u{255E}' => (N, D, L, L), // ╞
        '\u{255F}' => (N, L, D, D), // ╟
        '\u{2560}' => (N, D, D, D), // ╠
        '\u{2561}' => (D, N, L, L), // ╡
        '\u{2562}' => (L, N, D, D), // ╢
        '\u{2563}' => (D, N, D, D), // ╣
        '\u{2564}' => (D, D, N, L), // ╤
        '\u{2565}' => (L, L, N, D), // ╥
        '\u{2566}' => (D, D, N, D), // ╦
        '\u{2567}' => (D, D, L, N), // ╧
        '\u{2568}' => (L, L, D, N), // ╨
        '\u{2569}' => (D, D, D, N), // ╩
        '\u{256A}' => (D, D, L, L), // ╪
        '\u{256B}' => (L, L, D, D), // ╫
        '\u{256C}' => (D, D, D, D), // ╬

        // Half lines and light/heavy transitions
        '\u{2574}' => (L, N, N, N), // ╴
        '\u{2575}' => (N, N, L, N), // ╵
        '\u{2576}' => (N, L, N, N), // ╶
        '\u{2577}' => (N, N, N, L), // ╷
        '\u{2578}' => (H, N, N, N), // ╸
        '\u{2579}' => (N, N, H, N), // ╹
        '\u{257A}' => (N, H, N, N), // ╺
        '\u{257B}' => (N, N, N, H), // ╻
        '\u{257C}' => (L, H, N, N), // ╼
        '\u{257D}' => (N, N, L, H), // ╽
        '\u{257E}' => (H, L, N, N), // ╾
        '\u{257F}' => (N, N, H, L), // ╿
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::hsla;

    fn sample_cell() -> Bounds<Pixels> {
        let grid = CellGrid {
            origin: point(px(10.0), px(20.0)),
            em: px(9.0),
            line_height: px(22.0),
            scale: 2.0,
        };
        grid.cell_bounds(0, 0, 1)
    }

    #[test]
    fn adjacent_snapped_cells_share_exact_edges() {
        let grid = CellGrid {
            origin: point(px(3.3), px(5.7)),
            em: px(7.175),
            line_height: px(18.0),
            scale: 2.0,
        };
        let c00 = grid.cell_bounds(0, 0, 1);
        let c01 = grid.cell_bounds(0, 1, 1);
        let c10 = grid.cell_bounds(1, 0, 1);
        assert_eq!(c00.right(), c01.left());
        assert_eq!(c00.bottom(), c10.top());
    }

    #[test]
    fn half_blocks_partition_full_cell_without_gap_or_bleed() {
        let cell = sample_cell();
        let fg = hsla(0.5, 0.8, 0.5, 1.0);
        let mut upper = Vec::new();
        let mut lower = Vec::new();
        let mut paths = Vec::new();

        assert!(emit_procedural_glyph(
            '▀',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut upper,
            &mut paths
        ));
        assert!(emit_procedural_glyph(
            '▄',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut lower,
            &mut paths
        ));
        assert_eq!(upper.len(), 1);
        assert_eq!(lower.len(), 1);
        assert_eq!(upper[0].bounds.top(), cell.top());
        assert_eq!(upper[0].bounds.bottom(), lower[0].bounds.top());
        assert_eq!(lower[0].bounds.bottom(), cell.bottom());
        assert_eq!(upper[0].bounds.left(), cell.left());
        assert_eq!(upper[0].bounds.right(), cell.right());
        assert_eq!(lower[0].bounds.left(), cell.left());
        assert_eq!(lower[0].bounds.right(), cell.right());
    }

    #[test]
    fn vertical_half_blocks_partition_full_cell() {
        let cell = sample_cell();
        let fg = hsla(0.2, 0.8, 0.5, 1.0);
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut paths = Vec::new();

        assert!(emit_procedural_glyph(
            '▌',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut left,
            &mut paths
        ));
        assert!(emit_procedural_glyph(
            '▐',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut right,
            &mut paths
        ));
        assert_eq!(left[0].bounds.left(), cell.left());
        assert_eq!(left[0].bounds.right(), right[0].bounds.left());
        assert_eq!(right[0].bounds.right(), cell.right());
        assert_eq!(left[0].bounds.top(), cell.top());
        assert_eq!(left[0].bounds.bottom(), cell.bottom());
    }

    #[test]
    fn every_block_and_box_drawing_codepoint_emits_geometry() {
        let cell = sample_cell();
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        for cp in 0x2500u32..=0x259Fu32 {
            let ch = char::from_u32(cp).unwrap();
            let mut quads = Vec::new();
            let mut paths = Vec::new();
            assert!(
                emit_procedural_glyph(ch, cell, fg, px(15.0), 2.0, &mut quads, &mut paths),
                "U+{cp:04X} ({ch}) was not handled"
            );
            assert!(
                !quads.is_empty() || !paths.is_empty(),
                "U+{cp:04X} ({ch}) emitted no geometry"
            );
            for q in &quads {
                assert!(
                    q.bounds.left() >= cell.left()
                        && q.bounds.right() <= cell.right()
                        && q.bounds.top() >= cell.top()
                        && q.bounds.bottom() <= cell.bottom(),
                    "U+{cp:04X} ({ch}) quad {:?} escaped cell {:?}",
                    q.bounds,
                    cell
                );
            }
        }
    }

    #[test]
    fn vertical_bar_spans_full_cell_height() {
        let cell = sample_cell();
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let mut quads = Vec::new();
        let mut paths = Vec::new();
        assert!(emit_procedural_glyph(
            '│',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut quads,
            &mut paths
        ));
        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].bounds.top(), cell.top());
        assert_eq!(quads[0].bounds.bottom(), cell.bottom());
    }

    #[test]
    fn double_cross_leaves_center_open() {
        let cell = sample_cell();
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let mut quads = Vec::new();
        let mut paths = Vec::new();
        assert!(emit_procedural_glyph(
            '╬',
            cell,
            fg,
            px(15.0),
            2.0,
            &mut quads,
            &mut paths
        ));
        let center = cell.center();
        for q in &quads {
            assert!(
                !q.bounds.contains(&center),
                "╬ quad {:?} should not fill center {:?}",
                q.bounds,
                center
            );
        }
    }

    #[test]
    fn every_powerline_separator_emits_path() {
        let cell = sample_cell();
        let fg = hsla(0.1, 0.9, 0.5, 1.0);
        for cp in 0xE0B0u32..=0xE0BFu32 {
            let ch = char::from_u32(cp).unwrap();
            let mut quads = Vec::new();
            let mut paths = Vec::new();
            assert!(
                emit_procedural_glyph(ch, cell, fg, px(15.0), 2.0, &mut quads, &mut paths),
                "U+{cp:04X} was not handled"
            );
            assert!(!paths.is_empty(), "U+{cp:04X} emitted no path geometry");
        }
    }

    #[test]
    fn non_separator_nerd_font_icons_pass_through_to_font_shaper() {
        let cell = sample_cell();
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let mut quads = Vec::new();
        let mut paths = Vec::new();
        // Git branch (U+E0A0 / U+F418), clock (U+F43A), Linux logo (U+F313), Material (U+F062C)
        for ch in ['\u{E0A0}', '\u{F313}', '\u{F418}', '\u{F43A}', '\u{F062C}'] {
            assert!(!emit_procedural_glyph(
                ch,
                cell,
                fg,
                px(15.0),
                2.0,
                &mut quads,
                &mut paths
            ));
        }
        assert!(quads.is_empty());
        assert!(paths.is_empty());
    }

    #[test]
    fn regular_ascii_not_intercepted() {
        let cell = sample_cell();
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let mut quads = Vec::new();
        let mut paths = Vec::new();
        for ch in [' ', 'A', '0', '|', '-', '_'] {
            assert!(!emit_procedural_glyph(
                ch,
                cell,
                fg,
                px(15.0),
                2.0,
                &mut quads,
                &mut paths
            ));
        }
        assert!(quads.is_empty());
        assert!(paths.is_empty());
    }
}
