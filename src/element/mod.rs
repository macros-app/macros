use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, Bounds, ContentMask, Corners, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, Font, FontStyle, FontWeight, GlobalElementId, Hitbox, Hsla, InspectorElementId,
    LayoutId, PaintQuad, Pixels, Point, RenderImage, ShapedLine, SharedString, Style, TextAlign,
    TextRun, TransformationMatrix, UnderlineStyle, Window, point, prelude::*, px, relative, size,
};

use crate::editor::{BlockSel, CompletionView, Editor};
use crate::theme::{Theme, rgb, rgba};
use highlights::highlight::HlSpan;

mod decorations;
mod gutter;
mod line_map;
mod popup;
mod runs;
mod terminal;
mod terminal_glyphs;
#[cfg(test)]
mod tests;
mod wrapped;

use decorations::{
    CursorCfg, layout_cursor, layout_decorations, layout_extra_cursors, push_range_quads,
    scrollbar_thumb,
};
use gutter::{DiagnosticColors, GutterCfg, layout_gutter};
pub use line_map::LineLayout;
pub(crate) use line_map::range_to_display;
use line_map::{
    char_col_byte_in, display_end, expand_tab_runs, expand_tabs, ghost_to_display,
    inject_ghost_run, punch_runs, remove_holes, tabs_to_display, to_display,
};
#[cfg(test)]
use line_map::{from_display, ghost_from_display, tabs_from_display};
pub(crate) use popup::{PopupLayout, build_popup};
use runs::{ghost_run, line_runs, plain_run};
pub use terminal::TerminalElement;
pub(crate) use wrapped::{LineX, WrappedLine};

/// Horizontal padding on each side of the line-number gutter.
const GUTTER_PAD: Pixels = px(8.);
/// Width of the overlay scroll-bar track/thumb on the pane's right edge.
const SCROLLBAR_WIDTH: Pixels = px(6.);
/// Minimum height of the scroll-bar thumb so it stays grabbable on long buffers.
const SCROLLBAR_MIN_THUMB: f32 = 24.0;
/// Alpha multiplier applied to a block cursor so the glyph under it stays legible.
const BLOCK_CURSOR_ALPHA: f32 = 0.5;
/// File-tree icon size as a fraction of the line height.
const ICON_SCALE: f32 = 0.68;
/// Diameter of a diagnostic gutter dot.
const DIAG_DOT: f32 = 7.0;

/// Track + thumb quads for the overlay scroll bar on a pane's right edge,
/// with pill-rounded ends (`radius = width / 2`).
fn scrollbar_quads(
    bounds: Bounds<Pixels>,
    viewport_h: f32,
    thumb_y: f32,
    thumb_h: f32,
    track_color: Hsla,
    thumb_color: Hsla,
) -> [PaintQuad; 2] {
    let sb_w = SCROLLBAR_WIDTH;
    let radius = Corners::all(sb_w / 2.0);
    let x1 = bounds.right();
    let x0 = x1 - sb_w;
    let track = PaintQuad::new(Bounds::from_corners(
        point(x0, bounds.top()),
        point(x1, bounds.top() + px(viewport_h)),
    ))
    .background(track_color)
    .corner_radii(radius);
    let thumb_top = bounds.top() + px(thumb_y);
    let thumb = PaintQuad::new(Bounds::from_corners(
        point(x0, thumb_top),
        point(x1, thumb_top + px(thumb_h)),
    ))
    .background(thumb_color)
    .corner_radii(radius);
    [track, thumb]
}

/// The custom GPUI element that draws the buffer. GPUI ships no multi-line text
/// widget, so we shape and paint each visible line ourselves, register the
/// editor as the platform input handler, and clip to the viewport.
pub struct EditorElement {
    pub editor: Entity<Editor>,
    /// Which window pane this element draws.
    pub pane: usize,
}

pub struct PrepaintState {
    lines: Vec<LineLayout>,
    cursor: Option<PaintQuad>,
    /// Full-width background band behind the cursor's line (Emacs `hl-line-mode`).
    hl_line: Option<PaintQuad>,
    /// Optional 1px vertical column ruler at `fill-column` (`fill-column-indicator`).
    fill_column_ruler: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
    /// Background highlight quads for the active search query's matches.
    search: Vec<PaintQuad>,
    /// Background highlight quads for the bracket at point and its match
    /// (Emacs `show-paren-mode`).
    paren: Vec<PaintQuad>,
    /// Scroll-bar track + thumb quads (Emacs scroll-bar-mode), right edge.
    scrollbar: Vec<PaintQuad>,
    /// Per-line SVG icons (file tree): (bounds, asset path, tint color).
    icons: Vec<(Bounds<Pixels>, SharedString, Hsla)>,
    /// Inline raster images (Org / LaTeX preview): (bounds, decoded bitmap).
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    /// Squiggle/underline quads for LSP diagnostics.
    diagnostics: Vec<PaintQuad>,
    /// git-gutter (diff-hl) change markers, painted at the gutter's far-left
    /// edge: full-height bars for added/modified lines, a short top-edge bar
    /// where lines were deleted.
    git_gutter: Vec<PaintQuad>,
    /// The completion popup overlay, if open.
    popup: Option<PopupLayout>,
    /// Left edge of the text area (past the line-number gutter, if any).
    text_left: Pixels,
    /// Where line text is painted: `text_left` shifted by the horizontal scroll
    /// (equal to `text_left` when word-wrap is on, since h-scroll is then 0).
    line_x: Pixels,
    /// One monospace character's advance, reported to the editor for h-scroll.
    char_width: Pixels,
    /// Shaped line-number labels + where to paint them (in the gutter).
    gutter: Vec<(ShapedLine, Point<Pixels>)>,
    /// Fold chevrons painted in the gutter: (bounds, asset path, tint color).
    fold_chevrons: Vec<(Bounds<Pixels>, SharedString, Hsla)>,
    /// Clickable region + line for each fold chevron, reported to the editor so a
    /// gutter click toggles the right fold.
    fold_hitboxes: Vec<crate::editor::FoldHitbox>,
    /// gpui hitboxes over the chevrons, so the pointer becomes a hand on hover
    /// (set during paint via `set_cursor_style`).
    fold_cursors: Vec<Hitbox>,
    /// Shaped virtual suffix text (inlay/blame) + where to paint it.
    virtual_text: Vec<(ShapedLine, Point<Pixels>)>,
    /// avy jump hints: a background quad + shaped label, painted on top of the
    /// text at a byte position (e.g. "a", "sd"). One per visible candidate.
    avy: Vec<(PaintQuad, ShapedLine, Point<Pixels>)>,
    /// Secondary cursor carets (multiple-cursors), painted like the primary one.
    extra_cursors: Vec<PaintQuad>,
    /// The primary cursor's top, relative to the viewport top (may be negative or
    /// past the bottom under wrapping). Fed back to the editor so it can follow the
    /// cursor against the real painted geometry. `None` when the cursor isn't laid
    /// out (e.g. scrolled fully off, or this isn't the selected pane).
    cursor_rel_y: Option<Pixels>,
    /// Exact `(buffer_line, extra_wrap_rows)` measured by `shape_text` for each
    /// soft-wrapped line laid out this frame, fed back into the pane's wrap cache.
    measured_wraps: Vec<(usize, u16)>,
    /// Extra vertical bleed (px) above `bounds.top()` so scrolled buffer lines
    /// paint smoothly underneath the overlaid frosted Liquid Glass pane header.
    top_bleed: Pixels,
}

/// Per-line geometry shared by the prepaint helpers: which buffer line it is,
/// where it sits, its byte range, and the display-text mapping (`holes`)
/// needed to position anything within it.
struct LineCtx<'a> {
    /// Buffer line index.
    i: usize,
    /// Byte range of the line in the buffer (line break excluded).
    range: Range<usize>,
    /// The shaped, soft-wrapped display text.
    wrapped: &'a WrappedLine,
    /// Hidden byte ranges spliced out of the display text (line-relative).
    holes: &'a [(usize, usize)],
    /// Y offset of the line's top relative to the element origin.
    top: Pixels,
    /// Painted height of the line (rows it occupies × line height).
    line_h: Pixels,
    /// Window-space top-left of the glyphs (indent, scroll, and any scaled-
    /// heading centering already applied); `.y` is the content top.
    line_origin: Point<Pixels>,
    /// Uniform row height used for positioning within the line.
    line_height: Pixels,
    /// Ghost text spliced into the display text at `(display index, byte len)`
    /// — see [`LineLayout::ghost`].
    ghost: Option<(usize, usize)>,
    /// Tab expansions applied after `holes` and `ghost` — see [`LineLayout::tabs`].
    tabs: &'a [(usize, usize)],
}

impl LineCtx<'_> {
    /// Display index of an absolute buffer offset at or after the line start.
    fn disp(&self, offset: usize) -> usize {
        tabs_to_display(
            ghost_to_display(
                to_display(offset.saturating_sub(self.range.start), self.holes),
                self.ghost,
            ),
            self.tabs,
        )
    }

    /// Whether ghost text is anchored at `offset` (checked in pre-tab display
    /// coordinates, matching how `ghost`'s insertion index is stored).
    fn ghost_at(&self, offset: usize) -> bool {
        self.ghost.is_some_and(|(at, _)| {
            to_display(offset.saturating_sub(self.range.start), self.holes) == at
        })
    }

    /// Display index just past *everything* on the line, including ghost text
    /// anchored at end of line — `disp(range.end)` stops before such a ghost
    /// (an index at the anchor is point, which renders before it), so virtual
    /// suffixes placed there would overlap the suggestion.
    fn disp_end(&self) -> usize {
        tabs_to_display(
            display_end(
                to_display(self.range.end - self.range.start, self.holes),
                self.ghost,
            ),
            self.tabs,
        )
    }

    /// Emit background quads for the absolute byte range `[s, e)` where it
    /// overlaps this line — the shared body of the selection / search / paren
    /// / diagnostic highlights.
    fn push_range(
        &self,
        out: &mut Vec<PaintQuad>,
        s: usize,
        e: usize,
        color: Hsla,
        min_width: Pixels,
    ) {
        if s > self.range.end || e < self.range.start {
            return;
        }
        push_range_quads(
            out,
            self.wrapped,
            self.disp(s.max(self.range.start)),
            self.disp(e.min(self.range.end)),
            self.line_origin,
            self.line_height,
            color,
            min_width,
        );
    }
}

/// The per-frame accumulators the per-line helpers append into, drained into
/// [`PrepaintState`] once the line loop finishes.
#[derive(Default)]
struct Accum {
    selections: Vec<PaintQuad>,
    search: Vec<PaintQuad>,
    paren: Vec<PaintQuad>,
    diagnostics: Vec<PaintQuad>,
    git_gutter: Vec<PaintQuad>,
    icons: Vec<(Bounds<Pixels>, SharedString, Hsla)>,
    avy: Vec<(PaintQuad, ShapedLine, Point<Pixels>)>,
    extra_cursors: Vec<PaintQuad>,
    gutter: Vec<(ShapedLine, Point<Pixels>)>,
    fold_chevrons: Vec<(Bounds<Pixels>, SharedString, Hsla)>,
    fold_hitboxes: Vec<crate::editor::FoldHitbox>,
    fold_cursors: Vec<Hitbox>,
    virtual_text: Vec<(ShapedLine, Point<Pixels>)>,
    lines: Vec<LineLayout>,
    /// The primary cursor's quad (`None` when blinked off or not laid out).
    cursor: Option<PaintQuad>,
    hl_line: Option<PaintQuad>,
    /// The primary cursor's origin (also the completion-popup anchor, tracked
    /// even when blinked off).
    cursor_px: Option<Point<Pixels>>,
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
}

/// The theme colors a frame paints with, resolved once per prepaint (like
/// [`DiagnosticColors`]), each with a fixed fallback for themes that don't
/// define its face.
#[derive(Clone, Copy)]
struct FrameColors {
    cursor: Hsla,
    region: Hsla,
    /// Helix multiple selections: each secondary selection paints a dimmer
    /// span, and its caret a dimmer cursor, so the primary stays distinct.
    secondary_region: Hsla,
    secondary_cursor: Hsla,
    search: Hsla,
    paren: Hsla,
    hl_line: Hsla,
    line_number: Hsla,
    line_number_current: Hsla,
    fill_column_indicator: Hsla,
    git_added: Hsla,
    git_modified: Hsla,
    git_removed: Hsla,
}

impl FrameColors {
    /// `text` is the frame's foreground, the line numbers' last fallback.
    fn resolve(theme: &Theme, text: Hsla) -> Self {
        let cursor = theme.color("cursor", rgb(0x528bff));
        let region = theme.color("region", rgba(0x3a5fcd55));
        // Themes can set the secondary colors explicitly; otherwise derive
        // them from the primary region/cursor by knocking the alpha down.
        let dimmed = |mut c: Hsla, by: f32| {
            c.alpha *= by;
            c
        };
        FrameColors {
            cursor,
            region,
            secondary_region: theme.color("secondary-region", dimmed(region, 0.6)),
            secondary_cursor: theme.color("secondary-cursor", dimmed(cursor, 0.7)),
            search: theme.color("search", rgba(0xffc83d66)),
            paren: theme.color("show-paren", rgba(0x5fafef66)),
            hl_line: theme.color("hl-line", rgba(0xffffff10)),
            line_number: theme.color("line-number", theme.color("dim", text)),
            line_number_current: theme.color(
                "line-number-current",
                theme.color("line-number", theme.color("dim", text)),
            ),
            fill_column_indicator: theme.color(
                "fill-column-indicator",
                theme.color("border", rgba(0x88888833)),
            ),
            git_added: theme.color("magit-gutter-added", rgb(0x6cae3e)),
            git_modified: theme.color("magit-gutter-modified", rgb(0xc7a23a)),
            git_removed: theme.color("magit-gutter-removed", rgb(0xc1574b)),
        }
    }
}

/// Everything [`FrameCtx::layout_line`] needs about the frame being laid out,
/// resolved once per prepaint: the editor state for this pane, fonts and
/// geometry, colors, and the visible-range highlight data.
struct FrameCtx<'a> {
    editor: &'a Editor,
    pane: usize,
    selected: bool,
    buffer: &'a crate::buffer::Buffer,
    /// The pane buffer's narrowing (accessible byte range), if any.
    narrow: Option<std::ops::Range<usize>>,
    theme: &'a Theme,
    colors: FrameColors,
    text_color: Hsla,
    font: Font,
    font_size: Pixels,
    /// One monospace character's advance.
    em: Pixels,
    line_height: Pixels,
    bounds: Bounds<Pixels>,
    text_left: Pixels,
    /// `text_left` shifted by the horizontal scroll.
    text_x: Pixels,
    wrap_width: Option<Pixels>,
    scales: bool,
    images: bool,
    line_numbers: bool,
    hl_line: bool,
    cursor: usize,
    selection: Range<usize>,
    /// `(top_row, bottom_row, left, right_exclusive, display)`: a column-block
    /// highlight; `display` means the columns are display columns (tabs, wide
    /// chars) rather than character columns.
    block_sel: Option<(usize, usize, usize, usize, bool)>,
    /// Tab width for display-column `block_sel`s.
    tab_width: usize,
    extra_selections: Vec<(usize, usize)>,
    extra_cursor_positions: Vec<usize>,
    search: Vec<Range<usize>>,
    paren: Vec<Range<usize>>,
    highlights: Vec<HlSpan>,
    overlay_faces: &'a [(Range<usize>, SharedString)],
    ghost: Option<(usize, &'a str)>,
    ghost_first: &'a str,
    ghost_tail: Vec<&'a str>,
    ghost_color: Hsla,
    diagnostics: Vec<crate::lsp::Diagnostic>,
    diff_marks: &'a std::collections::HashMap<usize, crate::editor::DiffMark>,
    gutter_dots: &'a std::collections::HashMap<usize, SharedString>,
    diag_colors: DiagnosticColors,
    gutter: GutterCfg,
    cursor_cfg: CursorCfg,
}

impl FrameCtx<'_> {
    /// Lay out buffer line `i` with its top at `y` (advanced past the line,
    /// its ghost continuation rows and its inline image): shape it and collect
    /// its gutter, cursor, highlight and decoration output into `acc`.
    fn layout_line(&self, i: usize, y: &mut Pixels, acc: &mut Accum, window: &mut Window) {
        let lh = f32::from(self.line_height);
        let (mut range, mut text) = self.buffer.line(i);
        // A narrowing's boundary lines show only their accessible part.
        // `clip` is how many bytes that cut off the line's start.
        let (mut clipped, mut clip) = (false, 0);
        if let Some(n) = &self.narrow {
            let s = range.start.max(n.start).min(range.end);
            let e = range.end.min(n.end).max(s);
            if (s..e) != range {
                (clipped, clip) = (true, s - range.start);
                text = text[clip..e - range.start].to_string();
                range = s..e;
            }
        }
        let top = *y;

        // `overlay-hide` ranges intersecting this line, made line-relative and
        // restricted to char boundaries; spliced out before shaping so the
        // stars (etc.) collapse. Empty for almost every line. The line the
        // cursor sits on is revealed in full (Emacs-style) so hidden markup —
        // e.g. Org's leading stars — is visible and editable while point is
        // there; moving off the line re-hides it on the next frame.
        //
        // Selected pane only: `overlay-hide` ranges live on the *active*
        // buffer (`line_holes` reads `self.buffer`/`self.overlays`), so a
        // non-selected pane must not consult them — its rows index a different,
        // possibly longer buffer (e.g. a tall dired-sidebar tree beside a short
        // file), which would index the active buffer past its end. Matches the
        // `selected` gating on `overlay_faces` and the cursor-line reveal below.
        let mut holes = if self.selected {
            self.editor.line_holes(i)
        } else {
            Vec::new()
        };
        if clipped {
            holes = holes
                .into_iter()
                .map(|(s, e)| {
                    (
                        s.saturating_sub(clip),
                        e.saturating_sub(clip).min(text.len()),
                    )
                })
                .collect();
        }
        holes.retain(|&(s, e)| s < e && text.is_char_boundary(s) && text.is_char_boundary(e));
        // The cursor's own line is revealed in full so hidden markup — e.g.
        // Org's leading stars — is visible and editable while point is there.
        // The width those stars reclaim is taken back out of the indent below,
        // so the visible title stays put instead of jumping right as the
        // cursor arrives. Moving off the line re-hides it next frame.
        let revealed = self.selected && self.cursor >= range.start && self.cursor <= range.end;
        let reveal_cols: usize = if revealed {
            holes.iter().map(|&(s, e)| e - s).sum()
        } else {
            0
        };
        if revealed {
            holes.clear();
        }

        // Virtual left indent (Org `org-indent-mode`): shift this line's text
        // right by N columns. Display-only — the buffer text is untouched, so
        // there is no real whitespace to navigate (matches Emacs).
        let indent_px =
            px(self.editor.line_indent(i).saturating_sub(reveal_cols) as f32 * f32::from(self.em));
        let lx = self.text_x + indent_px;
        // Whole-line scale (markdown/org headings rendered larger). A scaled
        // line is shaped at `scale`× the base font and doesn't wrap; it
        // reserves `1 + scale_rows_at` display rows (claimed above), so the
        // bigger text sits in that taller block and the row math stays exact.
        let scale = if self.scales {
            self.editor.line_scale(i)
        } else {
            1.0
        };
        let line_font_size = self.font_size * scale;
        // Narrow the wrap width by the indent so wrapped rows stay in the pane.
        // Scaled heading lines never wrap (keeps them a single, taller block).
        let line_wrap_width = if scale > 1.0 {
            None
        } else {
            self.wrap_width
                .map(|w| px((f32::from(w) - f32::from(indent_px)).max(1.0)))
        };

        // Compute the styled runs, then shape once (the branches only
        // differ in which spans and base color tile the line).
        let runs = if text.is_empty() {
            Vec::new()
        } else if let Some(face) = self.editor.pane_line_face(self.pane, i) {
            // Special buffers (magit-style) paint whole lines by face name —
            // but sub-line overlay accents (magit's status labels, diff +/-
            // markers) still override their byte range, layered on top of the
            // whole-line color as the base (no syntax spans here). The face's
            // bold attribute rides along as the line's base weight.
            let color = self.theme.color(face, self.text_color);
            line_runs(
                &[],
                self.overlay_faces,
                range.clone(),
                &self.font,
                color,
                self.theme.is_bold(face),
                self.theme,
                Some(text.as_str()),
            )
        } else {
            line_runs(
                &self.highlights,
                self.overlay_faces,
                range.clone(),
                &self.font,
                self.text_color,
                false,
                self.theme,
                Some(text.as_str()),
            )
        };
        // Ghost anchored on this line (point's line): splice the
        // suggestion's first line into the display text at point — the
        // inverse of the `holes` splice-out — so the rest of the real line
        // is pushed right and soft-wrap measures the suggestion like real
        // text. Point's line is `revealed` above, so `holes` is empty here
        // and display indices equal line-relative buffer offsets.
        let ghost_here = self
            .ghost
            .filter(|(at, _)| *at >= range.start && *at <= range.end);
        let line_ghost = ghost_here
            .filter(|_| !self.ghost_first.is_empty())
            .map(|(at, _)| (to_display(at - range.start, &holes), self.ghost_first.len()));
        let mut display_text = remove_holes(&text, &holes);
        let mut display_runs = punch_runs(runs, &holes);
        if let Some((at, len)) = line_ghost {
            display_text.insert_str(at, self.ghost_first);
            display_runs = inject_ghost_run(
                display_runs,
                at,
                ghost_run(len, &self.font, self.ghost_color),
            );
        }
        // Platform text shapers (CoreText/HarfBuzz) render literal `\t` as a
        // missing-glyph tofu box (`.notdef`) instead of advancing to a tab
        // stop. Expand `\t` to ASCII spaces up to the next `tab_width` stop
        // and stretch the covering runs to match, keeping a compact mapping
        // for cursor, selection, IME and mouse hit-testing.
        let (display_text, tabs) = expand_tabs(display_text, self.tab_width);
        let display_runs = expand_tab_runs(display_runs, &tabs);
        let wrapped = window.text_system().shape_text(
            SharedString::from(display_text),
            line_font_size,
            &display_runs,
            line_wrap_width,
            None,
        );
        let wrapped = wrapped.map(WrappedLine::from).unwrap_or_default();
        // A scaled line occupies the whole reserved block (its claimed rows ×
        // line height) so `y` advances by the rows it reserved above; an
        // unscaled line is just its shaped (possibly wrapped) height.
        let line_h = if scale > 1.0 {
            px((1 + self.editor.scale_rows_at(i)) as f32 * lh)
        } else {
            wrapped.size(self.line_height).height
        };

        // A scaled (heading) line reserves whole rows (`ceil(scale)`), taller
        // than the one base row a line normally occupies. `WrappedLine::paint`
        // vertically centers the glyph run within the `line_height` it's given
        // (here the base `lh`), so the glyphs' center sits one half-row below
        // `content_top`. To center them in the reserved block, offset the whole
        // line's content (glyphs, cursor, selection, inlays — and the line
        // number) down by half the slack: `(block − one base row) / 2`. Zero for
        // ordinary lines, which keeps wrapped multi-row lines top-aligned.
        let content_dy = if scale > 1.0 {
            (line_h - px(lh)) / 2.0
        } else {
            px(0.)
        };
        let content_top = self.bounds.top() + top + content_dy;
        let line_origin = point(lx, content_top);
        let lc = LineCtx {
            i,
            range: range.clone(),
            wrapped: &wrapped,
            holes: &holes,
            top,
            line_h,
            line_origin,
            line_height: self.line_height,
            ghost: line_ghost,
            tabs: &tabs,
        };

        // Gutter: line number, fold chevron, diagnostic dot, git bar.
        if self.line_numbers {
            layout_gutter(
                &lc,
                &self.gutter,
                self.editor,
                self.theme,
                &self.diagnostics,
                self.diff_marks,
                self.gutter_dots,
                window,
                acc,
            );
        }

        if self.hl_line
            && self.cursor >= range.start
            && self.cursor <= range.end
            && acc.hl_line.is_none()
        {
            // Span the full pane width (gutter included), one line tall.
            let origin = point(self.bounds.left(), self.bounds.top() + top);
            acc.hl_line = Some(
                PaintQuad::new(Bounds::new(origin, size(self.bounds.size.width, line_h)))
                    .background(self.colors.hl_line),
            );
        }

        // Cursors: the primary caret (also the completion-popup anchor,
        // tracked even when blinked off) and any secondary carets.
        if self.selected {
            if let Some((origin, quad)) =
                layout_cursor(&lc, self.buffer, self.cursor, &self.cursor_cfg)
            {
                acc.cursor_px = Some(origin);
                acc.cursor = quad;
            }
            layout_extra_cursors(
                &lc,
                &self.extra_cursor_positions,
                &self.cursor_cfg,
                &mut acc.extra_cursors,
            );
        }

        // Range highlights, all through the same per-row quad helper.
        if let Some((top_row, bottom_row, left_col, right_col, display)) = self.block_sel {
            // Block-wise Visual / rectangle: highlight only the
            // `[left_col, right_col)` column strip on each row within the
            // rectangle (rows shorter than the strip contribute nothing).
            if i >= top_row && i <= bottom_row {
                let (s, e) = if display {
                    let tab = self.tab_width;
                    (
                        crate::rect::byte_at_col_floor(&text, left_col, tab),
                        crate::rect::byte_at_col_ceil(&text, right_col, tab),
                    )
                } else {
                    (
                        char_col_byte_in(&text, left_col),
                        char_col_byte_in(&text, right_col),
                    )
                };
                if e > s {
                    lc.push_range(
                        &mut acc.selections,
                        range.start + s,
                        range.start + e,
                        self.colors.region,
                        px(0.),
                    );
                }
            }
        } else if !self.selection.is_empty() {
            lc.push_range(
                &mut acc.selections,
                self.selection.start,
                self.selection.end,
                self.colors.region,
                px(0.),
            );
        }
        // Secondary selections (Helix multiple selections): one dimmer span
        // per selection that overlaps this line. Each carries its own color,
        // so they coexist with the primary highlight in the same quad list.
        for &(ss, se) in &self.extra_selections {
            if se > ss {
                lc.push_range(
                    &mut acc.selections,
                    ss,
                    se,
                    self.colors.secondary_region,
                    px(0.),
                );
            }
        }
        // Search matches: a translucent background highlight per match.
        for m in &self.search {
            lc.push_range(&mut acc.search, m.start, m.end, self.colors.search, px(0.));
        }
        // Matching-delimiter highlight: the bracket pair (each one char).
        for m in &self.paren {
            lc.push_range(&mut acc.paren, m.start, m.end, self.colors.paren, px(0.));
        }

        // Decorations: file-tree icon, diagnostic underlines, virtual
        // suffix text, avy hints.
        layout_decorations(
            &lc,
            self.editor,
            self.pane,
            self.selected,
            self.theme,
            self.text_color,
            &self.font,
            self.font_size,
            self.em,
            self.tab_width,
            &self.diagnostics,
            self.diag_colors,
            window,
            acc,
        );

        acc.lines.push(LineLayout {
            wrapped,
            top,
            range,
            holes,
            indent: indent_px,
            height: line_h,
            content_dy,
            ghost: line_ghost,
            tabs,
        });
        *y += line_h;

        // Ghost continuation lines: painted on the display rows reserved
        // below point's line (the inline-image pattern), one per `\n` in
        // the suggestion. Not hit-testable — a click below the anchor line
        // maps to the following buffer line, and moving point dismisses
        // the ghost anyway.
        if ghost_here.is_some() {
            for t in &self.ghost_tail {
                if !t.is_empty() {
                    let (expanded, _) = expand_tabs(t.to_string(), self.tab_width);
                    let len = expanded.len();
                    let shaped = window.text_system().shape_line(
                        SharedString::from(expanded),
                        self.font_size,
                        &[ghost_run(len, &self.font, self.ghost_color)],
                    );
                    acc.virtual_text
                        .push((shaped, point(lx, self.bounds.top() + *y)));
                }
                *y += px(lh);
            }
        }

        // Inline image: paint it in the rows reserved below this line, and
        // advance past them. `image_rows_at` and the displayed size agree on
        // the fixed max width, so the reserved height matches the bitmap.
        if self.images
            && let Some((data, disp_w, disp_h)) = self.editor.line_image_at(i)
        {
            let img_origin = point(self.text_left + indent_px, self.bounds.top() + *y);
            acc.images
                .push((Bounds::new(img_origin, size(px(disp_w), px(disp_h))), data));
            *y += px(self.editor.image_rows_at(i) as f32 * lh);
        }
    }
}

impl IntoElement for EditorElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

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
        // Fill the viewport; scrolling is handled internally, so the element is
        // viewport-sized rather than content-sized.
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
        let pane = self.pane;
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let text_color = style.color;
        let lh = f32::from(line_height);
        let viewport_h = f32::from(bounds.size.height);

        // Compute font/gutter/wrap geometry first so we can sync this pane's
        // soft-wrap visual-row cache before reading visible rows.
        let (
            selected,
            total_lines,
            editor_font,
            em,
            line_numbers,
            hl_line,
            fold_markers_ui,
            chevron_sz,
            fold_col,
            gutter_width,
            text_left,
            word_wrap,
            text_area_w,
            wrap_width,
            tab,
        ) = {
            let editor = self.editor.read(cx);
            let settings = cx.global::<crate::settings::Settings>();
            let selected = editor.pane_is_selected(pane);
            let total_lines = editor.pane_buffer(pane).line_count();
            let editor_font = {
                let mut f = settings.font();
                if editor.is_org() {
                    f.features = gpui::FontFeatures::disable_ligatures();
                }
                f
            };
            let mk_run = |len: usize, color: Hsla| plain_run(len, editor_font.clone(), color);
            let em = window
                .text_system()
                .shape_line(SharedString::from("0"), font_size, &[mk_run(1, text_color)])
                .x_for_index(1);
            let major = editor.pane_major_mode(pane);
            let line_numbers = settings.line_numbers_for(major);
            let hl_line = selected && settings.hl_line_for(major);
            let gutter_digits = total_lines.max(1).to_string().len().max(3);
            let fold_markers_ui = selected && line_numbers && editor.has_fold_markers();
            let chevron_sz = px((lh * 0.7).min(14.0));
            let fold_col = if fold_markers_ui {
                chevron_sz + px(6.)
            } else {
                px(0.)
            };
            let gutter_width = if line_numbers {
                fold_col + em * gutter_digits as f32 + GUTTER_PAD * 2.0
            } else {
                px(0.)
            };
            let text_left = bounds.left() + gutter_width;
            let word_wrap = settings.word_wrap_for(major);
            let text_area_w = (f32::from(bounds.size.width) - f32::from(gutter_width)).max(1.0);
            let wrap_width = if word_wrap {
                Some(px(text_area_w))
            } else {
                None
            };
            let tab = settings.tab_width();
            (
                selected,
                total_lines,
                editor_font,
                em,
                line_numbers,
                hl_line,
                fold_markers_ui,
                chevron_sz,
                fold_col,
                gutter_width,
                text_left,
                word_wrap,
                text_area_w,
                wrap_width,
                tab,
            )
        };

        // Keep this pane's visual-row wrap cache in sync with its width, font,
        // buffer tick, and overlays before computing visible rows and scroll.
        self.editor.update(cx, |editor, _| {
            editor.sync_pane_wrap(
                pane,
                word_wrap,
                text_area_w,
                f32::from(em),
                f32::from(font_size),
                tab,
            );
        });

        let editor = self.editor.read(cx);
        let buffer = editor.pane_buffer(pane);
        // Narrowed (`C-x n n`): only the accessible lines are drawn, the
        // boundary ones clipped (`layout_line`). Any pane showing the buffer.
        let narrow = editor.pane_narrow(pane);
        let narrow_lines = narrow.as_ref().map(|r| {
            (
                buffer.line_index_at_byte(r.start),
                buffer.line_index_at_byte(r.end),
            )
        });
        let theme = cx.global::<Theme>();
        let settings = cx.global::<crate::settings::Settings>();
        let popup_max_rows = settings.completion_max_rows();
        let popup_show_detail = settings.completion_show_detail();
        let popup_show_kind = settings.completion_show_kind();
        // Cursor shape: "bar" (cursor-width px), "block" (char width), or "auto"
        // (block in evil Normal/Visual, otherwise a bar).
        let block_cursor = match settings.cursor_style() {
            crate::settings::CursorStyle::Block => true,
            crate::settings::CursorStyle::Bar => false,
            crate::settings::CursorStyle::Auto => editor.wants_block_cursor(),
        };
        let cursor_width = px(settings.cursor_width());
        // When blinking is on, only paint the cursor in the "shown" half of the
        // cycle; a steady cursor (blink off) is always shown. A mode can hide it
        // outright (`cursor-visible:<mode>`).
        let cursor_shown = settings.cursor_visible_for(editor.pane_major_mode(pane))
            && (!settings.cursor_blink() || editor.cursor_blink_visible());
        let colors = FrameColors::resolve(theme, text_color);
        let char_advance = if block_cursor { em } else { px(0.) };
        let gutter_pad = GUTTER_PAD;
        let scroll = f32::from(editor.pane_scroll(pane));
        let _ = total_lines;
        // Diagnostic gutter dots ride alongside the line numbers, so they need the
        // gutter to exist; gate on both the option and line numbers being shown.
        let diag_gutter = line_numbers && settings.diagnostics_gutter();
        // git-gutter (diff-hl): change bars at the gutter's far-left edge. Like
        // the diagnostic dots, gated on the line-number gutter existing.
        let git_gutter_on = line_numbers && settings.magit_gutter();
        let git_gutter_w = px(settings.magit_gutter_width());
        let git_gutter_del = settings.magit_gutter_deleted();
        // Diagnostic colors (gutter dots + underlines), resolved once per frame.
        let diag_colors = DiagnosticColors::resolve(theme);

        // Copilot-style ghost text (selected pane only — it lives on the active
        // buffer, like `line_holes`). `ghost_at` validates at read time: the
        // suggestion is only visible while point still sits on its anchor byte.
        // The first line is spliced into the anchor line's display text; the
        // continuation lines paint on display rows reserved below it. The split
        // and face lookup only run while a ghost is showing — this path is
        // per-frame, and no ghost is the overwhelmingly common case.
        let ghost = if selected { editor.ghost_at() } else { None };
        let (ghost_first, ghost_tail, ghost_color) = match ghost {
            Some((_, t)) => {
                let mut parts = t.split('\n');
                let first = parts.next().unwrap_or("");
                // The `ghost` face, falling back to the theme's dim shade,
                // then to a faded foreground so the suggestion reads as
                // tentative even on a theme that defines neither.
                let mut faded = text_color;
                faded.alpha *= 0.55;
                let color = theme.color("ghost", theme.color("dim", faded));
                (first, parts.collect::<Vec<_>>(), color)
            }
            None => ("", Vec::new(), text_color),
        };
        // The ghost's anchor line + reserved tail rows, resolved once per frame
        // (folded-away anchors contribute nothing) — the row loop below must
        // not re-derive this per line.
        let ghost_rows = if ghost.is_some() {
            editor.ghost_rows()
        } else {
            None
        };

        // Folds collapse lines into fewer rows; inline images, scaled headings,
        // ghost tails, and soft-wrapped lines expand a line into extra visual
        // rows. `display_count` is the total visual rows in this pane; `scroll`
        // is clamped to the scrollable visual range so resizing or unwrapping
        // never leaves the viewport stranded past EOF.
        let folds = selected && editor.has_folds();
        let images = selected && editor.has_line_images();
        let scales = selected && editor.has_line_scales();
        let display_count = editor.pane_display_row_count(pane);
        let max_scroll = (display_count as f32 * lh - viewport_h).max(0.0);
        let effective_scroll = scroll.clamp(0.0, max_scroll);
        // When Liquid Glass + buffer header are both on, let scrolled lines
        // flow up behind the overlaid frosted pane header (never hiding line 1
        // at scroll == 0, since `top_bleed` is capped to `effective_scroll`).
        let top_bleed = if settings.liquid_glass() && settings.buffer_header() {
            effective_scroll.min(crate::glass::PANE_HEADER_BLEED)
        } else {
            0.0
        };
        let first_row = ((effective_scroll - top_bleed) / lh).floor().max(0.0) as usize;
        let visible = ((viewport_h + top_bleed) / lh).ceil() as usize + 1;
        // Fetch a small slack of extra visual rows so even if an unmeasured
        // wrapped line shapes shorter than estimated, the loop still fills the
        // viewport down to `viewport_bottom`.
        let slack = if word_wrap { 8 } else { 0 };
        let last_row = (first_row + visible + slack).min(display_count);

        let (first_top_row, rows) = editor.pane_visible_lines(
            pane,
            first_row,
            last_row,
            folds,
            images,
            scales,
            ghost_rows,
            narrow_lines,
        );

        // Highlight only the visible byte range, queried on demand.
        let highlights = match (rows.first(), rows.last()) {
            (Some(&f), Some(&l)) => {
                let start = buffer.line_range(f).start;
                let end = buffer.line_range(l).end;
                editor.pane_highlights(pane, start..end)
            }
            _ => Vec::new(),
        };

        // Sub-line overlay faces (selected pane only).
        let empty_overlays: &[(std::ops::Range<usize>, SharedString)] = &[];
        let overlay_faces = if selected {
            editor.range_faces()
        } else {
            empty_overlays
        };

        let cursor = editor.pane_point(pane);
        let selection = editor.pane_selection(pane);
        // Block-wise Visual (`C-v`) or rectangle-mark-mode (`C-x SPC`): a
        // rectangle highlighted per line as a column strip rather than the
        // contiguous `selection` range. Rectangle corners resolve to display
        // columns here, with the tab width the text is laid out with.
        let block_sel = editor.pane_visual_block(pane).map(|b| match b {
            BlockSel::Chars {
                top,
                bottom,
                left,
                right,
            } => (top, bottom, left, right + 1, false),
            BlockSel::Display {
                top,
                bottom,
                corners: (a, b),
            } => {
                let col = |off: usize| {
                    let start = buffer.line_range_at(off).start;
                    crate::rect::display_width(&buffer.slice_to_string(start..off), tab)
                };
                let (ca, cb) = (col(a), col(b));
                (top, bottom, ca.min(cb), ca.max(cb), true)
            }
        });
        let diagnostics = editor.pane_diagnostics(pane);
        let diff_marks = editor.pane_diff_marks(pane);
        let gutter_dots = editor.pane_gutter_dots(pane);
        // Search matches highlight only in the selected pane (the active buffer),
        // and only over the visible line span — O(viewport), recomputed each
        // frame so it can't go stale.
        let search = match (selected, rows.first(), rows.last()) {
            (true, Some(&top), Some(&bot)) => {
                let mut vis_start = buffer.line_range(top).start;
                let mut vis_end = buffer.line_range(bot).end;
                if let Some(n) = &narrow {
                    vis_start = vis_start.max(n.start);
                    vis_end = vis_end.min(n.end).max(vis_start);
                }
                editor.search_match_ranges_in(vis_start, vis_end)
            }
            _ => Vec::new(),
        };
        // Matching-delimiter highlight (Emacs show-paren), selected pane only,
        // recomputed each frame so it tracks the cursor.
        let paren = if selected && settings.show_paren_for(editor.pane_major_mode(pane)) {
            editor.show_paren_ranges()
        } else {
            Vec::new()
        };

        let h_scroll = if selected && !word_wrap {
            editor.h_scroll()
        } else {
            px(0.)
        };
        let text_x = text_left - h_scroll;

        let mut acc = Accum::default();
        let extra_cursor_positions = editor.render_extra_cursor_positions();
        // Secondary selection spans (Helix multiple selections); selected pane
        // only, like the carets. Each is highlighted with `colors.secondary_region`.
        let extra_selections = if selected {
            editor.extra_selections()
        } else {
            Vec::new()
        };
        let major = editor.pane_major_mode(pane);
        let line_numbers_style = settings.line_numbers_style_for(major);
        let fill_column_ruler = if settings.fill_column_indicator_for(major) {
            let col = settings.fill_column_for(major);
            let rx = text_x + em * col as f32;
            if rx >= text_left && rx < bounds.right() {
                Some(
                    PaintQuad::new(Bounds::new(
                        point(rx, bounds.top()),
                        size(px(1.), bounds.size.height),
                    ))
                    .background(colors.fill_column_indicator),
                )
            } else {
                None
            }
        } else {
            None
        };
        let gutter = GutterCfg {
            bounds,
            gutter_width,
            gutter_pad,
            fold_col,
            chevron_sz,
            fold_markers: fold_markers_ui,
            diag_gutter,
            git_gutter: git_gutter_on,
            git_gutter_w,
            git_gutter_del,
            gg_added: colors.git_added,
            gg_modified: colors.git_modified,
            gg_removed: colors.git_removed,
            number_color: colors.line_number,
            current_number_color: colors.line_number_current,
            number_style: line_numbers_style,
            cursor_line: selected.then(|| buffer.line_index_at_byte(cursor)),
            line_base: narrow_lines.map_or(0, |(first, _)| first),
            font: editor_font.clone(),
            font_size,
            diag_colors,
        };
        let cursor_cfg = CursorCfg {
            block: block_cursor,
            width: cursor_width,
            shown: cursor_shown,
            char_advance,
            color: colors.cursor,
            secondary_color: colors.secondary_cursor,
        };
        let frame = FrameCtx {
            editor,
            pane,
            selected,
            buffer,
            narrow,
            theme,
            colors,
            text_color,
            font: editor_font.clone(),
            font_size,
            em,
            line_height,
            bounds,
            text_left,
            text_x,
            wrap_width,
            scales,
            images,
            line_numbers,
            hl_line,
            cursor,
            selection,
            block_sel,
            tab_width: tab,
            extra_selections,
            extra_cursor_positions,
            search,
            paren,
            highlights,
            overlay_faces,
            ghost,
            ghost_first,
            ghost_tail,
            ghost_color,
            diagnostics,
            diff_marks,
            gutter_dots,
            diag_colors,
            gutter,
            cursor_cfg,
        };

        // Lines have variable height under wrapping (and under inline images), so
        // accumulate pixel offsets rather than multiplying a row index. Start at
        // the top of the first visible line (which may be partially scrolled off
        // the top); `first_top_row` is its cumulative visual row.
        let mut y = px(first_top_row as f32 * lh - effective_scroll);
        let viewport_bottom = px(viewport_h);
        let mut measured_wraps = Vec::new();
        let mut measured_delta = 0isize;
        for &i in &rows {
            // Stop laying out once below the viewport — but keep going until the
            // cursor's own line has been laid out, so `reconcile_cursor_scroll`
            // learns its real (wrapped) pixel position and can follow it. Once
            // the cursor has been located — or in a non-selected pane, which has
            // no cursor to follow — the early-out stands. Off-screen lines laid
            // out in the interim are clipped to `bounds` anyway.
            if y >= viewport_bottom && (!selected || acc.cursor_px.is_some()) {
                break;
            }
            frame.layout_line(i, &mut y, &mut acc, window);
            if word_wrap
                && !(scales && editor.line_scale(i) > 1.0)
                && let Some(last) = acc.lines.last()
            {
                let actual_extra = last
                    .wrapped
                    .row_count()
                    .saturating_sub(1)
                    .min(u16::MAX as usize) as u16;
                let cached = editor.pane_wrap_extra(pane, i);
                measured_delta += actual_extra as isize - cached as isize;
                measured_wraps.push((i, actual_extra));
            }
        }

        // The completion popup, anchored just below the cursor.
        let popup = acc
            .cursor_px
            .zip(editor.completion_view())
            .map(|(anchor, view)| {
                build_popup(
                    anchor,
                    view,
                    popup_max_rows,
                    popup_show_detail,
                    popup_show_kind,
                    settings.liquid_glass(),
                    &editor_font,
                    font_size,
                    line_height,
                    bounds,
                    theme,
                    window,
                )
            });

        // Scroll bar (Emacs scroll-bar-mode): a thumb on the pane's right edge,
        // sized/positioned by the visible fraction of total visual rows. Overlay
        // — doesn't reserve gutter space. Only when content overflows the viewport.
        let mut scrollbar = Vec::new();
        if settings.scroll_bar() {
            let visual_rows = (display_count as isize + measured_delta).max(0) as usize;
            if let Some((thumb_y, thumb_h)) =
                scrollbar_thumb(effective_scroll, lh, viewport_h, visual_rows)
            {
                let track_color = theme.color("scroll-bar-track", rgba(0x88888822));
                let thumb_color = theme.color("scroll-bar", rgba(0x888888aa));
                scrollbar.extend(scrollbar_quads(
                    bounds,
                    viewport_h,
                    thumb_y,
                    thumb_h,
                    track_color,
                    thumb_color,
                ));
            }
        }

        PrepaintState {
            lines: acc.lines,
            cursor: acc.cursor,
            hl_line: acc.hl_line,
            fill_column_ruler,
            selections: acc.selections,
            search: acc.search,
            paren: acc.paren,
            scrollbar,
            icons: acc.icons,
            images: acc.images,
            diagnostics: acc.diagnostics,
            git_gutter: acc.git_gutter,
            popup,
            text_left,
            line_x: text_x,
            char_width: em,
            gutter: acc.gutter,
            fold_chevrons: acc.fold_chevrons,
            fold_hitboxes: acc.fold_hitboxes,
            fold_cursors: acc.fold_cursors,
            virtual_text: acc.virtual_text,
            avy: acc.avy,
            extra_cursors: acc.extra_cursors,
            cursor_rel_y: acc.cursor_px.map(|p| p.y - bounds.top()),
            measured_wraps,
            top_bleed: px(top_bleed),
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
        let selected = self.editor.read(cx).pane_is_selected(self.pane);
        let focus_handle = self.editor.read(cx).focus_handle.clone();

        // Route IME / typed text to the editor for this region — only the
        // selected pane is live, so only it claims the input handler.
        if selected {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.editor.clone()),
                cx,
            );
        }

        let line_height = window.line_height();
        // Captured before the paint closure consumes the popup, so we can report
        // its clickable geometry back to the editor afterwards.
        let popup_hit = prepaint.popup.as_ref().map(|p| p.hit);

        // Clip painting to the viewport (extended upward by `top_bleed` when
        // scrolled lines pass behind the overlaid frosted pane header) so
        // partially-scrolled lines never bleed outside the pane card.
        let text_left = prepaint.text_left;
        let line_x = prepaint.line_x;
        let paint_bounds = Bounds {
            origin: point(bounds.left(), bounds.top() - prepaint.top_bleed),
            size: size(bounds.size.width, bounds.size.height + prepaint.top_bleed),
        };
        window.with_content_mask(
            Some(ContentMask {
                bounds: paint_bounds,
                ..Default::default()
            }),
            |window| {
                // hl-line band sits behind everything else on its row.
                if let Some(quad) = prepaint.hl_line.take() {
                    window.paint_quad(quad);
                }
                // Fill-column vertical ruler sits behind highlights and text.
                if let Some(quad) = prepaint.fill_column_ruler.take() {
                    window.paint_quad(quad);
                }
                // Face backgrounds (`set-face-background` overlay faces) sit just
                // above the hl-line band, under search/paren/selection highlights.
                // `paint` doesn't draw run backgrounds — they need this pass.
                for line in &prepaint.lines {
                    let origin = point(
                        line_x + line.indent,
                        bounds.top() + line.top + line.content_dy,
                    );
                    line.wrapped
                        .paint_background(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                // Search highlights sit behind the selection and the text.
                for quad in prepaint.search.drain(..) {
                    window.paint_quad(quad);
                }
                // Matching-delimiter highlights, likewise behind selection and text.
                for quad in prepaint.paren.drain(..) {
                    window.paint_quad(quad);
                }
                for quad in prepaint.selections.drain(..) {
                    window.paint_quad(quad);
                }
                // Line-number gutter labels.
                for (label, origin) in prepaint.gutter.drain(..) {
                    label
                        .paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                for line in &prepaint.lines {
                    let origin = point(
                        line_x + line.indent,
                        bounds.top() + line.top + line.content_dy,
                    );
                    line.wrapped
                        .paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                // Virtual suffix text (inlay/blame), after the line content.
                for (label, origin) in prepaint.virtual_text.drain(..) {
                    label
                        .paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                for quad in prepaint.diagnostics.drain(..) {
                    window.paint_quad(quad);
                }
                // git-gutter change bars + deletion marks, in the gutter's left edge.
                for quad in prepaint.git_gutter.drain(..) {
                    window.paint_quad(quad);
                }
                // Scroll bar sits above the text on the right edge.
                for quad in prepaint.scrollbar.drain(..) {
                    window.paint_quad(quad);
                }
                // File-tree icons (monochrome SVGs tinted by the line color).
                for (icon_bounds, path, color) in prepaint.icons.drain(..) {
                    window
                        .paint_svg(
                            icon_bounds,
                            path,
                            None,
                            TransformationMatrix::unit(),
                            color,
                            cx,
                        )
                        .ok();
                }
                // Fold chevrons in the gutter (monochrome SVGs, tinted like numbers).
                for (chevron_bounds, path, color) in prepaint.fold_chevrons.drain(..) {
                    window
                        .paint_svg(
                            chevron_bounds,
                            path,
                            None,
                            TransformationMatrix::unit(),
                            color,
                            cx,
                        )
                        .ok();
                }
                // A hand pointer over each chevron (overrides the editor's IBeam).
                for hitbox in &prepaint.fold_cursors {
                    window.set_cursor_style(CursorStyle::PointingHand, hitbox);
                }
                // Inline raster images (Org inline images / LaTeX previews), painted
                // in the rows reserved below their line.
                for (img_bounds, data) in prepaint.images.drain(..) {
                    window
                        .paint_image(
                            img_bounds,
                            img_bounds,
                            Corners::default(),
                            0.0,
                            data,
                            0,
                            false,
                        )
                        .ok();
                }
                if focus_handle.is_focused(window)
                    && let Some(cursor) = prepaint.cursor.take()
                {
                    window.paint_quad(cursor);
                }
                if let Some(popup) = prepaint.popup.take() {
                    popup.paint(line_height, window, cx);
                }
                // Secondary cursors (multiple-cursors), drawn whenever focused.
                if focus_handle.is_focused(window) {
                    for caret in prepaint.extra_cursors.drain(..) {
                        window.paint_quad(caret);
                    }
                }
                // avy hints sit on top of everything (text, cursor, popup).
                for (bg, label, origin) in prepaint.avy.drain(..) {
                    window.paint_quad(bg);
                    label
                        .paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
            },
        );

        let retired_term_images = self.editor.update(cx, |editor, _| {
            editor.drain_orphan_retired_terminal_images()
        });
        for img in retired_term_images {
            let _ = window.drop_image(img);
        }

        // Report this pane's bounds for click-to-focus, and (for the selected
        // pane only) hand back the visible layout for hit-testing / IME / cursor.
        // Exclude pure bleed lines scrolled completely above `bounds.top()` so
        // pointer hit-testing stays strictly within the visible viewport.
        let lines = if selected {
            let mut l = std::mem::take(&mut prepaint.lines);
            l.retain(|line| line.top + line.height > px(0.));
            l
        } else {
            Vec::new()
        };
        let pane = self.pane;
        let char_width = prepaint.char_width;
        let major_mode = self
            .editor
            .read(cx)
            .pane_major_mode(pane)
            .map(str::to_string);
        let word_wrap = cx
            .global::<crate::settings::Settings>()
            .word_wrap_for(major_mode.as_deref());
        // The text region starts past the gutter; mouse hit-testing uses it so
        // clicks map to the right column when line numbers are on.
        let text_bounds = gpui::Bounds {
            origin: point(text_left, bounds.top()),
            size: gpui::size(
                bounds.size.width - (text_left - bounds.left()),
                bounds.size.height,
            ),
        };
        let cursor_rel_y = prepaint.cursor_rel_y;
        let fold_hitboxes = std::mem::take(&mut prepaint.fold_hitboxes);
        let measured_wraps = std::mem::take(&mut prepaint.measured_wraps);
        let lh = f32::from(line_height);
        let viewport_h = f32::from(bounds.size.height);
        self.editor.update(cx, |editor, cx| {
            editor.report_pane_bounds(pane, bounds);
            if selected {
                editor.set_layout(lines, text_bounds, line_height, char_width, word_wrap);
                editor.report_completion_popup(popup_hit);
                editor.report_fold_hitboxes(fold_hitboxes);
            }
            editor.record_pane_wrap_measurements(pane, &measured_wraps, lh, viewport_h, cx);
            if selected {
                // Follow the cursor against the real (wrapped) geometry; corrects
                // any residual difference between the wrap cache and `shape_text`.
                editor.reconcile_cursor_scroll(cursor_rel_y, cx);
            }
        });
    }
}
