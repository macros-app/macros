//! A soft-wrapped, shaped line, adapted to the geometry queries the editor makes.
//!
//! gpui-ce 0.3 replaced the old `WrappedLine` (an unwrapped glyph run plus wrap
//! boundaries) with [`ShapedText`], which is backed by the platform text layout
//! and answers caret and hit-test queries itself. This wrapper keeps the small
//! API the editor's renderer, hit-testing and IME code were written against:
//! row count, row starts, caret positions and paint. All indices are byte
//! indices into the shaped (display) text.

use gpui::{
    App, Bounds, CaretPosition, LineLayout as GpuiLineLayout, Pixels, Point, ShapedText, Size,
    TextAlign, Window, px, size,
};

/// The shaped display text of one buffer line, possibly spanning several
/// visual rows when word-wrap is on. `Default` is an empty one-row line.
#[derive(Default)]
pub struct WrappedLine(Option<ShapedText>);

impl From<ShapedText> for WrappedLine {
    fn from(shaped: ShapedText) -> Self {
        Self(Some(shaped))
    }
}

impl WrappedLine {
    /// Length of the shaped text in UTF-8 bytes.
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |s| s.len())
    }

    /// Number of visual rows (at least one).
    pub fn row_count(&self) -> usize {
        self.0.as_ref().map_or(1, |s| s.line_count().max(1))
    }

    /// Byte index where each visual row after the first begins.
    pub fn row_starts(&self) -> Vec<usize> {
        self.0.as_ref().map_or_else(Vec::new, |s| {
            s.visual_lines()
                .iter()
                .skip(1)
                .map(|row| row.text_range.start)
                .collect()
        })
    }

    /// Size of the whole line, each visual row `line_height` tall.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        match &self.0 {
            Some(s) => {
                let mut sz = s.size(line_height);
                sz.height = line_height * self.row_count() as f32;
                sz
            }
            None => size(px(0.), line_height),
        }
    }

    /// Top-left of the caret before `index`. On a soft-wrap boundary the caret
    /// sits at the start of the following row. `None` past the end.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        match &self.0 {
            Some(s) => s.visual_position_for_byte_index(index, line_height),
            None => (index == 0).then(Point::default),
        }
    }

    /// The x of the caret at `index` within its row. `upstream` attaches the
    /// caret to the cluster *before* `index`, so an index on a wrap boundary
    /// resolves to the end of the earlier row instead of the start of the next.
    pub fn caret_x(&self, index: usize, upstream: bool, line_height: Pixels) -> Pixels {
        let Some(s) = &self.0 else {
            return px(0.);
        };
        let caret = if upstream {
            CaretPosition::attached_to_previous_cluster(index)
        } else {
            CaretPosition::attached_to_next_cluster(index)
        };
        s.visual_position_for_caret(caret, line_height)
            .map_or(px(0.), |p| p.x)
    }

    /// The byte index closest to a point local to the line's top-left. `Err`
    /// when the point is outside every row; both variants carry an index.
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        match &self.0 {
            Some(s) => s.closest_byte_index_for_pixel_point(position, line_height),
            None => Err(0),
        }
    }

    /// Paint the glyphs and decorations, left-aligned at `origin`.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Result<()> {
        match &self.0 {
            Some(s) => s.paint(origin, line_height, align, bounds, window, cx),
            None => Ok(()),
        }
    }

    /// Paint the run background colors (call before [`Self::paint`]).
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Result<()> {
        match &self.0 {
            Some(s) => s.paint_background(origin, line_height, align, bounds, window, cx),
            None => Ok(()),
        }
    }
}

/// `x_for_index` for a single shaped row ([`gpui::ShapedLine`] derefs to
/// gpui's `LineLayout`): the x of the caret before `index`, or the line's full
/// width at or past its end. gpui 0.2 had this as an inherent method.
pub trait LineX {
    fn x_for_index(&self, index: usize) -> Pixels;
}

impl LineX for GpuiLineLayout {
    fn x_for_index(&self, index: usize) -> Pixels {
        if index >= self.len {
            return self.width;
        }
        self.platform_layout
            .caret_bounds(CaretPosition::attached_to_next_cluster(index), px(0.))
            .map_or(self.width, |b| b.origin.x)
    }
}
