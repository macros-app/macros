//! Shared GPUI painting helpers for surface elements (`GridElement`, `HexElement`).

use gpui::{Bounds, Font, Hsla, PaintQuad, Pixels, TextRun, Window, point, px, size};

use crate::element::LineX;

/// Build a single unstyled [`TextRun`] of `len` bytes.
pub(super) fn run(len: usize, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    }
}

/// Measure one monospace character advance (`"0"`) in `font` at `font_size`.
pub(super) fn char_advance(window: &mut Window, font: &Font, font_size: Pixels) -> f32 {
    let r = [run(1, font, Hsla::default())];
    let shaped = window.text_system().shape_line("0".into(), font_size, &r);
    f32::from(shaped.x_for_index(1)).max(1.0)
}

/// Convenience pixel-space [`Bounds`] builder.
pub(super) fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(x), px(y)),
        size: size(px(w.max(0.0)), px(h.max(0.0))),
    }
}

/// Push four solid quads forming a rectangle outline `t` px thick.
pub(super) fn push_border(
    out: &mut Vec<PaintQuad>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    t: f32,
    color: Hsla,
) {
    out.push(PaintQuad::new(rect(x, y, w, t)).background(color));
    out.push(PaintQuad::new(rect(x, y + h - t, w, t)).background(color));
    out.push(PaintQuad::new(rect(x, y, t, h)).background(color));
    out.push(PaintQuad::new(rect(x + w - t, y, t, h)).background(color));
}
