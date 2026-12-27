//! Per-line text run construction (syntax highlighting, overlay faces, underlines, ghost runs).

use gpui::{Font, FontStyle, FontWeight, Hsla, SharedString, TextRun, UnderlineStyle, px};

use crate::theme::{Theme, Underline};
use highlights::highlight::HlSpan;

/// A plain (unstyled) text run: a single font/color with no background,
/// underline, or strikethrough. The common case for shaped UI/text lines.
pub(super) fn plain_run(len: usize, font: Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
        letter_spacing: None,
    }
}

/// The run for ghost (inline-suggestion) text: dim + italic. One constructor
/// so the spliced first line and the painted continuation lines can't drift
/// in style.
pub(super) fn ghost_run(len: usize, font: &Font, color: Hsla) -> TextRun {
    let mut run = plain_run(len, font.clone(), color);
    run.font.style = FontStyle::Italic;
    run
}

/// One styled stretch of a line, before it becomes a `TextRun`.
#[derive(Clone)]
struct Seg {
    start: usize,
    end: usize,
    color: Hsla,
    /// `None`, or `Some((style, color))` — the underline carries its own
    /// color so a squiggle can be tinted without recoloring the text under it.
    underline: Option<(Underline, Hsla)>,
    bold: bool,
    /// Background painted behind the run (`set-face-background`).
    background: Option<Hsla>,
    /// Font family override (`set-face-font`); `None` = the editor font.
    family: Option<SharedString>,
}

impl Seg {
    fn plain(start: usize, end: usize, color: Hsla, bold: bool) -> Seg {
        Seg {
            start,
            end,
            color,
            underline: None,
            bold,
            background: None,
            family: None,
        }
    }

    fn with_range(&self, start: usize, end: usize) -> Seg {
        Seg {
            start,
            end,
            ..self.clone()
        }
    }
}

/// Build the `TextRun`s for one line: tile it with the buffer's tree-sitter
/// highlight spans, then let sub-line overlay faces override on top (the Emacs
/// overlay model). With no overlays this is exactly the old syntax-only path.
#[allow(clippy::too_many_arguments)]
pub(super) fn line_runs(
    spans: &[HlSpan],
    overlays: &[(std::ops::Range<usize>, SharedString)],
    line: std::ops::Range<usize>,
    font: &Font,
    default: Hsla,
    default_bold: bool,
    theme: &Theme,
    text: Option<&str>,
) -> Vec<TextRun> {
    // 1. Base segments from syntax spans. `default_bold` styles the face-less
    //    base — a whole-line face is resolved to `default` by the caller, so
    //    its bold flag arrives here.
    let mut segs: Vec<Seg> = Vec::new();
    let mut covered = line.start;
    for span in spans {
        if span.range.end <= line.start {
            continue;
        }
        if span.range.start >= line.end {
            break;
        }
        let start = span.range.start.max(line.start);
        let end = span.range.end.min(line.end);
        if start > covered {
            segs.push(Seg::plain(covered, start, default, default_bold));
        }
        let mut seg = Seg::plain(start, end, default, default_bold);
        if let Some(i) = span.face {
            let name = i.name();
            seg.color = theme.color(name, default);
            seg.underline = theme.underline(name).map(|style| (style, seg.color));
            seg.bold = theme.is_bold(name);
        }
        segs.push(seg);
        covered = end;
    }
    if covered < line.end {
        segs.push(Seg::plain(covered, line.end, default, default_bold));
    }
    if segs.is_empty() {
        segs.push(Seg::plain(line.start, line.end, default, default_bold));
    }

    // 2. Overlay faces override their sub-range, splitting base segments. An
    //    overlay face may also carry underline (e.g. web-reader link markers)
    //    or bold. A WAVY overlay face colors only its squiggle (spellcheck
    //    style: the word keeps the color it already had); a straight-underline
    //    or plain face recolors the text as before. A face with a background
    //    (`set-face-background`) paints it; one with ONLY a background keeps
    //    everything else it lands on, so it layers under a foreground face
    //    (text-plot half-blocks: `plot-heat-3` + `plot-heat-5-bg`). A face
    //    font (`set-face-font`) switches the run's family.
    //    Face ranges are byte offsets set from Scheme and need not fall on
    //    char boundaries; a run edge inside a multibyte char makes gpui's
    //    shaper panic once the face switches font. Widen each edge to the
    //    enclosing char boundaries of the line's `text` (when given).
    let snap = |b: usize, up: bool| -> usize {
        let Some(t) = text.filter(|t| t.len() == line.len()) else {
            return b;
        };
        let mut rel = b - line.start;
        while !t.is_char_boundary(rel) {
            if up { rel += 1 } else { rel -= 1 }
        }
        line.start + rel
    };
    for (range, face) in overlays {
        // Skip overlays that miss this line before snapping: `snap` assumes
        // its offset lies within `line`.
        let (os, oe) = (range.start.max(line.start), range.end.min(line.end));
        if os >= oe {
            continue;
        }
        let (os, oe) = (snap(os, false), snap(oe, true));
        let face_bg = theme.background_of(face);
        let bg_only = face_bg.is_some() && !theme.has_color(face);
        let family = theme
            .font_of(face)
            .map(|f| SharedString::from(f.to_string()));
        let fcolor = theme.color(face, default);
        let ul = theme.underline(face).map(|style| (style, fcolor));
        let wavy_only = matches!(ul, Some((Underline::Wavy, _)));
        let bold = theme.is_bold(face);
        let mut next = Vec::with_capacity(segs.len() + 2);
        for seg in segs.drain(..) {
            if seg.end <= os || seg.start >= oe {
                next.push(seg);
                continue;
            }
            if seg.start < os {
                next.push(seg.with_range(seg.start, os));
            }
            let mut mid = seg.with_range(seg.start.max(os), seg.end.min(oe));
            if bg_only {
                mid.background = face_bg;
            } else if wavy_only {
                mid.underline = ul;
                mid.background = face_bg.or(mid.background);
            } else {
                mid.color = fcolor;
                // Keep an existing wavy (spell/grammar) squiggle underneath a
                // syntax/org face that has no underline of its own.
                mid.underline = match (ul, mid.underline) {
                    (Some(u), _) => Some(u),
                    (None, Some(prev @ (Underline::Wavy, _))) => Some(prev),
                    (None, _) => None,
                };
                mid.bold = bold;
                mid.background = face_bg.or(mid.background);
            }
            if family.is_some() {
                mid.family = family.clone();
            }
            next.push(mid);
            if seg.end > oe {
                next.push(seg.with_range(oe, seg.end));
            }
        }
        segs = next;
    }

    // 3. Emit runs (skip any empty segment), styled as the segment asked.
    segs.into_iter()
        .filter(|seg| seg.end > seg.start)
        .map(|seg| {
            let mut run = plain_run(seg.end - seg.start, font.clone(), seg.color);
            if let Some((style, ul_color)) = seg.underline {
                run.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(ul_color),
                    wavy: style == Underline::Wavy,
                });
            }
            if seg.bold {
                run.font.weight = FontWeight::BOLD;
            }
            if let Some(family) = seg.family {
                run.font.family = family;
            }
            run.background_color = seg.background;
            run
        })
        .collect()
}
