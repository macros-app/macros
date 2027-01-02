//! `ProseElement`: dedicated GPUI writing surface for `prose-mode` buffers.
//!
//! Renders a Markdown document (blog post, essay, chapter story) with:
//! - Centered optimal-measure column and proportional editorial typography
//! - Per-block geometry (scaled headings, accented blockquotes, inset
//!   Tree-sitter-highlighted monospace code cards, inline images with captions,
//!   centered scene-break ornaments, hanging list markers & task checkboxes)
//! - Live WYSIWYM inline concealment (markers appear when cursor enters span)
//! - Collapsible YAML/TOML frontmatter header card
//! - Toggleable left Outline / Chapters rail with per-section word counts
//! - Right-margin Tufte-style footnote sidenotes and editorial notes
//! - Focus dimming (sentence / paragraph) and Craft Lenses (dialogue / rhythm / echo)
//! - Live spell-check squiggly underlines from `Document::overlays`
//! - Quiet bottom writing bar with word count, reading time, goal progress, and
//!   clickable mode toggles

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use crate::element::WrappedLine;
use crate::prose::cmd::ProseCmd;
use crate::prose::image::resolve_image_path;
use crate::prose::parse::{
    Frontmatter, InlineKind, InlineSpan, ListMarker, MarginNote, MarginNoteKind, ProseBlock,
    collect_footnote_refs, parse_inline_spans,
};
use crate::prose::stats::{
    EchoKind, RhythmBucket, active_sentence_range, dialogue_ranges, echo_and_crutch_ranges,
    sentence_rhythms,
};
use crate::prose::{FocusMode, ProseLens};
use crate::theme::{Theme, rgb};
use gpui::{
    App, Bounds, ContentMask, Corners, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, Font, FontStyle, FontWeight, GlobalElementId, Hitbox, Hsla, InspectorElementId,
    LayoutId, PaintQuad, Pixels, Point, RenderImage, ShapedLine, SharedString, Style, TextAlign,
    TextRun, UnderlineStyle, Window, point, prelude::*, px, relative,
};

use super::Editor;
use super::prosebuf::{CodeHlSpan, ProseClickTarget, ProseGeom, ProseLineHit};
use super::surface_element::{push_border, rect};

type ColoredSpan = (Range<usize>, Hsla);
type BlockHighlights = (usize, Vec<ColoredSpan>);
type RawBlockHighlights = (usize, Vec<CodeHlSpan>);

fn single_hole(range: Range<usize>) -> Vec<Range<usize>> {
    std::iter::once(range).collect()
}

pub struct ProseElement {
    pub editor: Entity<Editor>,
    pub pane: usize,
}

impl IntoElement for ProseElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

/// A shaped single-line piece of chrome (outline item, card label, footer pill).
struct SingleText {
    line: ShapedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
}

pub struct ProsePrepaint {
    /// Background cards, quote rules, code boxes, selection highlights (under text).
    under: Vec<PaintQuad>,
    /// Inline decoded raster images.
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    /// Non-editable ornaments/bullets/badges in document space.
    doc_labels: Vec<SingleText>,
    /// Blinking text cursor.
    cursor: Option<PaintQuad>,
    /// Secondary cursors (multiple-cursors and remote multiplexer peer cursors).
    extra_cursors: Vec<PaintQuad>,
    /// Left outline rail, right margin notes, and bottom writing bar (drawn over scrolled body).
    chrome_quads: Vec<PaintQuad>,
    chrome_texts: Vec<SingleText>,
    /// Hand-pointer hitboxes inserted during `prepaint` for clickable chrome
    /// (outline items, frontmatter card, margin sidenotes, footer pills).
    hand_hitboxes: Vec<Hitbox>,
    /// Body viewport clip rectangle (below the optional top ghost toolbar).
    body_bounds: Bounds<Pixels>,
    /// Optional top ghost toolbar screen bounds (for hover redraw & click capture).
    toolbar_bounds: Option<Bounds<Pixels>>,
    /// Shaped prose lines painted in `paint` and then handed off into `editor.prose_geom`.
    hit_lines: Vec<ProseLineHit>,
    /// Pending geometry metadata handed off into `editor.prose_geom` after `paint`.
    content_height: f32,
    viewport_height: f32,
    settings_font_size: f32,
    targets: Vec<ProseClickTarget>,
}

/// Theme-derived editorial color palette.
struct Palette {
    bg: Hsla,
    fg: Hsla,
    muted: Hsla,
    dim: Hsla,
    heading: Hsla,
    accent: Hsla,
    link: Hsla,
    code_fg: Hsla,
    code_bg: Hsla,
    card_bg: Hsla,
    card_border: Hsla,
    quote_fg: Hsla,
    quote_bar: Hsla,
    cursor: Hsla,
    selection: Hsla,
    rule: Hsla,
    spell_err: Hsla,
    grammar_err: Hsla,
    rhythm_short: Hsla,
    rhythm_medium: Hsla,
    rhythm_long: Hsla,
    echo_bg: Hsla,
    crutch_bg: Hsla,
    badge_bg: Hsla,
    active_pill_bg: Hsla,
}

impl Palette {
    fn new(theme: &Theme) -> Self {
        let bg = theme.background();
        let fg = theme.foreground();
        let dark = bg.lightness < 0.5;
        let dim = theme.color("dim", Hsla { alpha: 0.55, ..fg });
        let accent = theme.color("keyword", rgb(0xc678dd));
        let link = theme.color("function", rgb(0x61afef));
        let code_fg = theme.color("string", rgb(0x98c379));
        let warn = theme.color("diagnostic-warning", rgb(0xe5c07b));
        let err = theme.color("diagnostic-error", rgb(0xe06c75));
        let info = theme.color("number", rgb(0xd19a66));

        let card_alpha = if dark { 0.045 } else { 0.035 };
        let code_alpha = if dark { 0.075 } else { 0.055 };

        Self {
            bg,
            fg,
            muted: Hsla { alpha: 0.72, ..fg },
            dim,
            heading: fg,
            accent,
            link,
            code_fg,
            code_bg: Hsla {
                alpha: code_alpha,
                ..fg
            },
            card_bg: Hsla {
                alpha: card_alpha,
                ..fg
            },
            card_border: Hsla { alpha: 0.14, ..fg },
            quote_fg: Hsla { alpha: 0.80, ..fg },
            quote_bar: Hsla {
                alpha: 0.55,
                ..accent
            },
            cursor: theme.color("cursor", rgb(0x528bff)),
            selection: theme.color(
                "region",
                Hsla {
                    alpha: 0.28,
                    ..rgb(0x3a5fcd)
                },
            ),
            rule: Hsla { alpha: 0.16, ..fg },
            spell_err: theme.color("spell-error", err),
            grammar_err: theme.color("grammar-error", link),
            rhythm_short: Hsla {
                alpha: 0.14,
                ..code_fg
            },
            rhythm_medium: Hsla {
                alpha: 0.09,
                ..link
            },
            rhythm_long: Hsla {
                alpha: 0.18,
                ..warn
            },
            echo_bg: Hsla {
                alpha: 0.22,
                ..info
            },
            crutch_bg: Hsla { alpha: 0.20, ..err },
            badge_bg: Hsla {
                alpha: 0.14,
                ..link
            },
            active_pill_bg: Hsla {
                alpha: 0.18,
                ..accent
            },
        }
    }
}

/// Style attributes for a byte slice before becoming a GPUI [`TextRun`].
#[derive(Clone, PartialEq)]
struct RunStyle {
    font: Font,
    color: Hsla,
    background: Option<Hsla>,
    underline: Option<UnderlineStyle>,
    strikethrough: bool,
}

/// Build a sequence of [`TextRun`]s tiling `0..len` by applying per-range style
/// transforms in order.
struct StyledBuilder {
    len: usize,
    segs: Vec<(Range<usize>, RunStyle)>,
}

impl StyledBuilder {
    fn new(len: usize, base: RunStyle) -> Self {
        let segs = if len == 0 {
            Vec::new()
        } else {
            vec![(0..len, base)]
        };
        Self { len, segs }
    }

    fn paint_range(&mut self, range: Range<usize>, mut f: impl FnMut(&mut RunStyle)) {
        let start = range.start.min(self.len);
        let end = range.end.min(self.len);
        if start >= end {
            return;
        }
        let mut next = Vec::with_capacity(self.segs.len() + 2);
        for (r, st) in self.segs.drain(..) {
            if r.end <= start || r.start >= end {
                next.push((r, st));
                continue;
            }
            if r.start < start {
                next.push((r.start..start, st.clone()));
            }
            let mid_start = r.start.max(start);
            let mid_end = r.end.min(end);
            let mut mid_st = st.clone();
            f(&mut mid_st);
            next.push((mid_start..mid_end, mid_st));
            if r.end > end {
                next.push((end..r.end, st));
            }
        }
        self.segs = next;
    }

    /// Punch concealed byte ranges `holes` (sorted, non-overlapping) out of
    /// `raw` and produce `(display_text, display_runs)` covering every byte.
    fn finish(self, raw: &str, holes: &[Range<usize>]) -> (String, Vec<TextRun>) {
        if holes.is_empty() {
            let runs = self
                .segs
                .into_iter()
                .filter(|(r, _)| !r.is_empty())
                .map(|(r, st)| to_text_run(r.end - r.start, st))
                .collect();
            return (raw.to_string(), runs);
        }

        let mut disp = String::with_capacity(raw.len());
        let mut pos = 0usize;
        for h in holes {
            if h.start > pos && h.start <= raw.len() {
                disp.push_str(&raw[pos..h.start]);
            }
            pos = pos.max(h.end.min(raw.len()));
        }
        if pos < raw.len() {
            disp.push_str(&raw[pos..]);
        }

        let mut runs: Vec<TextRun> = Vec::with_capacity(self.segs.len());
        for (r, st) in self.segs {
            let mut cur = r.start;
            for h in holes {
                if h.end <= cur {
                    continue;
                }
                if h.start >= r.end {
                    break;
                }
                if h.start > cur {
                    push_merged_run(&mut runs, h.start - cur, &st);
                }
                cur = r.end.min(h.end);
            }
            if cur < r.end {
                push_merged_run(&mut runs, r.end - cur, &st);
            }
        }
        (disp, runs)
    }
}

fn to_text_run(len: usize, st: RunStyle) -> TextRun {
    TextRun {
        len,
        font: st.font,
        color: st.color,
        background_color: st.background,
        underline: st.underline,
        strikethrough: if st.strikethrough {
            Some(gpui::StrikethroughStyle {
                thickness: px(1.2),
                color: Some(st.color),
            })
        } else {
            None
        },
        letter_spacing: None,
    }
}

fn push_merged_run(runs: &mut Vec<TextRun>, len: usize, st: &RunStyle) {
    if len == 0 {
        return;
    }
    let tr = to_text_run(len, st.clone());
    if let Some(last) = runs.last_mut()
        && last.font == tr.font
        && last.color == tr.color
        && last.background_color == tr.background_color
        && last.underline == tr.underline
        && last.strikethrough == tr.strikethrough
    {
        last.len += len;
    } else {
        runs.push(tr);
    }
}

/// Normalize and merge a list of line-relative concealment hole ranges.
fn normalize_holes(mut holes: Vec<Range<usize>>, max_len: usize) -> Vec<Range<usize>> {
    holes.retain(|r| r.start < r.end && r.end <= max_len);
    holes.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(holes.len());
    for h in holes {
        if let Some(last) = out.last_mut()
            && h.start <= last.end
        {
            last.end = last.end.max(h.end);
            continue;
        }
        out.push(h);
    }
    out
}

/// Detect an empty inline delimiter pair straddling `cursor` (e.g. `**| **`
/// right after clicking Bold before typing the first character), returning
/// `(kind, open_range_rel, close_range_rel)`.
fn empty_pair_at_cursor(
    raw: &str,
    line_start: usize,
    cursor: usize,
) -> Option<(InlineKind, Range<usize>, Range<usize>)> {
    if cursor < line_start || cursor > line_start + raw.len() {
        return None;
    }
    let rel = cursor - line_start;
    let pairs: &[(&str, InlineKind)] = &[
        ("***", InlineKind::BoldItalic),
        ("**", InlineKind::Bold),
        ("~~", InlineKind::Strikethrough),
        ("`", InlineKind::Code),
        ("*", InlineKind::Italic),
    ];
    for &(delim, kind) in pairs {
        let dlen = delim.len();
        if rel >= dlen
            && rel + dlen <= raw.len()
            && raw.is_char_boundary(rel - dlen)
            && raw.is_char_boundary(rel + dlen)
            && &raw[rel - dlen..rel] == delim
            && &raw[rel..rel + dlen] == delim
        {
            return Some((kind, (rel - dlen)..rel, rel..(rel + dlen)));
        }
    }
    None
}

/// Whether `cursor` or `sel` intersects `[range.start..=range.end]`.
fn cursor_or_sel_touches(range: &Range<usize>, cursor: usize, sel: Option<&Range<usize>>) -> bool {
    if cursor >= range.start && cursor <= range.end {
        return true;
    }
    if let Some(s) = sel
        && s.start <= range.end
        && s.end >= range.start
    {
        return true;
    }
    false
}

/// Default editorial serif font for prose reading/writing, falling back cleanly
/// across macOS, Linux, and Windows.
fn prose_body_font(family: Option<&str>, fallbacks: gpui::FontFallbacks) -> Font {
    let primary = match family {
        Some(f) if !f.is_empty() => f.to_string(),
        _ => {
            #[cfg(target_os = "macos")]
            {
                "Georgia".to_string()
            }
            #[cfg(target_os = "windows")]
            {
                "Georgia".to_string()
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                "Serif".to_string()
            }
        }
    };
    let mut f = gpui::font(primary);
    f.fallbacks = Some(fallbacks);
    f
}

/// Clean UI sans font for frontmatter metadata, outline rail, sidenotes, and footer.
fn prose_ui_font(fallbacks: gpui::FontFallbacks) -> Font {
    #[cfg(target_os = "macos")]
    let primary = "Helvetica Neue";
    #[cfg(target_os = "windows")]
    let primary = "Segoe UI";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let primary = "Sans";
    let mut f = gpui::font(primary);
    f.fallbacks = Some(fallbacks);
    f
}

fn shape_single(
    text: impl Into<SharedString>,
    size: Pixels,
    font: &Font,
    color: Hsla,
    window: &mut Window,
) -> Option<ShapedLine> {
    let s: SharedString = text.into();
    if s.is_empty() {
        return None;
    }
    let run = TextRun {
        len: s.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    };
    Some(window.text_system().shape_line(s, size, &[run]))
}

/// Document-space laid-out editable line (converted to screen space after scroll adjustment).
struct DocLine {
    range: Range<usize>,
    holes: Vec<Range<usize>>,
    wrapped: WrappedLine,
    doc_x: f32,
    doc_y: f32,
    line_height: Pixels,
    total_height: f32,
    paint_bg: bool,
}

/// Document-space quad (converted to screen space after scroll adjustment).
struct DocQuad {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Hsla,
    radius: f32,
    border: Option<Hsla>,
}

/// Document-space single-line label (ornaments, bullets, code lang tag, captions).
struct DocLabel {
    line: ShapedLine,
    doc_x: f32,
    doc_y: f32,
    line_height: Pixels,
}

/// Document-space image to paint.
struct DocImage {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    data: Arc<RenderImage>,
}

/// Document-space clickable box (frontmatter toggle).
struct DocFrontmatterHit {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Document-space right-margin sidenote anchored at `doc_y`.
struct DocMarginNote {
    doc_y: f32,
    note: MarginNote,
}

/// Map a relative range `a..b` into display offsets via `holes`.
fn rel_to_display(rel: usize, holes: &[Range<usize>]) -> usize {
    crate::element::range_to_display(rel, holes)
}

/// Emit per-row selection quads across a wrapped proportional line.
fn push_wrapped_selection(
    out: &mut Vec<PaintQuad>,
    wrapped: &WrappedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
    disp_start: usize,
    disp_end: usize,
    color: Hsla,
) {
    if disp_start >= disp_end {
        return;
    }
    let starts = wrapped.row_starts();
    let total_len = wrapped.len();
    let lh = f32::from(line_height).max(1.0);
    let mut row_begin = 0usize;
    for row in 0..wrapped.row_count() {
        let row_end = starts.get(row).copied().unwrap_or(total_len);
        let a = disp_start.max(row_begin);
        let b = disp_end.min(row_end);
        if a < b {
            let x1 = f32::from(wrapped.caret_x(a, false, line_height));
            let x2 = f32::from(wrapped.caret_x(b, b == row_end && b > row_begin, line_height));
            let left = x1.min(x2);
            let width = (x2 - x1).abs().max(4.0);
            let top = f32::from(origin.y) + row as f32 * lh;
            out.push(
                PaintQuad::new(rect(f32::from(origin.x) + left, top, width, lh)).background(color),
            );
        }
        row_begin = row_end;
    }
}

/// Map a Tree-sitter highlight face name onto the active theme color.
fn theme_hl_color(theme: &Theme, face_name: &str, fallback: Hsla) -> Hsla {
    theme.color(face_name, fallback)
}

const TOOLBAR_HEIGHT: f32 = 34.0;
const OUTLINE_WIDTH: f32 = 216.0;
const MARGIN_RAIL_WIDTH: f32 = 212.0;
const MARGIN_GAP: f32 = 28.0;

impl Element for ProseElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<ProsePrepaint>;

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
        let pane = self.pane;
        let snap = snapshot_prose_state(&self.editor, pane, cx)?;
        let pal = Palette::new(cx.global::<Theme>());
        let (mono_font, fallbacks, settings_font_size) = {
            let settings = cx.global::<crate::settings::Settings>();
            (
                settings.font(),
                settings.font_fallbacks(),
                settings.font_size(),
            )
        };
        let fonts = ProseFonts::new(snap.view.font_family.as_deref(), mono_font, fallbacks);
        let metrics = ProseMetrics::compute(bounds, &snap, settings_font_size);

        // Determine active focus scope (paragraph or sentence byte range) when FocusMode != Off.
        let active_block_range: Option<Range<usize>> = snap
            .parsed
            .blocks
            .iter()
            .map(|b| b.range())
            .find(|r| snap.cursor >= r.start && snap.cursor <= r.end);
        let focus_keep: Option<Range<usize>> = match snap.view.focus {
            FocusMode::Off => None,
            FocusMode::Paragraph => active_block_range.clone(),
            FocusMode::Sentence => active_block_range
                .as_ref()
                .and_then(|br| active_sentence_range(&snap.text, br.clone(), snap.cursor))
                .or(active_block_range),
        };

        let ctx = ProsePassCtx {
            snap: &snap,
            pal: &pal,
            fonts: &fonts,
            metrics: &metrics,
        };

        // Pass 1: Lay out all blocks in document coordinates.
        let mut doc_pass = layout_prose_blocks(&ctx, focus_keep, window);
        let content_height = doc_pass.doc_y + (metrics.body_h * 0.45).max(140.0);
        let (scroll_y, adjusted_scroll) = compute_prose_scroll(
            &snap.view,
            snap.ensure_cursor,
            doc_pass.cursor_doc_y,
            content_height,
            metrics.body_h,
        );

        let images_to_load = std::mem::take(&mut doc_pass.images_to_load);
        let doc_margin_notes = std::mem::take(&mut doc_pass.doc_margin_notes);

        // Pass 2: Emit screen-space quads, wrapped lines, selection highlights, and carets.
        let mut screen = emit_prose_screen_pass(&ctx, doc_pass, scroll_y);

        // Chrome: Ghost Top Formatting Toolbar, Left Outline Rail, Right Margin Notes, Bottom Ghost Stats.
        let mut chrome = ProseChromePass::default();
        build_prose_toolbar(&ctx, &mut chrome, &mut screen, window);
        build_prose_outline_rail(&ctx, &mut chrome, &mut screen, window);
        build_prose_margin_notes(
            &ctx,
            doc_margin_notes,
            scroll_y,
            &mut chrome,
            &mut screen,
            window,
        );
        build_prose_bottom_stats(&ctx, &mut chrome, window);

        // Apply adjusted scroll and start async image decodes immediately;
        // `hit_lines` stay on `ProsePrepaint` for painting without borrowing `cx`,
        // then transfer cleanly into `editor.prose_geom` at the end of `paint`.
        if adjusted_scroll.is_some() || !images_to_load.is_empty() {
            let empty_geom = ProseGeom {
                y_top: metrics.body_y,
                y_bot: metrics.body_y + metrics.body_h,
                content_height,
                viewport_height: metrics.body_h,
                settings_font_size,
                toolbar_bounds: metrics.toolbar_bounds,
                lines: Vec::new(),
                targets: Vec::new(),
            };
            self.editor.update(cx, |editor, cx| {
                editor.set_prose_geometry(pane, empty_geom, adjusted_scroll, images_to_load, cx);
            });
        }

        // Insert hitboxes during `prepaint` (GPUI forbids `insert_hitbox` in `paint`).
        let hand_hitboxes: Vec<Hitbox> = screen
            .hand_hitboxes
            .into_iter()
            .map(|hb| window.insert_hitbox(hb, gpui::HitboxBehavior::Normal))
            .collect();

        Some(ProsePrepaint {
            under: screen.under,
            images: screen.images_out,
            doc_labels: screen.labels_out,
            cursor: screen.cursor_quad,
            extra_cursors: screen.extra_cursors,
            chrome_quads: chrome.chrome_quads,
            chrome_texts: chrome.chrome_texts,
            hand_hitboxes,
            body_bounds: metrics.body_bounds,
            toolbar_bounds: metrics.toolbar_bounds,
            hit_lines: screen.hit_lines,
            content_height,
            viewport_height: metrics.body_h,
            settings_font_size,
            targets: screen.targets,
        })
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
        if self.editor.read(cx).pane_is_selected(self.pane) {
            let focus_handle = self.editor.read(cx).focus_handle.clone();
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.editor.clone()),
                cx,
            );
        }
        let Some(p) = prepaint.as_mut() else {
            return;
        };

        // 1. Body layer (clipped above the bottom writing bar).
        let body_bounds = p.body_bounds;
        window.with_content_mask(
            Some(ContentMask {
                bounds: body_bounds,
                ..Default::default()
            }),
            |window| {
                for q in p.under.drain(..) {
                    window.paint_quad(q);
                }
                for (ib, img) in p.images.drain(..) {
                    window
                        .paint_image(ib, ib, Corners::all(px(6.0)), 0.0, img, 0, false)
                        .ok();
                }
                // Paint wrapped prose lines directly from `p.hit_lines` (no `editor` borrow!).
                let vis_top = f32::from(body_bounds.top()) - 60.0;
                let vis_bot = f32::from(body_bounds.bottom()) + 60.0;
                // First pass: run background highlights (inline code, rhythm/echo lenses, search).
                for line in &p.hit_lines {
                    let y = f32::from(line.origin.y);
                    if y + f32::from(line.total_height) < vis_top || y > vis_bot {
                        continue;
                    }
                    line.wrapped
                        .paint_background(
                            line.origin,
                            line.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
                // Second pass: glyphs, underlines, strikethroughs.
                for line in &p.hit_lines {
                    let y = f32::from(line.origin.y);
                    if y + f32::from(line.total_height) < vis_top || y > vis_bot {
                        continue;
                    }
                    line.wrapped
                        .paint(
                            line.origin,
                            line.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }

                for lbl in p.doc_labels.drain(..) {
                    lbl.line
                        .paint(
                            lbl.origin,
                            lbl.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
                for ec in p.extra_cursors.drain(..) {
                    window.paint_quad(ec);
                }
                if let Some(cur) = p.cursor.take() {
                    window.paint_quad(cur);
                }
            },
        );

        // 2. Chrome layer (outline rail, right margin sidenotes, bottom writing bar).
        window.with_content_mask(
            Some(ContentMask {
                bounds,
                ..Default::default()
            }),
            |window| {
                for q in p.chrome_quads.drain(..) {
                    window.paint_quad(q);
                }
                for t in p.chrome_texts.drain(..) {
                    t.line
                        .paint(t.origin, t.line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
            },
        );

        for hitbox in &p.hand_hitboxes {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        let pane = self.pane;
        let geom = ProseGeom {
            y_top: f32::from(p.body_bounds.top()),
            y_bot: f32::from(p.body_bounds.bottom()),
            content_height: p.content_height,
            viewport_height: p.viewport_height,
            settings_font_size: p.settings_font_size,
            toolbar_bounds: p.toolbar_bounds,
            lines: std::mem::take(&mut p.hit_lines),
            targets: std::mem::take(&mut p.targets),
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_prose_geometry(pane, geom, None, Vec::new(), cx);
            editor.report_pane_bounds(pane, bounds);
        });
    }
}

/// Active Markdown formatting state at `cursor` (lights up the corresponding
/// buttons in the ghosty top formatting bar).
#[derive(Default)]
struct ActiveFormatting {
    heading: Option<u8>,
    bold: bool,
    italic: bool,
    strike: bool,
    inline_code: bool,
    link: bool,
    image: bool,
    bullet: bool,
    ordered: bool,
    task: bool,
    quote: bool,
    code_block: bool,
    scene_break: bool,
    footnote: bool,
}

struct ProseSnapshot {
    text: String,
    doc_path: Option<PathBuf>,
    view: crate::prose::ProseView,
    parsed: crate::prose::parse::ParsedProse,
    stats: crate::prose::stats::ProseStats,
    cursor: usize,
    selection: Option<Range<usize>>,
    cursor_visible: bool,
    block_cursor: bool,
    extra_cursor_offsets: Vec<usize>,
    text_scale_steps: i32,
    spell_ranges: Vec<Range<usize>>,
    grammar_ranges: Vec<Range<usize>>,
    search_ranges: Vec<Range<usize>>,
    ensure_cursor: bool,
    cached_images: Vec<(PathBuf, Arc<RenderImage>, u32, u32)>,
    skip_image_loads: Vec<PathBuf>,
    is_remote_doc: bool,
    remote_blobs: std::collections::HashMap<String, PathBuf>,
    code_spans_by_block: Vec<BlockHighlights>,
}

struct ProseFonts {
    body_font: Font,
    body_bold: Font,
    body_italic: Font,
    body_bold_italic: Font,
    mono_font: Font,
    ui_font: Font,
    ui_bold: Font,
}

impl ProseFonts {
    fn new(family: Option<&str>, mono_font: Font, fallbacks: gpui::FontFallbacks) -> Self {
        let ui_font = prose_ui_font(fallbacks.clone());
        let ui_bold = Font {
            weight: FontWeight::SEMIBOLD,
            ..ui_font.clone()
        };
        let body_font = prose_body_font(family, fallbacks);
        let body_bold = Font {
            weight: FontWeight::BOLD,
            ..body_font.clone()
        };
        let body_italic = Font {
            style: FontStyle::Italic,
            ..body_font.clone()
        };
        let body_bold_italic = Font {
            weight: FontWeight::BOLD,
            style: FontStyle::Italic,
            ..body_font.clone()
        };
        Self {
            body_font,
            body_bold,
            body_italic,
            body_bold_italic,
            mono_font,
            ui_font,
            ui_bold,
        }
    }
}

struct ProseMetrics {
    bounds: Bounds<Pixels>,
    x0: f32,
    y0: f32,
    bh: f32,
    toolbar_h: f32,
    body_y: f32,
    body_h: f32,
    body_bounds: Bounds<Pixels>,
    toolbar_bounds: Option<Bounds<Pixels>>,
    col_x: f32,
    col_w: f32,
    margin_x: f32,
    body_size: f32,
    body_lh: f32,
    code_size: f32,
    code_lh: f32,
    show_outline: bool,
    show_margin_notes: bool,
}

impl ProseMetrics {
    fn compute(bounds: Bounds<Pixels>, snap: &ProseSnapshot, settings_font_size: f32) -> Self {
        let view = &snap.view;
        let x0 = f32::from(bounds.origin.x);
        let y0 = f32::from(bounds.origin.y);
        let bw = f32::from(bounds.size.width).max(1.0);
        let bh = f32::from(bounds.size.height).max(1.0);
        let toolbar_h = if view.show_toolbar {
            TOOLBAR_HEIGHT
        } else {
            0.0
        };
        let body_y = y0 + toolbar_h;
        let body_h = (bh - toolbar_h).max(40.0);
        let body_bounds = rect(x0, body_y, bw, body_h);
        let toolbar_bounds = if view.show_toolbar {
            Some(rect(x0, y0, bw, toolbar_h))
        } else {
            None
        };

        // Decide responsive rail visibility based on pane width.
        let show_outline = view.show_outline && !snap.parsed.headings.is_empty() && bw >= 820.0;
        let left_offset = if show_outline { OUTLINE_WIDTH } else { 0.0 };
        let avail_w = (bw - left_offset).max(200.0);

        let col_w = view.column_width.min((avail_w - 64.0).max(200.0));
        let show_margin_notes =
            view.show_margin_notes && (avail_w - col_w) >= (MARGIN_RAIL_WIDTH + MARGIN_GAP + 48.0);

        // Center the reading column cleanly inside the available reading area.
        let col_x = if show_margin_notes {
            let total_pair = col_w + MARGIN_GAP + MARGIN_RAIL_WIDTH;
            x0 + left_offset + ((avail_w - total_pair) * 0.5).max(28.0)
        } else {
            x0 + left_offset + ((avail_w - col_w) * 0.5).max(24.0)
        };
        let margin_x = col_x + col_w + MARGIN_GAP;

        // Honor the live global `font-size` setting and per-buffer text scaling
        // (`C-x C-+` / `C-x C--` / `Cmd+=` / `Cmd+-`), matching `buffer_text_style`
        // (`TEXT_SCALE_STEP = 1.2`) across all other buffers.
        let scale = 1.2_f32.powi(snap.text_scale_steps);
        let base_size = view.font_size.unwrap_or(settings_font_size);
        let body_size = (base_size * scale).clamp(8.0, 72.0);
        let body_lh = (body_size * view.line_height_ratio).round().max(12.0);
        let code_size = (body_size * 0.90).clamp(8.0, 56.0);
        let code_lh = (code_size * 1.52).round().max(12.0);

        Self {
            bounds,
            x0,
            y0,
            bh,
            toolbar_h,
            body_y,
            body_h,
            body_bounds,
            toolbar_bounds,
            col_x,
            col_w,
            margin_x,
            body_size,
            body_lh,
            code_size,
            code_lh,
            show_outline,
            show_margin_notes,
        }
    }
}

struct ProsePassCtx<'a> {
    snap: &'a ProseSnapshot,
    pal: &'a Palette,
    fonts: &'a ProseFonts,
    metrics: &'a ProseMetrics,
}

struct ProseDocPass {
    doc_y: f32,
    doc_lines: Vec<DocLine>,
    doc_quads: Vec<DocQuad>,
    doc_labels: Vec<DocLabel>,
    doc_images: Vec<DocImage>,
    doc_fm_hit: Option<DocFrontmatterHit>,
    doc_margin_notes: Vec<DocMarginNote>,
    images_to_load: Vec<PathBuf>,
    cursor_doc_y: Option<(f32, f32)>,
}

struct ProseScreenPass {
    under: Vec<PaintQuad>,
    images_out: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
    labels_out: Vec<SingleText>,
    hit_lines: Vec<ProseLineHit>,
    targets: Vec<ProseClickTarget>,
    hand_hitboxes: Vec<Bounds<Pixels>>,
    cursor_quad: Option<PaintQuad>,
    extra_cursors: Vec<PaintQuad>,
}

#[derive(Default)]
struct ProseChromePass {
    chrome_quads: Vec<PaintQuad>,
    chrome_texts: Vec<SingleText>,
}

fn snapshot_prose_state(
    editor_entity: &Entity<Editor>,
    pane: usize,
    cx: &mut App,
) -> Option<ProseSnapshot> {
    // Sync parsed Markdown & stats if the buffer edited since last paint.
    editor_entity.update(cx, |editor, _| {
        if let Some(name) = editor.pane(pane).map(|p| p.buffer.clone())
            && let Some(doc) = editor.doc_mut(&name)
            && doc.prose.is_some()
        {
            let text = doc.buffer.full_text();
            if let Some(p) = doc.prose.as_deref_mut() {
                p.sync(&text);
            }
        }
    });

    // Snapshot everything we need from Editor before mutating code highlight cache or geom.
    let mut snap = {
        let editor = editor_entity.read(cx);
        let doc = editor.pane_doc(pane);
        let p = doc.prose.as_deref()?;
        let text = doc.buffer.full_text();
        let selected = editor.pane_is_selected(pane);
        let cursor = if doc.selection_reversed {
            doc.selected_range.start
        } else {
            doc.selected_range.end
        };
        let selection = if selected {
            let r = editor.visual_region();
            (r.start < r.end).then_some(r)
        } else if doc.selected_range.start < doc.selected_range.end {
            Some(doc.selected_range.clone())
        } else {
            None
        };
        let cursor_visible = selected && editor.cursor_blink_visible();
        let block_cursor = editor.uses_block_cursor();
        let mut extra_cursor_offsets: Vec<usize> = if selected {
            editor.render_extra_cursor_positions()
        } else {
            Vec::new()
        };
        if !selected && let Some(remote) = doc.remote.as_deref() {
            let len = doc.buffer.len();
            for peer in &remote.remote_peers {
                extra_cursor_offsets.push(peer.cursor.point.min(len));
            }
        }
        let text_scale_steps = editor.text_scale_steps(&doc.name);
        let spell_ranges: Vec<Range<usize>> = doc
            .overlays
            .faces
            .iter()
            .filter(|ov| ov.1.as_ref() == "spell-error")
            .map(|ov| ov.0.clone())
            .collect();
        let grammar_ranges: Vec<Range<usize>> = doc
            .overlays
            .faces
            .iter()
            .filter(|ov| ov.1.as_ref() == "grammar-error")
            .map(|ov| ov.0.clone())
            .collect();
        let search_ranges = editor.search_matches_in(&text);
        let is_remote_doc = doc.remote.is_some();
        let remote_blobs = doc.prose_remote_blobs.clone();
        let mut cached_images: Vec<(PathBuf, Arc<RenderImage>, u32, u32)> = Vec::new();
        let mut skip_image_loads: Vec<PathBuf> = Vec::new();
        for b in &p.parsed.blocks {
            if let ProseBlock::Image { src, .. } = b {
                let resolved = if is_remote_doc {
                    remote_blobs.get(src).cloned()
                } else {
                    resolve_image_path(doc.path.as_deref(), src)
                };
                if let Some(resolved) = resolved {
                    if let Some(cached) = editor.image_cache.get(&resolved) {
                        cached_images.push((
                            resolved,
                            cached.data.clone(),
                            cached.width,
                            cached.height,
                        ));
                    } else if editor.image_loading.contains(&resolved) {
                        skip_image_loads.push(resolved);
                    }
                }
            }
        }
        ProseSnapshot {
            text,
            doc_path: doc.path.clone(),
            view: p.view.clone(),
            parsed: p.parsed.clone(),
            stats: p.stats.clone(),
            cursor,
            selection,
            cursor_visible,
            block_cursor,
            extra_cursor_offsets,
            text_scale_steps,
            spell_ranges,
            grammar_ranges,
            search_ranges,
            ensure_cursor: p.ensure_cursor_visible,
            cached_images,
            skip_image_loads,
            is_remote_doc,
            remote_blobs,
            code_spans_by_block: Vec::new(),
        }
    };

    // Pre-compute Tree-sitter syntax highlights for every fenced code block via ProseDoc's cache
    // (resolving each face's theme color right here so `theme` isn't borrowed across `cx` updates).
    let blocks_needing_hl: Vec<(usize, String, String)> = snap
        .parsed
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| {
            if let ProseBlock::CodeBlock {
                lang, code_lines, ..
            } = b
                && !lang.is_empty()
                && !code_lines.is_empty()
            {
                let joined: String = code_lines
                    .iter()
                    .map(|r| &snap.text[r.clone()])
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((idx, lang.clone(), joined))
            } else {
                None
            }
        })
        .collect();
    if !blocks_needing_hl.is_empty() {
        let mut raw_hl: Vec<RawBlockHighlights> = Vec::new();
        editor_entity.update(cx, |editor, _| {
            if let Some(p) = editor.pane_prose_mut(pane) {
                for (idx, lang, code) in &blocks_needing_hl {
                    let spans = p.highlight_code(lang, code).to_vec();
                    raw_hl.push((*idx, spans));
                }
            }
        });
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        for (idx, spans) in raw_hl {
            let colored = spans
                .into_iter()
                .filter_map(|(r, f)| f.map(|face| (r, theme_hl_color(theme, face.name(), fg))))
                .collect();
            snap.code_spans_by_block.push((idx, colored));
        }
    }

    Some(snap)
}

fn compute_prose_scroll(
    view: &crate::prose::ProseView,
    ensure_cursor: bool,
    cursor_doc_y: Option<(f32, f32)>,
    content_height: f32,
    body_h: f32,
) -> (f32, Option<f32>) {
    let max_scroll = (content_height - body_h).max(0.0);
    let mut scroll_y = view.scroll_y.clamp(0.0, max_scroll);
    let mut adjusted_scroll = None;
    if ensure_cursor && let Some((ctop, cbot)) = cursor_doc_y {
        let desired = if view.typewriter {
            let mid = (ctop + cbot) * 0.5;
            (mid - body_h * 0.42).clamp(0.0, max_scroll)
        } else {
            let top_margin = 44.0;
            let bot_margin = 56.0;
            if ctop < scroll_y + top_margin {
                (ctop - top_margin).clamp(0.0, max_scroll)
            } else if cbot > scroll_y + body_h - bot_margin {
                (cbot - body_h + bot_margin).clamp(0.0, max_scroll)
            } else {
                scroll_y
            }
        };
        scroll_y = desired;
        adjusted_scroll = Some(scroll_y);
    } else if (scroll_y - view.scroll_y).abs() > 0.5 {
        adjusted_scroll = Some(scroll_y);
    }
    (scroll_y, adjusted_scroll)
}

/// Pass 1: Lay out all parsed Markdown blocks into document-coordinate lines,
/// quads, images, labels, and margin notes.
fn layout_prose_blocks(
    ctx: &ProsePassCtx<'_>,
    focus_keep: Option<Range<usize>>,
    window: &mut Window,
) -> ProseDocPass {
    let ProseSnapshot {
        text,
        doc_path,
        view,
        parsed,
        cursor,
        selection,
        spell_ranges,
        grammar_ranges,
        search_ranges,
        cached_images,
        skip_image_loads,
        is_remote_doc,
        remote_blobs,
        code_spans_by_block,
        ..
    } = ctx.snap;
    let cursor = *cursor;
    let is_remote_doc = *is_remote_doc;
    let pal = ctx.pal;
    let ProseFonts {
        body_font,
        body_bold,
        body_italic,
        body_bold_italic,
        mono_font,
        ui_font,
        ui_bold,
    } = ctx.fonts;
    let ProseMetrics {
        col_x,
        col_w,
        body_size,
        body_lh,
        code_size,
        code_lh,
        show_margin_notes,
        ..
    } = *ctx.metrics;

    let mut doc_y: f32 = if view.show_toolbar { 22.0 } else { 34.0 };
    let mut doc_lines: Vec<DocLine> = Vec::new();
    let mut doc_quads: Vec<DocQuad> = Vec::new();
    let mut doc_labels: Vec<DocLabel> = Vec::new();
    let mut doc_images: Vec<DocImage> = Vec::new();
    let mut doc_fm_hit: Option<DocFrontmatterHit> = None;
    let mut doc_margin_notes: Vec<DocMarginNote> = Vec::new();
    let mut images_to_load: Vec<PathBuf> = Vec::new();
    let mut cursor_doc_y: Option<(f32, f32)> = None;

    for (block_idx, block) in parsed.blocks.iter().enumerate() {
        match block {
            ProseBlock::Frontmatter(fm) => {
                let cursor_in_fm = cursor_or_sel_touches(&fm.range, cursor, selection.as_ref());
                if view.collapse_frontmatter && !cursor_in_fm {
                    let card_h = layout_frontmatter_card(
                        fm,
                        col_x,
                        doc_y,
                        col_w,
                        body_bold,
                        ui_font,
                        ui_bold,
                        pal,
                        window,
                        &mut doc_quads,
                        &mut doc_labels,
                    );
                    doc_fm_hit = Some(DocFrontmatterHit {
                        x: col_x,
                        y: doc_y,
                        w: col_w,
                        h: card_h,
                    });
                    doc_y += card_h + 24.0;
                } else {
                    // Expanded editable frontmatter block in monospace card.
                    let pad = 14.0;
                    let card_start_y = doc_y;
                    doc_y += pad;
                    let fm_text = &text[fm.range.clone()];
                    let mut line_start = fm.range.start;
                    for raw_line in fm_text.split('\n') {
                        let clean = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                        let lr = line_start..(line_start + clean.len());
                        let is_delim = clean.trim() == "---" || clean.trim() == "+++";
                        let base_col = if is_delim { pal.dim } else { pal.muted };
                        let wrapped = shape_simple_wrapped(
                            clean,
                            mono_font,
                            px(code_size),
                            base_col,
                            Some(px((col_w - pad * 2.0).max(80.0))),
                            window,
                        );
                        let h = f32::from(wrapped.size(px(code_lh)).height);
                        if cursor >= lr.start && cursor <= lr.end {
                            cursor_doc_y = Some((doc_y, doc_y + h));
                        }
                        doc_lines.push(DocLine {
                            range: lr,
                            holes: Vec::new(),
                            wrapped,
                            doc_x: col_x + pad,
                            doc_y,
                            line_height: px(code_lh),
                            total_height: h,
                            paint_bg: false,
                        });
                        doc_y += h;
                        line_start += raw_line.len() + 1;
                    }
                    doc_y += pad;
                    let card_h = doc_y - card_start_y;
                    doc_quads.push(DocQuad {
                        x: col_x,
                        y: card_start_y,
                        w: col_w,
                        h: card_h,
                        color: pal.card_bg,
                        radius: 8.0,
                        border: Some(pal.card_border),
                    });
                    doc_fm_hit = Some(DocFrontmatterHit {
                        x: col_x + col_w - 76.0,
                        y: card_start_y + 6.0,
                        w: 68.0,
                        h: 20.0,
                    });
                    if let Some(lbl) = shape_single("Collapse", px(11.0), ui_font, pal.dim, window)
                    {
                        doc_labels.push(DocLabel {
                            line: lbl,
                            doc_x: col_x + col_w - 64.0,
                            doc_y: card_start_y + 8.0,
                            line_height: px(16.0),
                        });
                    }
                    doc_y += 22.0;
                }
            }

            ProseBlock::Blank { range } => {
                let is_active = cursor >= range.start && cursor <= range.end;
                let h = if is_active {
                    body_lh
                } else {
                    (body_lh * 0.52).round()
                };
                let wrapped = WrappedLine::default();
                if is_active {
                    cursor_doc_y = Some((doc_y, doc_y + h));
                }
                doc_lines.push(DocLine {
                    range: range.clone(),
                    holes: Vec::new(),
                    wrapped,
                    doc_x: col_x,
                    doc_y,
                    line_height: px(h),
                    total_height: h,
                    paint_bg: false,
                });
                doc_y += h;
            }

            ProseBlock::Heading {
                level,
                range,
                marker,
                ..
            } => {
                let (scale, top_gap, bot_gap) = match level {
                    1 => (1.85, 18.0, 12.0),
                    2 => (1.42, 22.0, 8.0),
                    3 => (1.18, 16.0, 6.0),
                    _ => (1.05, 12.0, 4.0),
                };
                if doc_y > 40.0 {
                    doc_y += top_gap;
                }
                let h_size = (body_size * scale).round();
                let h_lh = (h_size * 1.28).round();
                let raw = &text[range.clone()];

                // Always conceal heading `#` markers in writer mode (raw mode shows them).
                let mut holes = Vec::new();
                if marker.end > marker.start {
                    holes.push(0..(marker.end - range.start));
                }
                let h_color = if focus_keep
                    .as_ref()
                    .is_some_and(|fk| range.end < fk.start || range.start > fk.end)
                {
                    Hsla {
                        alpha: 0.30,
                        ..pal.heading
                    }
                } else {
                    pal.heading
                };

                let base = RunStyle {
                    font: body_bold.clone(),
                    color: h_color,
                    background: None,
                    underline: None,
                    strikethrough: false,
                };
                let mut sb = StyledBuilder::new(raw.len(), base);
                let spans = parse_inline_spans(raw, range.start);
                apply_inline_spans(
                    &mut sb,
                    &spans,
                    raw,
                    range.start,
                    cursor,
                    &mut holes,
                    body_bold,
                    body_bold_italic,
                    body_bold_italic,
                    mono_font,
                    pal,
                );
                apply_spell_and_search(
                    &mut sb,
                    range,
                    spell_ranges,
                    grammar_ranges,
                    search_ranges,
                    pal,
                );
                let holes = normalize_holes(holes, raw.len());
                let (disp, runs) = sb.finish(raw, &holes);
                let wrapped = shape_wrapped_runs(disp, px(h_size), &runs, Some(px(col_w)), window);
                let h = f32::from(wrapped.size(px(h_lh)).height);
                if cursor >= range.start && cursor <= range.end {
                    cursor_doc_y = Some((doc_y, doc_y + h));
                }
                doc_lines.push(DocLine {
                    range: range.clone(),
                    holes,
                    wrapped,
                    doc_x: col_x,
                    doc_y,
                    line_height: px(h_lh),
                    total_height: h,
                    paint_bg: true,
                });
                doc_y += h + bot_gap;
                if *level == 1 {
                    doc_quads.push(DocQuad {
                        x: col_x,
                        y: doc_y - 4.0,
                        w: col_w * 0.22,
                        h: 1.5,
                        color: pal.rule,
                        radius: 1.0,
                        border: None,
                    });
                    doc_y += 6.0;
                }
            }

            ProseBlock::Paragraph {
                lines,
                range,
                follows_paragraph,
            } => {
                let para_start_y = doc_y;
                let para_rhythms = if view.lens == ProseLens::Rhythm {
                    sentence_rhythms(text, range.clone())
                } else {
                    Vec::new()
                };
                let para_dialogue = if view.lens == ProseLens::Dialogue {
                    dialogue_ranges(&text[range.clone()], range.start)
                } else {
                    Vec::new()
                };
                let para_echo = if view.lens == ProseLens::Echo {
                    echo_and_crutch_ranges(&text[range.clone()], range.start)
                } else {
                    Vec::new()
                };

                let mut block_footnotes: Vec<String> = Vec::new();
                for (li, lr) in lines.iter().enumerate() {
                    let raw = &text[lr.clone()];
                    for fid in collect_footnote_refs(raw) {
                        if !block_footnotes.contains(&fid) {
                            block_footnotes.push(fid);
                        }
                    }

                    let indent = if view.book_indent && *follows_paragraph && li == 0 {
                        28.0
                    } else {
                        0.0
                    };
                    let line_w = (col_w - indent).max(120.0);
                    let (wrapped, holes, paint_bg) = shape_prose_line(
                        raw,
                        lr,
                        cursor,
                        selection.as_ref(),
                        focus_keep.as_ref(),
                        view.lens,
                        &para_rhythms,
                        &para_dialogue,
                        &para_echo,
                        spell_ranges,
                        grammar_ranges,
                        search_ranges,
                        body_font,
                        body_bold,
                        body_italic,
                        body_bold_italic,
                        mono_font,
                        px(body_size),
                        Some(px(line_w)),
                        pal.fg,
                        pal,
                        window,
                    );
                    let h = f32::from(wrapped.size(px(body_lh)).height);
                    if cursor >= lr.start && cursor <= lr.end {
                        cursor_doc_y = Some((doc_y, doc_y + h));
                    }
                    doc_lines.push(DocLine {
                        range: lr.clone(),
                        holes,
                        wrapped,
                        doc_x: col_x + indent,
                        doc_y,
                        line_height: px(body_lh),
                        total_height: h,
                        paint_bg,
                    });
                    doc_y += h;
                }

                // Anchor any cited footnote definitions in the right margin!
                for fid in block_footnotes {
                    if let Some(fdef) = parsed.footnotes.get(&fid) {
                        doc_margin_notes.push(DocMarginNote {
                            doc_y: para_start_y,
                            note: MarginNote {
                                kind: MarginNoteKind::Footnote,
                                label: fid,
                                body: fdef.body.clone(),
                                target_offset: fdef.range.start,
                            },
                        });
                    }
                }
                doc_y += 4.0;
            }

            ProseBlock::Blockquote { lines, range } => {
                let q_start_y = doc_y + 2.0;
                let pad_left = 20.0;
                let line_w = (col_w - pad_left).max(120.0);
                let q_rhythms = if view.lens == ProseLens::Rhythm {
                    sentence_rhythms(text, range.clone())
                } else {
                    Vec::new()
                };
                let q_dialogue = if view.lens == ProseLens::Dialogue {
                    dialogue_ranges(&text[range.clone()], range.start)
                } else {
                    Vec::new()
                };
                let q_echo = if view.lens == ProseLens::Echo {
                    echo_and_crutch_ranges(&text[range.clone()], range.start)
                } else {
                    Vec::new()
                };

                for (lr, marker) in lines {
                    let raw = &text[lr.clone()];
                    // Always conceal `> ` blockquote prefix in writer mode.
                    let mut extra_holes = Vec::new();
                    if marker.end > marker.start {
                        extra_holes.push(0..(marker.end - lr.start));
                    }
                    let (wrapped, mut holes, paint_bg) = shape_prose_line_with_prefix(
                        raw,
                        lr,
                        extra_holes,
                        cursor,
                        focus_keep.as_ref(),
                        view.lens,
                        &q_rhythms,
                        &q_dialogue,
                        &q_echo,
                        spell_ranges,
                        grammar_ranges,
                        search_ranges,
                        body_italic,
                        body_bold_italic,
                        body_italic,
                        body_bold_italic,
                        mono_font,
                        px(body_size),
                        Some(px(line_w)),
                        pal.quote_fg,
                        pal,
                        window,
                    );
                    holes.sort_by_key(|r| r.start);
                    let h = f32::from(wrapped.size(px(body_lh)).height);
                    if cursor >= lr.start && cursor <= lr.end {
                        cursor_doc_y = Some((doc_y, doc_y + h));
                    }
                    doc_lines.push(DocLine {
                        range: lr.clone(),
                        holes,
                        wrapped,
                        doc_x: col_x + pad_left,
                        doc_y,
                        line_height: px(body_lh),
                        total_height: h,
                        paint_bg,
                    });
                    doc_y += h;
                }
                let q_h = (doc_y - q_start_y).max(body_lh);
                doc_quads.push(DocQuad {
                    x: col_x + 4.0,
                    y: q_start_y,
                    w: 3.0,
                    h: q_h,
                    color: pal.quote_bar,
                    radius: 2.0,
                    border: None,
                });
                doc_y += 6.0;
            }

            ProseBlock::CodeBlock {
                lang, code_lines, ..
            } => {
                let pad_x = 16.0;
                let pad_y = 12.0;
                let card_start_y = doc_y + 4.0;
                doc_y = card_start_y + pad_y;
                let inner_w = (col_w - pad_x * 2.0).max(120.0);

                // Top-right language pill when a language tag is set.
                if !lang.is_empty()
                    && let Some(lbl) =
                        shape_single(lang.clone(), px(11.0), ui_font, pal.dim, window)
                {
                    let lw = f32::from(lbl.width);
                    doc_labels.push(DocLabel {
                        line: lbl,
                        doc_x: col_x + col_w - pad_x - lw,
                        doc_y: card_start_y + 7.0,
                        line_height: px(16.0),
                    });
                }

                // Highlighted code interior lines (opening/closing ``` fences stay hidden in writer mode).
                let hl_spans: &[(Range<usize>, Hsla)] = code_spans_by_block
                    .iter()
                    .find(|(idx, _)| *idx == block_idx)
                    .map_or(&[], |(_, s)| s.as_slice());

                let mut joined_off = 0usize;
                for lr in code_lines {
                    let raw = &text[lr.clone()];
                    let line_end_joined = joined_off + raw.len();
                    let base = RunStyle {
                        font: mono_font.clone(),
                        color: pal.fg,
                        background: None,
                        underline: None,
                        strikethrough: false,
                    };
                    let mut sb = StyledBuilder::new(raw.len(), base);
                    for (sp_range, col) in hl_spans {
                        if sp_range.end <= joined_off || sp_range.start >= line_end_joined {
                            continue;
                        }
                        let a = sp_range.start.saturating_sub(joined_off);
                        let b = sp_range.end.min(line_end_joined) - joined_off;
                        let col = *col;
                        sb.paint_range(a..b, |st| {
                            st.color = col;
                        });
                    }
                    let (disp, runs) = sb.finish(raw, &[]);
                    let wrapped =
                        shape_wrapped_runs(disp, px(code_size), &runs, Some(px(inner_w)), window);
                    let h = f32::from(wrapped.size(px(code_lh)).height);
                    if cursor >= lr.start && cursor <= lr.end {
                        cursor_doc_y = Some((doc_y, doc_y + h));
                    }
                    doc_lines.push(DocLine {
                        range: lr.clone(),
                        holes: Vec::new(),
                        wrapped,
                        doc_x: col_x + pad_x,
                        doc_y,
                        line_height: px(code_lh),
                        total_height: h,
                        paint_bg: false,
                    });
                    doc_y += h;
                    joined_off = line_end_joined + 1;
                }

                doc_y += pad_y;
                let card_h = (doc_y - card_start_y).max(code_lh + pad_y * 2.0);
                doc_quads.push(DocQuad {
                    x: col_x,
                    y: card_start_y,
                    w: col_w,
                    h: card_h,
                    color: pal.code_bg,
                    radius: 8.0,
                    border: Some(pal.card_border),
                });
                doc_y += 10.0;
            }

            ProseBlock::ListItem {
                indent,
                marker,
                range,
                prefix,
                ..
            } => {
                let raw = &text[range.clone()];
                let level_px = (*indent as f32 * 9.0).min(72.0);
                let gutter = 24.0;
                let text_x = col_x + level_px + gutter;
                let line_w = (col_w - level_px - gutter).max(120.0);

                // Always render hanging bullet / number / checkbox and hide raw prefix.
                let glyph = match marker {
                    ListMarker::Bullet => "•".to_string(),
                    ListMarker::Ordered(n) => n.clone(),
                    ListMarker::Task { checked: true } => "☑".to_string(),
                    ListMarker::Task { checked: false } => "☐".to_string(),
                };
                let glyph_col = match marker {
                    ListMarker::Task { checked: true } => pal.code_fg,
                    _ => pal.accent,
                };
                if let Some(lbl) =
                    shape_single(glyph, px(body_size * 0.92), ui_font, glyph_col, window)
                {
                    doc_labels.push(DocLabel {
                        line: lbl,
                        doc_x: col_x + level_px + 4.0,
                        doc_y,
                        line_height: px(body_lh),
                    });
                }

                let extra_holes = if prefix.end > prefix.start {
                    single_hole(0..(prefix.end - range.start))
                } else {
                    Vec::new()
                };
                let (wrapped, holes, paint_bg) = shape_prose_line_with_prefix(
                    raw,
                    range,
                    extra_holes,
                    cursor,
                    focus_keep.as_ref(),
                    ProseLens::Off,
                    &[],
                    &[],
                    &[],
                    spell_ranges,
                    grammar_ranges,
                    search_ranges,
                    body_font,
                    body_bold,
                    body_italic,
                    body_bold_italic,
                    mono_font,
                    px(body_size),
                    Some(px(line_w)),
                    pal.fg,
                    pal,
                    window,
                );
                let h = f32::from(wrapped.size(px(body_lh)).height);
                if cursor >= range.start && cursor <= range.end {
                    cursor_doc_y = Some((doc_y, doc_y + h));
                }
                doc_lines.push(DocLine {
                    range: range.clone(),
                    holes,
                    wrapped,
                    doc_x: text_x,
                    doc_y,
                    line_height: px(body_lh),
                    total_height: h,
                    paint_bg,
                });
                doc_y += h + 2.0;
            }

            ProseBlock::SceneBreak { range } => {
                // Always render centered editorial ornament (`*   *   *`) in writer mode.
                let h = (body_lh * 1.35).round();
                if let Some(lbl) = shape_single(
                    "*   *   *",
                    px(body_size * 0.95),
                    body_font,
                    pal.dim,
                    window,
                ) {
                    let lw = f32::from(lbl.width);
                    doc_labels.push(DocLabel {
                        line: lbl,
                        doc_x: col_x + (col_w - lw) * 0.5,
                        doc_y: doc_y + (h - body_lh) * 0.5,
                        line_height: px(body_lh),
                    });
                }
                if cursor >= range.start && cursor <= range.end {
                    cursor_doc_y = Some((doc_y, doc_y + h));
                }
                doc_lines.push(DocLine {
                    range: range.clone(),
                    holes: single_hole(0..(range.end - range.start)),
                    wrapped: WrappedLine::default(),
                    doc_x: col_x,
                    doc_y,
                    line_height: px(h),
                    total_height: h,
                    paint_bg: false,
                });
                doc_y += h + 6.0;
            }

            ProseBlock::Image { alt, src, range } => {
                let resolved = if is_remote_doc {
                    remote_blobs.get(src).cloned()
                } else {
                    resolve_image_path(doc_path.as_deref(), src)
                };
                let decoded = resolved.as_ref().and_then(|rp| {
                    cached_images
                        .iter()
                        .find(|(p, _, _, _)| p == rp)
                        .map(|(_, data, w, h)| (data.clone(), *w, *h))
                });
                if decoded.is_none()
                    && let Some(rp) = resolved
                    && !skip_image_loads.iter().any(|p| p == &rp)
                    && rp.exists()
                {
                    images_to_load.push(rp);
                }

                let line_active = cursor_or_sel_touches(range, cursor, selection.as_ref());
                doc_y += 6.0;
                let block_top = doc_y;

                if let Some((data, iw, ih)) = decoded {
                    let max_w = col_w.min(620.0);
                    let max_h = 420.0_f32;
                    let scale = (max_w / iw.max(1) as f32)
                        .min(max_h / ih.max(1) as f32)
                        .min(1.0);
                    let draw_w = (iw as f32 * scale).max(24.0);
                    let draw_h = (ih as f32 * scale).max(24.0);
                    let img_x = col_x + (col_w - draw_w) * 0.5;
                    doc_images.push(DocImage {
                        x: img_x,
                        y: doc_y,
                        w: draw_w,
                        h: draw_h,
                        data,
                    });
                    doc_y += draw_h + 6.0;
                } else {
                    let box_h = 44.0;
                    doc_quads.push(DocQuad {
                        x: col_x,
                        y: doc_y,
                        w: col_w,
                        h: box_h,
                        color: pal.card_bg,
                        radius: 6.0,
                        border: Some(pal.card_border),
                    });
                    let label = if alt.is_empty() {
                        format!("Image: {src}")
                    } else {
                        format!("Image: {alt} ({src})")
                    };
                    if let Some(lbl) = shape_single(label, px(12.5), ui_font, pal.dim, window) {
                        doc_labels.push(DocLabel {
                            line: lbl,
                            doc_x: col_x + 14.0,
                            doc_y: doc_y + 13.0,
                            line_height: px(18.0),
                        });
                    }
                    doc_y += box_h + 4.0;
                }

                if line_active {
                    // Reveal the editable Markdown image syntax directly
                    // beneath the preview when the cursor enters the block.
                    let raw = &text[range.clone()];
                    let pad_x = 10.0;
                    let wrapped = shape_simple_wrapped(
                        raw,
                        mono_font,
                        px(code_size * 0.92),
                        pal.muted,
                        Some(px((col_w - pad_x * 2.0).max(100.0))),
                        window,
                    );
                    let h = f32::from(wrapped.size(px(code_lh)).height);
                    let source_y = doc_y + 2.0;
                    doc_quads.push(DocQuad {
                        x: col_x,
                        y: source_y - 2.0,
                        w: col_w,
                        h: h + 4.0,
                        color: pal.card_bg,
                        radius: 5.0,
                        border: Some(pal.card_border),
                    });
                    if cursor >= range.start && cursor <= range.end {
                        cursor_doc_y = Some((source_y, source_y + h));
                    }
                    doc_lines.push(DocLine {
                        range: range.clone(),
                        holes: Vec::new(),
                        wrapped,
                        doc_x: col_x + pad_x,
                        doc_y: source_y,
                        line_height: px(code_lh),
                        total_height: h,
                        paint_bg: false,
                    });
                    doc_y = source_y + h + 10.0;
                } else {
                    if !alt.is_empty()
                        && let Some(cap) = shape_single(
                            alt.clone(),
                            px(body_size * 0.80),
                            body_italic,
                            pal.muted,
                            window,
                        )
                    {
                        let cw = f32::from(cap.width);
                        doc_labels.push(DocLabel {
                            line: cap,
                            doc_x: col_x + (col_w - cw) * 0.5,
                            doc_y,
                            line_height: px(20.0),
                        });
                        doc_y += 22.0;
                    }

                    let hit_h = (doc_y - block_top).max(20.0);
                    doc_lines.push(DocLine {
                        range: range.clone(),
                        holes: single_hole(0..(range.end - range.start)),
                        wrapped: WrappedLine::default(),
                        doc_x: col_x,
                        doc_y: block_top,
                        line_height: px(hit_h),
                        total_height: hit_h,
                        paint_bg: false,
                    });
                    doc_y += 10.0;
                }
            }

            ProseBlock::FootnoteDef {
                id, range, prefix, ..
            } => {
                let raw = &text[range.clone()];
                let fn_size = (body_size * 0.86).round();
                let fn_lh = (fn_size * 1.55).round();
                let badge_w = 28.0;
                if let Some(lbl) =
                    shape_single(format!("[{id}]"), px(11.5), ui_bold, pal.link, window)
                {
                    doc_labels.push(DocLabel {
                        line: lbl,
                        doc_x: col_x,
                        doc_y: doc_y + 2.0,
                        line_height: px(fn_lh),
                    });
                }
                let extra_holes = single_hole(0..(prefix.end - range.start));
                let (wrapped, holes, paint_bg) = shape_prose_line_with_prefix(
                    raw,
                    range,
                    extra_holes,
                    cursor,
                    focus_keep.as_ref(),
                    ProseLens::Off,
                    &[],
                    &[],
                    &[],
                    spell_ranges,
                    grammar_ranges,
                    search_ranges,
                    body_font,
                    body_bold,
                    body_italic,
                    body_bold_italic,
                    mono_font,
                    px(fn_size),
                    Some(px((col_w - badge_w).max(120.0))),
                    pal.muted,
                    pal,
                    window,
                );
                let h = f32::from(wrapped.size(px(fn_lh)).height);
                if cursor >= range.start && cursor <= range.end {
                    cursor_doc_y = Some((doc_y, doc_y + h));
                }
                doc_lines.push(DocLine {
                    range: range.clone(),
                    holes,
                    wrapped,
                    doc_x: col_x + badge_w,
                    doc_y,
                    line_height: px(fn_lh),
                    total_height: h,
                    paint_bg,
                });
                doc_y += h + 4.0;
            }

            ProseBlock::Comment { body, range } => {
                let line_active = cursor_or_sel_touches(range, cursor, selection.as_ref());
                if show_margin_notes && !line_active {
                    // Park editorial notes neatly in the right margin!
                    doc_margin_notes.push(DocMarginNote {
                        doc_y: (doc_y - body_lh).max(24.0),
                        note: MarginNote {
                            kind: MarginNoteKind::Editorial,
                            label: "NOTE".to_string(),
                            body: body.clone(),
                            target_offset: range.start,
                        },
                    });
                    doc_lines.push(DocLine {
                        range: range.clone(),
                        holes: single_hole(0..(range.end - range.start)),
                        wrapped: WrappedLine::default(),
                        doc_x: col_x,
                        doc_y,
                        line_height: px(4.0),
                        total_height: 4.0,
                        paint_bg: false,
                    });
                } else {
                    let raw = &text[range.clone()];
                    let pad_x = 10.0;
                    let wrapped = shape_simple_wrapped(
                        raw,
                        mono_font,
                        px(code_size * 0.92),
                        pal.dim,
                        Some(px((col_w - pad_x * 2.0).max(100.0))),
                        window,
                    );
                    let h = f32::from(wrapped.size(px(code_lh)).height);
                    if cursor >= range.start && cursor <= range.end {
                        cursor_doc_y = Some((doc_y, doc_y + h));
                    }
                    doc_quads.push(DocQuad {
                        x: col_x,
                        y: doc_y - 2.0,
                        w: col_w,
                        h: h + 4.0,
                        color: pal.card_bg,
                        radius: 5.0,
                        border: Some(pal.card_border),
                    });
                    doc_lines.push(DocLine {
                        range: range.clone(),
                        holes: Vec::new(),
                        wrapped,
                        doc_x: col_x + pad_x,
                        doc_y,
                        line_height: px(code_lh),
                        total_height: h,
                        paint_bg: false,
                    });
                    doc_y += h + 8.0;
                }
            }
        }
    }

    ProseDocPass {
        doc_y,
        doc_lines,
        doc_quads,
        doc_labels,
        doc_images,
        doc_fm_hit,
        doc_margin_notes,
        images_to_load,
        cursor_doc_y,
    }
}

/// Pass 2: Convert document-coordinate primitives into screen-space quads,
/// images, labels, hit-testable lines, selection highlights, and carets.
fn emit_prose_screen_pass(
    ctx: &ProsePassCtx<'_>,
    doc_pass: ProseDocPass,
    scroll_y: f32,
) -> ProseScreenPass {
    let ProseSnapshot {
        cursor,
        selection,
        cursor_visible,
        block_cursor,
        extra_cursor_offsets,
        ..
    } = ctx.snap;
    let cursor = *cursor;
    let cursor_visible = *cursor_visible;
    let block_cursor = *block_cursor;
    let pal = ctx.pal;
    let ProseMetrics {
        bounds,
        body_y,
        body_h,
        body_size,
        body_lh,
        ..
    } = *ctx.metrics;
    let ProseDocPass {
        doc_lines,
        doc_quads,
        doc_labels,
        doc_images,
        doc_fm_hit,
        ..
    } = doc_pass;

    let mut under: Vec<PaintQuad> = Vec::new();
    let mut images_out: Vec<(Bounds<Pixels>, Arc<RenderImage>)> = Vec::new();
    let mut labels_out: Vec<SingleText> = Vec::new();
    let mut hit_lines: Vec<ProseLineHit> = Vec::new();
    let mut targets: Vec<ProseClickTarget> = Vec::new();
    let mut hand_hitboxes: Vec<Bounds<Pixels>> = Vec::new();
    let mut cursor_quad: Option<PaintQuad> = None;
    let mut extra_cursors: Vec<PaintQuad> = Vec::new();

    // Subtle background fill.
    under.push(PaintQuad::new(bounds).background(pal.bg));

    let vis_top = body_y - 80.0;
    let vis_bot = body_y + body_h + 80.0;

    for q in doc_quads {
        let sy = body_y + q.y - scroll_y;
        if sy + q.h < vis_top || sy > vis_bot {
            continue;
        }
        let b = rect(q.x, sy, q.w, q.h);
        under.push(
            PaintQuad::new(b)
                .background(q.color)
                .corner_radii(Corners::all(px(q.radius))),
        );
        if let Some(bc) = q.border {
            push_border(&mut under, q.x, sy, q.w, q.h, 1.0, bc);
        }
    }

    if let Some(fmh) = doc_fm_hit {
        let sy = body_y + fmh.y - scroll_y;
        if sy + fmh.h >= body_y && sy <= body_y + body_h {
            let b = rect(fmh.x, sy, fmh.w, fmh.h);
            targets.push(ProseClickTarget::FrontmatterToggle { bounds: b });
            hand_hitboxes.push(b);
        }
    }

    for im in doc_images {
        let sy = body_y + im.y - scroll_y;
        if sy + im.h < vis_top || sy > vis_bot {
            continue;
        }
        images_out.push((rect(im.x, sy, im.w, im.h), im.data));
    }

    for lbl in doc_labels {
        let sy = body_y + lbl.doc_y - scroll_y;
        if sy + f32::from(lbl.line_height) < vis_top || sy > vis_bot {
            continue;
        }
        labels_out.push(SingleText {
            line: lbl.line,
            origin: point(px(lbl.doc_x), px(sy)),
            line_height: lbl.line_height,
        });
    }

    for dl in doc_lines {
        let sy = body_y + dl.doc_y - scroll_y;
        let origin = point(px(dl.doc_x), px(sy));
        let visible = sy + dl.total_height >= vis_top && sy <= vis_bot;

        // Selection highlight on visible lines.
        if visible
            && let Some(sel) = &selection
            && sel.start < dl.range.end
            && sel.end > dl.range.start
        {
            let a = sel.start.saturating_sub(dl.range.start);
            let b = (sel.end - dl.range.start).min(dl.range.end - dl.range.start);
            let da = rel_to_display(a, &dl.holes);
            let db = rel_to_display(b, &dl.holes);
            push_wrapped_selection(
                &mut under,
                &dl.wrapped,
                origin,
                dl.line_height,
                da,
                db,
                pal.selection,
            );
        }

        // Cursor on this line.
        if visible && cursor_visible && cursor >= dl.range.start && cursor <= dl.range.end {
            let rel = cursor - dl.range.start;
            let disp = rel_to_display(rel, &dl.holes);
            if let Some(local) = dl.wrapped.position_for_index(disp, dl.line_height) {
                let cw = if block_cursor {
                    (body_size * 0.56).max(8.0)
                } else {
                    2.0
                };
                let eff_lh = f32::from(dl.line_height).max(body_lh);
                let ch = (eff_lh * 0.78).round();
                let cy_off = (f32::from(dl.line_height) - ch) * 0.5;
                let col = if block_cursor {
                    Hsla {
                        alpha: 0.45,
                        ..pal.cursor
                    }
                } else {
                    pal.cursor
                };
                cursor_quad = Some(
                    PaintQuad::new(rect(
                        f32::from(origin.x + local.x),
                        f32::from(origin.y + local.y) + cy_off,
                        cw,
                        ch,
                    ))
                    .background(col)
                    .corner_radii(Corners::all(px(1.0))),
                );
            }
        }

        // Secondary / remote multiplexer peer cursors on this line.
        if visible && !extra_cursor_offsets.is_empty() {
            let eff_lh = f32::from(dl.line_height).max(body_lh);
            let ch = (eff_lh * 0.78).round();
            let cy_off = (f32::from(dl.line_height) - ch) * 0.5;
            let peer_col = Hsla {
                alpha: 0.75,
                ..pal.accent
            };
            for &ec in extra_cursor_offsets {
                if ec >= dl.range.start
                    && ec <= dl.range.end
                    && let Some(local) = dl.wrapped.position_for_index(
                        rel_to_display(ec - dl.range.start, &dl.holes),
                        dl.line_height,
                    )
                {
                    extra_cursors.push(
                        PaintQuad::new(rect(
                            f32::from(origin.x + local.x),
                            f32::from(origin.y + local.y) + cy_off,
                            2.0,
                            ch,
                        ))
                        .background(peer_col)
                        .corner_radii(Corners::all(px(1.0))),
                    );
                }
            }
        }

        hit_lines.push(ProseLineHit {
            range: dl.range,
            holes: dl.holes,
            wrapped: dl.wrapped,
            origin,
            line_height: dl.line_height,
            total_height: px(dl.total_height),
        });
        let _ = dl.paint_bg;
    }

    ProseScreenPass {
        under,
        images_out,
        labels_out,
        hit_lines,
        targets,
        hand_hitboxes,
        cursor_quad,
        extra_cursors,
    }
}

/// Ghosty top Markdown formatting toolbar.
fn build_prose_toolbar(
    ctx: &ProsePassCtx<'_>,
    chrome: &mut ProseChromePass,
    screen: &mut ProseScreenPass,
    window: &mut Window,
) {
    let ProseSnapshot {
        text,
        view,
        parsed,
        cursor,
        ..
    } = ctx.snap;
    let cursor = *cursor;
    let pal = ctx.pal;
    let ProseFonts {
        body_bold,
        body_italic,
        mono_font,
        ui_font,
        ui_bold,
        ..
    } = ctx.fonts;
    let ProseMetrics {
        y0,
        toolbar_h,
        col_x,
        col_w,
        ..
    } = *ctx.metrics;
    let chrome_quads = &mut chrome.chrome_quads;
    let chrome_texts = &mut chrome.chrome_texts;
    let targets = &mut screen.targets;
    let hand_hitboxes = &mut screen.hand_hitboxes;

    if view.show_toolbar {
        let active_fmt = detect_active_formatting(&parsed.blocks, text, cursor);
        let mouse_pos = window.mouse_position();

        #[derive(Clone, Copy)]
        enum TbFont {
            UiSemi,
            SerifBold,
            SerifItalic,
            UiStrike,
            Mono,
            Ui,
        }
        enum TbItem {
            Btn {
                label: &'static str,
                font: TbFont,
                active: bool,
                cmd: ProseCmd,
            },
            Sep,
        }

        let items = [
            TbItem::Btn {
                label: "H1",
                font: TbFont::UiSemi,
                active: active_fmt.heading == Some(1),
                cmd: ProseCmd::Heading1,
            },
            TbItem::Btn {
                label: "H2",
                font: TbFont::UiSemi,
                active: active_fmt.heading == Some(2),
                cmd: ProseCmd::Heading2,
            },
            TbItem::Btn {
                label: "H3",
                font: TbFont::UiSemi,
                active: active_fmt.heading == Some(3),
                cmd: ProseCmd::Heading3,
            },
            TbItem::Sep,
            TbItem::Btn {
                label: "B",
                font: TbFont::SerifBold,
                active: active_fmt.bold,
                cmd: ProseCmd::FormatBold,
            },
            TbItem::Btn {
                label: "I",
                font: TbFont::SerifItalic,
                active: active_fmt.italic,
                cmd: ProseCmd::FormatItalic,
            },
            TbItem::Btn {
                label: "S",
                font: TbFont::UiStrike,
                active: active_fmt.strike,
                cmd: ProseCmd::FormatStrike,
            },
            TbItem::Btn {
                label: "`c`",
                font: TbFont::Mono,
                active: active_fmt.inline_code,
                cmd: ProseCmd::FormatInlineCode,
            },
            TbItem::Btn {
                label: "Link",
                font: TbFont::Ui,
                active: active_fmt.link,
                cmd: ProseCmd::FormatLink,
            },
            TbItem::Btn {
                label: "Img",
                font: TbFont::Ui,
                active: active_fmt.image,
                cmd: ProseCmd::InsertImage,
            },
            TbItem::Sep,
            TbItem::Btn {
                label: "•",
                font: TbFont::UiSemi,
                active: active_fmt.bullet,
                cmd: ProseCmd::ToggleBullet,
            },
            TbItem::Btn {
                label: "1.",
                font: TbFont::Ui,
                active: active_fmt.ordered,
                cmd: ProseCmd::ToggleOrdered,
            },
            TbItem::Btn {
                label: "☐",
                font: TbFont::Ui,
                active: active_fmt.task,
                cmd: ProseCmd::ToggleTask,
            },
            TbItem::Btn {
                label: "“",
                font: TbFont::SerifBold,
                active: active_fmt.quote,
                cmd: ProseCmd::ToggleBlockquote,
            },
            TbItem::Btn {
                label: "```",
                font: TbFont::Mono,
                active: active_fmt.code_block,
                cmd: ProseCmd::InsertCodeBlock,
            },
            TbItem::Btn {
                label: "***",
                font: TbFont::Ui,
                active: active_fmt.scene_break,
                cmd: ProseCmd::InsertSceneBreak,
            },
            TbItem::Btn {
                label: "[^]",
                font: TbFont::Mono,
                active: active_fmt.footnote,
                cmd: ProseCmd::InsertFootnote,
            },
        ];

        let btn_h = 22.0;
        let btn_y = y0 + (toolbar_h - btn_h) * 0.5;
        let mut tx = col_x;
        let max_tx = col_x + col_w;

        for item in items {
            match item {
                TbItem::Sep => {
                    if tx + 10.0 > max_tx {
                        break;
                    }
                    chrome_quads.push(
                        PaintQuad::new(rect(tx + 4.0, btn_y + 5.0, 1.0, btn_h - 10.0)).background(
                            Hsla {
                                alpha: 0.11,
                                ..pal.fg
                            },
                        ),
                    );
                    tx += 10.0;
                }
                TbItem::Btn {
                    label,
                    font: kind,
                    active,
                    cmd,
                } => {
                    let (fnt, fsize, strike) = match kind {
                        TbFont::UiSemi => (ui_bold, px(11.5), false),
                        TbFont::SerifBold => (body_bold, px(13.0), false),
                        TbFont::SerifItalic => (body_italic, px(13.0), false),
                        TbFont::UiStrike => (ui_font, px(11.5), true),
                        TbFont::Mono => (mono_font, px(11.0), false),
                        TbFont::Ui => (ui_font, px(11.5), false),
                    };
                    // Measure once with dummy color to get exact hitbox width for hover check.
                    let Some(probe) = shape_single(label, fsize, fnt, pal.fg, window) else {
                        continue;
                    };
                    let label_w = f32::from(probe.width);
                    let pad_x = 7.0;
                    let btn_w = (label_w + pad_x * 2.0).max(24.0);
                    if tx + btn_w > max_tx {
                        break;
                    }
                    let pb = rect(tx, btn_y, btn_w, btn_h);
                    let hovered = pb.contains(&mouse_pos);

                    if active {
                        chrome_quads.push(
                            PaintQuad::new(pb)
                                .background(Hsla {
                                    alpha: 0.14,
                                    ..pal.accent
                                })
                                .corner_radii(Corners::all(px(5.0))),
                        );
                    } else if hovered {
                        chrome_quads.push(
                            PaintQuad::new(pb)
                                .background(Hsla {
                                    alpha: 0.075,
                                    ..pal.fg
                                })
                                .corner_radii(Corners::all(px(5.0))),
                        );
                    }

                    let fg = if active {
                        pal.accent
                    } else if hovered {
                        Hsla {
                            alpha: 0.86,
                            ..pal.fg
                        }
                    } else {
                        Hsla {
                            alpha: 0.36,
                            ..pal.fg
                        }
                    };

                    let run = TextRun {
                        len: label.len(),
                        font: (*fnt).clone(),
                        color: fg,
                        background_color: None,
                        underline: None,
                        strikethrough: if strike {
                            Some(gpui::StrikethroughStyle {
                                thickness: px(1.1),
                                color: Some(fg),
                            })
                        } else {
                            None
                        },
                        letter_spacing: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(SharedString::from(label), fsize, &[run]);
                    let lx = tx + (btn_w - label_w) * 0.5;
                    let ly = btn_y + (btn_h - 16.0) * 0.5;
                    chrome_texts.push(SingleText {
                        line: shaped,
                        origin: point(px(lx), px(ly)),
                        line_height: px(16.0),
                    });
                    targets.push(ProseClickTarget::ToolbarCmd { bounds: pb, cmd });
                    hand_hitboxes.push(pb);
                    tx += btn_w + 3.0;
                }
            }
        }
    }
}

/// Left-side document heading outline rail.
fn build_prose_outline_rail(
    ctx: &ProsePassCtx<'_>,
    chrome: &mut ProseChromePass,
    screen: &mut ProseScreenPass,
    window: &mut Window,
) {
    let ProseSnapshot { parsed, cursor, .. } = ctx.snap;
    let pal = ctx.pal;
    let ProseFonts {
        ui_font, ui_bold, ..
    } = ctx.fonts;
    let ProseMetrics {
        x0,
        body_y,
        body_h,
        show_outline,
        ..
    } = *ctx.metrics;
    let active_heading_idx = parsed.headings.iter().rposition(|h| h.start <= *cursor);
    let chrome_quads = &mut chrome.chrome_quads;
    let chrome_texts = &mut chrome.chrome_texts;
    let targets = &mut screen.targets;
    let hand_hitboxes = &mut screen.hand_hitboxes;

    if show_outline {
        // Subtle vertical divider separating the outline rail from the page.
        chrome_quads.push(
            PaintQuad::new(rect(x0 + OUTLINE_WIDTH - 1.0, body_y, 1.0, body_h))
                .background(pal.rule),
        );
        let mut oy = body_y + 20.0;
        if let Some(hdr) = shape_single("OUTLINE", px(10.5), ui_bold, pal.dim, window) {
            chrome_texts.push(SingleText {
                line: hdr,
                origin: point(px(x0 + 16.0), px(oy)),
                line_height: px(16.0),
            });
        }
        oy += 26.0;

        for (idx, h) in parsed.headings.iter().enumerate() {
            if oy + 24.0 > body_y + body_h - 12.0 {
                break;
            }
            let is_active = active_heading_idx == Some(idx);
            let indent_px = ((h.level.saturating_sub(1)) as f32 * 10.0).min(30.0);
            let item_bounds = rect(x0 + 8.0, oy - 2.0, OUTLINE_WIDTH - 18.0, 24.0);
            if is_active {
                chrome_quads.push(
                    PaintQuad::new(item_bounds)
                        .background(pal.active_pill_bg)
                        .corner_radii(Corners::all(px(5.0))),
                );
                chrome_quads.push(
                    PaintQuad::new(rect(x0 + 8.0, oy + 2.0, 2.5, 16.0))
                        .background(pal.accent)
                        .corner_radii(Corners::all(px(1.5))),
                );
            }

            let max_chars = ((OUTLINE_WIDTH - 64.0 - indent_px) / 6.5).max(8.0) as usize;
            let title = truncate_chars(&h.title, max_chars);
            let col = if is_active { pal.fg } else { pal.muted };
            let fnt = if h.level == 1 || is_active {
                ui_bold
            } else {
                ui_font
            };
            if let Some(lbl) = shape_single(title, px(12.0), fnt, col, window) {
                chrome_texts.push(SingleText {
                    line: lbl,
                    origin: point(px(x0 + 16.0 + indent_px), px(oy + 2.0)),
                    line_height: px(18.0),
                });
            }
            // Right-aligned section word count.
            let wc = format_compact_words(h.section_words);
            if let Some(wlbl) = shape_single(wc, px(10.5), ui_font, pal.dim, window) {
                let ww = f32::from(wlbl.width);
                chrome_texts.push(SingleText {
                    line: wlbl,
                    origin: point(px(x0 + OUTLINE_WIDTH - 16.0 - ww), px(oy + 3.0)),
                    line_height: px(16.0),
                });
            }

            targets.push(ProseClickTarget::OutlineHeading {
                bounds: item_bounds,
                offset: h.content_start,
            });
            hand_hitboxes.push(item_bounds);
            oy += 26.0;
        }
    }
}

/// Right-side Tufte margin sidenotes (footnotes and editorial HTML notes).
fn build_prose_margin_notes(
    ctx: &ProsePassCtx<'_>,
    doc_margin_notes: Vec<DocMarginNote>,
    scroll_y: f32,
    chrome: &mut ProseChromePass,
    screen: &mut ProseScreenPass,
    window: &mut Window,
) {
    let pal = ctx.pal;
    let ProseFonts {
        ui_font, ui_bold, ..
    } = ctx.fonts;
    let ProseMetrics {
        body_y,
        body_h,
        margin_x,
        show_margin_notes,
        ..
    } = *ctx.metrics;
    let chrome_quads = &mut chrome.chrome_quads;
    let chrome_texts = &mut chrome.chrome_texts;
    let targets = &mut screen.targets;
    let hand_hitboxes = &mut screen.hand_hitboxes;

    // Right Margin Sidenotes (Tufte-style footnotes & editorial HTML notes).
    if show_margin_notes && !doc_margin_notes.is_empty() {
        let mut min_next_y = body_y + 18.0;
        for mn in doc_margin_notes {
            let desired_y = (body_y + mn.doc_y - scroll_y).max(min_next_y);
            let note_lines = wrap_short_text(&mn.note.body, 28);
            let note_h = 22.0 + (note_lines.len().min(4) as f32) * 16.0 + 8.0;
            if desired_y + note_h < body_y || desired_y > body_y + body_h - 12.0 {
                min_next_y = desired_y + note_h + 10.0;
                continue;
            }
            let card = rect(margin_x, desired_y, MARGIN_RAIL_WIDTH, note_h);
            chrome_quads.push(
                PaintQuad::new(card)
                    .background(pal.card_bg)
                    .corner_radii(Corners::all(px(6.0))),
            );
            let bar_col = match mn.note.kind {
                MarginNoteKind::Footnote => pal.link,
                MarginNoteKind::Editorial => pal.accent,
            };
            chrome_quads.push(
                PaintQuad::new(rect(margin_x, desired_y + 4.0, 2.5, note_h - 8.0))
                    .background(bar_col)
                    .corner_radii(Corners::all(px(1.5))),
            );
            let header_label = match mn.note.kind {
                MarginNoteKind::Footnote => format!("[{}] Footnote", mn.note.label),
                MarginNoteKind::Editorial => "Editorial Note".to_string(),
            };
            if let Some(hlbl) = shape_single(header_label, px(10.5), ui_bold, bar_col, window) {
                chrome_texts.push(SingleText {
                    line: hlbl,
                    origin: point(px(margin_x + 10.0), px(desired_y + 5.0)),
                    line_height: px(15.0),
                });
            }
            for (i, nl) in note_lines.iter().take(4).enumerate() {
                if let Some(blbl) = shape_single(nl.clone(), px(11.5), ui_font, pal.muted, window) {
                    chrome_texts.push(SingleText {
                        line: blbl,
                        origin: point(px(margin_x + 10.0), px(desired_y + 22.0 + i as f32 * 16.0)),
                        line_height: px(15.0),
                    });
                }
            }
            targets.push(ProseClickTarget::MarginNoteJump {
                bounds: card,
                offset: mn.note.target_offset,
            });
            hand_hitboxes.push(card);
            min_next_y = desired_y + note_h + 10.0;
        }
    }
}

/// Quiet bottom ghost statistics line (word count, read time, goal, mode flags).
fn build_prose_bottom_stats(
    ctx: &ProsePassCtx<'_>,
    chrome: &mut ProseChromePass,
    window: &mut Window,
) {
    let ProseSnapshot { view, stats, .. } = ctx.snap;
    let pal = ctx.pal;
    let ProseFonts { ui_font, .. } = ctx.fonts;
    let ProseMetrics { y0, bh, col_x, .. } = *ctx.metrics;
    let chrome_texts = &mut chrome.chrome_texts;

    let mut ghost = format!(
        "{} {}  ·  {} min read",
        format_thousands(stats.words),
        if stats.words == 1 { "word" } else { "words" },
        stats.reading_minutes
    );
    if view.word_goal > 0 {
        ghost.push_str(&format!("  ·  goal {}", format_thousands(view.word_goal)));
    }
    if view.focus != FocusMode::Off {
        ghost.push_str(&format!("  ·  focus: {}", view.focus.as_str()));
    }
    if view.lens != ProseLens::Off {
        ghost.push_str(&format!("  ·  lens: {}", view.lens.as_str()));
    }
    if view.typewriter {
        ghost.push_str("  ·  typewriter");
    }
    let ghost_color = Hsla {
        alpha: 0.36,
        ..pal.fg
    };
    if let Some(gl) = shape_single(ghost, px(11.5), ui_font, ghost_color, window) {
        chrome_texts.push(SingleText {
            line: gl,
            origin: point(px(col_x), px(y0 + bh - 24.0)),
            line_height: px(16.0),
        });
    }
}

fn detect_active_formatting(blocks: &[ProseBlock], text: &str, cursor: usize) -> ActiveFormatting {
    let mut out = ActiveFormatting::default();
    let mut active_line: Option<Range<usize>> = None;

    for b in blocks {
        let r = b.range();
        if cursor < r.start || cursor > r.end {
            continue;
        }
        match b {
            ProseBlock::Heading { level, range, .. } => {
                out.heading = Some(*level);
                active_line = Some(range.clone());
            }
            ProseBlock::Paragraph { lines, .. } => {
                active_line = lines
                    .iter()
                    .find(|lr| cursor >= lr.start && cursor <= lr.end)
                    .cloned();
            }
            ProseBlock::Blockquote { lines, .. } => {
                out.quote = true;
                active_line = lines
                    .iter()
                    .find(|(lr, _)| cursor >= lr.start && cursor <= lr.end)
                    .map(|(lr, _)| lr.clone());
            }
            ProseBlock::ListItem { marker, range, .. } => {
                match marker {
                    ListMarker::Bullet => out.bullet = true,
                    ListMarker::Ordered(_) => out.ordered = true,
                    ListMarker::Task { .. } => out.task = true,
                }
                active_line = Some(range.clone());
            }
            ProseBlock::CodeBlock { .. } => out.code_block = true,
            ProseBlock::SceneBreak { .. } => out.scene_break = true,
            ProseBlock::Image { .. } => out.image = true,
            ProseBlock::FootnoteDef { range, .. } => {
                out.footnote = true;
                active_line = Some(range.clone());
            }
            _ => {}
        }
        break;
    }

    if let Some(lr) = active_line
        && let Some(raw) = text.get(lr.clone())
    {
        for sp in parse_inline_spans(raw, lr.start) {
            if cursor >= sp.full.start && cursor <= sp.full.end {
                match sp.kind {
                    InlineKind::Bold => out.bold = true,
                    InlineKind::Italic => out.italic = true,
                    InlineKind::BoldItalic => {
                        out.bold = true;
                        out.italic = true;
                    }
                    InlineKind::Strikethrough => out.strike = true,
                    InlineKind::Code => out.inline_code = true,
                    InlineKind::Link => out.link = true,
                    InlineKind::FootnoteRef => out.footnote = true,
                }
            }
        }
        // Also glow when armed inside an empty delimiter pair (`**| **` right after clicking B).
        if let Some((kind, _, _)) = empty_pair_at_cursor(raw, lr.start, cursor) {
            match kind {
                InlineKind::Bold => out.bold = true,
                InlineKind::Italic => out.italic = true,
                InlineKind::BoldItalic => {
                    out.bold = true;
                    out.italic = true;
                }
                InlineKind::Strikethrough => out.strike = true,
                InlineKind::Code => out.inline_code = true,
                _ => {}
            }
        }
    }

    out
}

// --- Layout & styling helpers ------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn layout_frontmatter_card(
    fm: &Frontmatter,
    x: f32,
    y: f32,
    w: f32,
    title_font: &Font,
    ui_font: &Font,
    ui_bold: &Font,
    pal: &Palette,
    window: &mut Window,
    quads: &mut Vec<DocQuad>,
    labels: &mut Vec<DocLabel>,
) -> f32 {
    let pad_x = 18.0;
    let mut cy = y + 14.0;

    // Top row: Draft badge / Date / "Edit YAML" hint.
    let mut meta_x = x + pad_x;
    if fm.draft {
        let bw = 48.0;
        quads.push(DocQuad {
            x: meta_x,
            y: cy,
            w: bw,
            h: 18.0,
            color: pal.rhythm_long,
            radius: 4.0,
            border: None,
        });
        if let Some(lbl) = shape_single("DRAFT", px(10.0), ui_bold, pal.fg, window) {
            labels.push(DocLabel {
                line: lbl,
                doc_x: meta_x + 7.0,
                doc_y: cy + 2.0,
                line_height: px(14.0),
            });
        }
        meta_x += bw + 10.0;
    }
    if let Some(date) = &fm.date
        && let Some(lbl) = shape_single(date.clone(), px(11.5), ui_font, pal.dim, window)
    {
        labels.push(DocLabel {
            line: lbl,
            doc_x: meta_x,
            doc_y: cy + 1.0,
            line_height: px(16.0),
        });
    }
    if let Some(lbl) = shape_single("Edit frontmatter", px(11.0), ui_font, pal.dim, window) {
        let lw = f32::from(lbl.width);
        labels.push(DocLabel {
            line: lbl,
            doc_x: x + w - pad_x - lw,
            doc_y: cy + 1.0,
            line_height: px(16.0),
        });
    }
    cy += 24.0;

    // Title.
    if let Some(title) = &fm.title
        && let Some(lbl) = shape_single(title.clone(), px(22.0), title_font, pal.heading, window)
    {
        labels.push(DocLabel {
            line: lbl,
            doc_x: x + pad_x,
            doc_y: cy,
            line_height: px(28.0),
        });
        cy += 32.0;
    }

    // Optional summary/subtitle.
    if let Some(summary) = &fm.summary {
        let short = truncate_chars(summary, 96);
        if let Some(lbl) = shape_single(short, px(13.0), ui_font, pal.muted, window) {
            labels.push(DocLabel {
                line: lbl,
                doc_x: x + pad_x,
                doc_y: cy,
                line_height: px(18.0),
            });
            cy += 22.0;
        }
    }

    // Tags pills.
    if !fm.tags.is_empty() {
        let mut tx = x + pad_x;
        for tag in &fm.tags {
            let Some(lbl) = shape_single(format!("#{tag}"), px(11.0), ui_font, pal.link, window)
            else {
                continue;
            };
            let tw = f32::from(lbl.width) + 12.0;
            if tx + tw > x + w - pad_x {
                break;
            }
            quads.push(DocQuad {
                x: tx,
                y: cy,
                w: tw,
                h: 20.0,
                color: pal.badge_bg,
                radius: 5.0,
                border: None,
            });
            labels.push(DocLabel {
                line: lbl,
                doc_x: tx + 6.0,
                doc_y: cy + 2.0,
                line_height: px(16.0),
            });
            tx += tw + 6.0;
        }
        cy += 26.0;
    }

    cy += 8.0;
    let card_h = (cy - y).max(56.0);
    quads.push(DocQuad {
        x,
        y,
        w,
        h: card_h,
        color: pal.card_bg,
        radius: 10.0,
        border: Some(pal.card_border),
    });
    card_h
}

fn shape_simple_wrapped(
    text: &str,
    font: &Font,
    size: Pixels,
    color: Hsla,
    wrap_width: Option<Pixels>,
    window: &mut Window,
) -> WrappedLine {
    if text.is_empty() {
        return WrappedLine::default();
    }
    let runs = [TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    }];
    shape_wrapped_runs(text.to_string(), size, &runs, wrap_width, window)
}

fn shape_wrapped_runs(
    display_text: String,
    size: Pixels,
    runs: &[TextRun],
    wrap_width: Option<Pixels>,
    window: &mut Window,
) -> WrappedLine {
    if display_text.is_empty() {
        return WrappedLine::default();
    }
    window
        .text_system()
        .shape_text(
            SharedString::from(display_text),
            size,
            runs,
            wrap_width,
            None,
        )
        .map(WrappedLine::from)
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn shape_prose_line(
    raw: &str,
    lr: &Range<usize>,
    cursor: usize,
    _selection: Option<&Range<usize>>,
    focus_keep: Option<&Range<usize>>,
    lens: ProseLens,
    rhythms: &[(Range<usize>, RhythmBucket)],
    dialogue: &[Range<usize>],
    echo: &[(Range<usize>, EchoKind)],
    spell_ranges: &[Range<usize>],
    grammar_ranges: &[Range<usize>],
    search_ranges: &[Range<usize>],
    body_font: &Font,
    body_bold: &Font,
    body_italic: &Font,
    body_bold_italic: &Font,
    mono_font: &Font,
    size: Pixels,
    wrap_width: Option<Pixels>,
    base_color: Hsla,
    pal: &Palette,
    window: &mut Window,
) -> (WrappedLine, Vec<Range<usize>>, bool) {
    shape_prose_line_with_prefix(
        raw,
        lr,
        Vec::new(),
        cursor,
        focus_keep,
        lens,
        rhythms,
        dialogue,
        echo,
        spell_ranges,
        grammar_ranges,
        search_ranges,
        body_font,
        body_bold,
        body_italic,
        body_bold_italic,
        mono_font,
        size,
        wrap_width,
        base_color,
        pal,
        window,
    )
}

#[allow(clippy::too_many_arguments)]
fn shape_prose_line_with_prefix(
    raw: &str,
    lr: &Range<usize>,
    mut holes: Vec<Range<usize>>,
    cursor: usize,
    focus_keep: Option<&Range<usize>>,
    lens: ProseLens,
    rhythms: &[(Range<usize>, RhythmBucket)],
    dialogue: &[Range<usize>],
    echo: &[(Range<usize>, EchoKind)],
    spell_ranges: &[Range<usize>],
    grammar_ranges: &[Range<usize>],
    search_ranges: &[Range<usize>],
    body_font: &Font,
    body_bold: &Font,
    body_italic: &Font,
    body_bold_italic: &Font,
    mono_font: &Font,
    size: Pixels,
    wrap_width: Option<Pixels>,
    base_color: Hsla,
    pal: &Palette,
    window: &mut Window,
) -> (WrappedLine, Vec<Range<usize>>, bool) {
    let dim_color = Hsla {
        alpha: 0.28,
        ..base_color
    };

    // Start with base color (dimmed by default if Dialogue lens is active or outside focus).
    let initial_color = if lens == ProseLens::Dialogue || focus_keep.is_some() {
        dim_color
    } else {
        base_color
    };
    let base = RunStyle {
        font: body_font.clone(),
        color: initial_color,
        background: None,
        underline: None,
        strikethrough: false,
    };
    let mut sb = StyledBuilder::new(raw.len(), base);

    // Restore full brightness for the active focus scope (sentence or paragraph).
    if let Some(fk) = focus_keep
        && fk.start < lr.end
        && fk.end > lr.start
    {
        let a = fk.start.saturating_sub(lr.start);
        let b = (fk.end - lr.start).min(raw.len());
        sb.paint_range(a..b, |st| {
            if lens != ProseLens::Dialogue {
                st.color = base_color;
            }
        });
    }

    // Apply craft lenses.
    match lens {
        ProseLens::Off => {}
        ProseLens::Dialogue => {
            for dr in dialogue {
                if dr.start < lr.end && dr.end > lr.start {
                    let a = dr.start.saturating_sub(lr.start);
                    let b = (dr.end - lr.start).min(raw.len());
                    sb.paint_range(a..b, |st| {
                        st.color = base_color;
                    });
                }
            }
        }
        ProseLens::Rhythm => {
            for (rr, bucket) in rhythms {
                if rr.start < lr.end && rr.end > lr.start {
                    let a = rr.start.saturating_sub(lr.start);
                    let b = (rr.end - lr.start).min(raw.len());
                    let tint = match bucket {
                        RhythmBucket::Short => pal.rhythm_short,
                        RhythmBucket::Medium => pal.rhythm_medium,
                        RhythmBucket::Long => pal.rhythm_long,
                    };
                    sb.paint_range(a..b, |st| {
                        st.background = Some(tint);
                    });
                }
            }
        }
        ProseLens::Echo => {
            for (er, kind) in echo {
                if er.start < lr.end && er.end > lr.start {
                    let a = er.start.saturating_sub(lr.start);
                    let b = (er.end - lr.start).min(raw.len());
                    let bg = match kind {
                        EchoKind::Echo => pal.echo_bg,
                        EchoKind::Crutch => pal.crutch_bg,
                    };
                    sb.paint_range(a..b, |st| {
                        st.background = Some(bg);
                    });
                }
            }
        }
    }

    // Inline Markdown spans (bold, italic, code, links, footnotes) — delimiters stay
    // hidden in writer mode; toggle `C-c C-t` to view/edit raw Markdown syntax.
    let spans = parse_inline_spans(raw, lr.start);
    apply_inline_spans(
        &mut sb,
        &spans,
        raw,
        lr.start,
        cursor,
        &mut holes,
        body_bold,
        body_italic,
        body_bold_italic,
        mono_font,
        pal,
    );

    apply_spell_and_search(
        &mut sb,
        lr,
        spell_ranges,
        grammar_ranges,
        search_ranges,
        pal,
    );

    let holes = normalize_holes(holes, raw.len());
    let (disp, runs) = sb.finish(raw, &holes);
    let wrapped = shape_wrapped_runs(disp, size, &runs, wrap_width, window);
    (wrapped, holes, true)
}

#[allow(clippy::too_many_arguments)]
fn apply_inline_spans(
    sb: &mut StyledBuilder,
    spans: &[InlineSpan],
    raw: &str,
    line_start: usize,
    cursor: usize,
    holes: &mut Vec<Range<usize>>,
    body_bold: &Font,
    body_italic: &Font,
    body_bold_italic: &Font,
    mono_font: &Font,
    pal: &Palette,
) {
    for sp in spans {
        let rel_content = (sp.content.start - line_start)..(sp.content.end - line_start);
        match sp.kind {
            InlineKind::Bold => {
                sb.paint_range(rel_content, |st| st.font = body_bold.clone());
            }
            InlineKind::Italic => {
                sb.paint_range(rel_content, |st| st.font = body_italic.clone());
            }
            InlineKind::BoldItalic => {
                sb.paint_range(rel_content, |st| st.font = body_bold_italic.clone());
            }
            InlineKind::Strikethrough => {
                sb.paint_range(rel_content, |st| {
                    st.strikethrough = true;
                    st.color = pal.dim;
                });
            }
            InlineKind::Code => {
                sb.paint_range(rel_content, |st| {
                    st.font = mono_font.clone();
                    st.color = pal.code_fg;
                    st.background = Some(pal.code_bg);
                });
            }
            InlineKind::Link => {
                sb.paint_range(rel_content, |st| {
                    st.color = pal.link;
                    st.underline = Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(Hsla {
                            alpha: 0.55,
                            ..pal.link
                        }),
                        wavy: false,
                    });
                });
            }
            InlineKind::FootnoteRef => {
                sb.paint_range(rel_content, |st| {
                    st.color = pal.link;
                    st.background = Some(pal.badge_bg);
                });
            }
        }
        // Always conceal Markdown syntax markers in writer mode.
        for h in &sp.holes {
            holes.push((h.start - line_start)..(h.end - line_start));
        }
    }
    // Also hide empty armed delimiter pairs straddling the cursor (e.g. `**| **`
    // right after clicking Bold before typing) so raw markers never flash.
    if let Some((_, open_h, close_h)) = empty_pair_at_cursor(raw, line_start, cursor) {
        holes.push(open_h);
        holes.push(close_h);
    }
}

fn apply_spell_and_search(
    sb: &mut StyledBuilder,
    lr: &Range<usize>,
    spell_ranges: &[Range<usize>],
    grammar_ranges: &[Range<usize>],
    search_ranges: &[Range<usize>],
    pal: &Palette,
) {
    for gr in grammar_ranges {
        if gr.start < lr.end && gr.end > lr.start {
            let a = gr.start.saturating_sub(lr.start);
            let b = (gr.end - lr.start).min(lr.end - lr.start);
            sb.paint_range(a..b, |st| {
                st.underline = Some(UnderlineStyle {
                    thickness: px(1.5),
                    color: Some(pal.grammar_err),
                    wavy: true,
                });
            });
        }
    }
    for sr in spell_ranges {
        if sr.start < lr.end && sr.end > lr.start {
            let a = sr.start.saturating_sub(lr.start);
            let b = (sr.end - lr.start).min(lr.end - lr.start);
            sb.paint_range(a..b, |st| {
                st.underline = Some(UnderlineStyle {
                    thickness: px(1.5),
                    color: Some(pal.spell_err),
                    wavy: true,
                });
            });
        }
    }
    for sr in search_ranges {
        if sr.start < lr.end && sr.end > lr.start {
            let a = sr.start.saturating_sub(lr.start);
            let b = (sr.end - lr.start).min(lr.end - lr.start);
            sb.paint_range(a..b, |st| {
                st.background = Some(pal.rhythm_long);
            });
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let mut out = String::new();
    for _ in 0..max {
        match chars.next() {
            Some(c) => out.push(c),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_compact_words(n: usize) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f32 / 1000.0)
    } else {
        format!("{n}w")
    }
}

fn wrap_short_text(s: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for w in s.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > max_chars {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}
