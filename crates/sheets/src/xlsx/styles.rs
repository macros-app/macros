//! Workbook sheet metadata and `xl/styles.xml` parsing for the `.xlsx` reader.

use super::XStyle;
use super::read::Notes;
use super::xml::{Event, Reader, Tag, XmlError};

// ---------------------------------------------------------------------------
// Workbook and styles

pub(super) struct SheetEntry {
    pub(super) name: String,
    pub(super) rid: String,
}

pub(super) struct Workbook {
    pub(super) date1904: bool,
    pub(super) sheets: Vec<SheetEntry>,
}

pub(super) fn is_true(v: &str) -> bool {
    v == "1" || v == "true"
}

pub(super) fn parse_workbook(xml: &[u8], notes: &mut Notes) -> Result<Workbook, XmlError> {
    let mut r = Reader::new(xml)?;
    let mut wb = Workbook {
        date1904: false,
        sheets: Vec::new(),
    };
    let mut depth = 0;
    while let Some(ev) = r.next()? {
        let t = match ev {
            Event::Start(t) => t,
            Event::End(_) => {
                depth -= 1;
                continue;
            }
            Event::Text(_) => continue,
        };
        depth += 1;
        match (depth, t.name) {
            (2, "workbookPr") => wb.date1904 = t.attr("date1904").is_some_and(|v| is_true(&v)),
            (3, "sheet") => {
                let (Some(name), Some(rid)) = (t.attr("name"), t.attr("id")) else {
                    return Err(r.err("<sheet> missing name or r:id"));
                };
                if t.attr("state").is_some_and(|s| s != "visible") {
                    notes.add("hidden sheets");
                }
                wb.sheets.push(SheetEntry {
                    name: name.into_owned(),
                    rid: rid.into_owned(),
                });
            }
            (2, "definedNames") => notes.add("defined names"),
            (2, "externalReferences") => notes.add("external links"),
            (2, "pivotCaches") => notes.add("pivot tables"),
            (2, "workbookProtection") => notes.add("workbook protection"),
            (2, "customWorkbookViews") => notes.add("custom views"),
            _ => {}
        }
    }
    Ok(wb)
}

/// The cell formats (`cellXfs`), in order: each as an [`XStyle`], or `None`
/// when it holds something an `XStyle` can't (italics, a font size, borders,
/// alignment, a theme color, a named cell style, …) — a cell using one is
/// what gets reported as "cell styles".
pub(super) fn parse_styles(xml: &[u8]) -> Result<Vec<Option<XStyle>>, XmlError> {
    let tables = StyleTables::collect(xml)?;
    let mut out: Vec<Option<XStyle>> = tables.xfs.iter().map(|x| tables.resolve(x)).collect();
    if out.is_empty() {
        out.push(Some(XStyle::default()));
    }
    Ok(out)
}

/// A `<font>` of the stylesheet, as far as [`XStyle`] cares.
#[derive(Default)]
struct Font {
    bold: bool,
    color: Option<u32>,
    size: Option<String>,
    name: Option<String>,
    /// Anything else: italics, underline, a theme color, ….
    other: bool,
}

/// A `<fill>`.
#[derive(Default)]
struct Fill {
    solid: bool,
    color: Option<u32>,
    /// A pattern or gradient, or a color given other than as RGB.
    other: bool,
}

/// A cell format (`<xf>` of `cellXfs`): indexes into the other tables.
#[derive(Default)]
struct Xf {
    num: u32,
    font: usize,
    fill: usize,
    border: usize,
    /// `<alignment wrapText="1"/>`.
    wrap: bool,
    /// Other alignment, protection, a named style, a quote prefix.
    other: bool,
}

/// The stylesheet's tables, as read.
#[derive(Default)]
pub(super) struct StyleTables {
    /// Custom number formats by id.
    codes: std::collections::HashMap<u32, String>,
    fonts: Vec<Font>,
    fills: Vec<Fill>,
    /// Per border: whether it draws nothing.
    borders: Vec<bool>,
    xfs: Vec<Xf>,
}

impl StyleTables {
    fn collect(xml: &[u8]) -> Result<StyleTables, XmlError> {
        let mut r = Reader::new(xml)?;
        let mut stack: Vec<&str> = Vec::new();
        let mut tables = StyleTables::default();
        let StyleTables {
            codes,
            fonts,
            fills,
            borders,
            xfs,
        } = &mut tables;
        let flag = |t: &Tag| t.attr("val").is_none_or(|v| is_true(&v));
        while let Some(ev) = r.next()? {
            let t = match ev {
                Event::Start(t) => t,
                Event::End(_) => {
                    stack.pop();
                    continue;
                }
                Event::Text(_) => continue,
            };
            let parent = stack.last().copied();
            let grand = stack.len().checked_sub(2).map(|i| stack[i]);
            match (grand, parent, t.name) {
                (_, Some("numFmts"), "numFmt") => {
                    if let (Some(id), Some(code)) = (t.attr("numFmtId"), t.attr("formatCode"))
                        && let Ok(id) = id.trim().parse()
                    {
                        codes.insert(id, code.into_owned());
                    }
                }
                (_, Some("fonts"), "font") => fonts.push(Font::default()),
                (Some("fonts"), Some("font"), name) => {
                    let Some(f) = fonts.last_mut() else { continue };
                    match name {
                        "b" => f.bold = flag(&t),
                        "sz" => f.size = t.attr("val").map(|v| v.into_owned()),
                        "name" => f.name = t.attr("val").map(|v| v.into_owned()),
                        "color" => match font_color(&t) {
                            Some(c) => f.color = c,
                            None => f.other = true,
                        },
                        "family" | "charset" | "scheme" => {}
                        _ => f.other |= flag(&t),
                    }
                }
                (_, Some("fills"), "fill") => fills.push(Fill::default()),
                (Some("fills"), Some("fill"), kind) => {
                    if let Some(f) = fills.last_mut() {
                        match (kind, t.attr("patternType").as_deref()) {
                            ("patternFill", None | Some("none")) => {}
                            ("patternFill", Some("solid")) => f.solid = true,
                            _ => f.other = true,
                        }
                    }
                }
                // Only a `<fills>` fill: a `<dxf>`'s fill (conditional
                // formatting) has the same shape but isn't in the table.
                (Some("fill"), Some("patternFill"), "fgColor")
                    if stack.len() >= 3 && stack[stack.len() - 3] == "fills" =>
                {
                    if let Some(f) = fills.last_mut() {
                        match t.attr("rgb").and_then(|v| argb(&v)) {
                            Some(c) => f.color = Some(c),
                            None => f.other = true,
                        }
                    }
                }
                (_, Some("borders"), "border") => borders.push(true),
                (Some("borders"), Some("border"), _) => {
                    if t.attr("style").is_some_and(|s| s != "none")
                        && let Some(b) = borders.last_mut()
                    {
                        *b = false;
                    }
                }
                (_, Some("cellXfs"), "xf") => {
                    let id = |name: &str| t.attr(name).and_then(|v| v.trim().parse::<usize>().ok());
                    let other = id("xfId").is_some_and(|i| i != 0)
                        || t.attr("quotePrefix").is_some_and(|v| is_true(&v));
                    xfs.push(Xf {
                        num: id("numFmtId").unwrap_or(0) as u32,
                        font: id("fontId").unwrap_or(0),
                        fill: id("fillId").unwrap_or(0),
                        border: id("borderId").unwrap_or(0),
                        wrap: false,
                        other,
                    });
                }
                (Some("cellXfs"), Some("xf"), name) => {
                    // Alignment other than Wrap Text, or protection other
                    // than Excel's default (locked, not hidden).
                    if let Some(x) = xfs.last_mut() {
                        x.other |= match name {
                            "protection" => {
                                t.attr("locked").is_some_and(|v| !is_true(&v))
                                    || t.attr("hidden").is_some_and(|v| is_true(&v))
                            }
                            "alignment" => {
                                x.wrap = t.attr("wrapText").is_some_and(|v| is_true(&v));
                                t.attrs().any(|(q, _)| q != "wrapText")
                            }
                            _ => t.attrs().next().is_some(),
                        };
                    }
                }
                _ => {}
            }
            // An empty element gets its End event too.
            stack.push(t.name);
        }
        Ok(tables)
    }

    /// One cell format as an [`XStyle`], or `None` if it holds more.
    fn resolve(&self, x: &Xf) -> Option<XStyle> {
        let base = self.fonts.first();
        if x.other || !self.borders.get(x.border).copied().unwrap_or(x.border == 0) {
            return None;
        }
        let (bold, color) = match self.fonts.get(x.font) {
            Some(f) => {
                let same_face = base.is_none_or(|b| b.size == f.size && b.name == f.name);
                if f.other || !same_face {
                    return None;
                }
                (f.bold, f.color)
            }
            None if x.font == 0 => (false, None),
            None => return None,
        };
        let fill = match self.fills.get(x.fill) {
            Some(f) if f.other || (f.solid && f.color.is_none()) => return None,
            Some(f) => f.color.filter(|_| f.solid),
            None if x.fill == 0 => None,
            None => return None,
        };
        let num_fmt = match x.num {
            0 => None,
            id => Some(
                self.codes
                    .get(&id)
                    .cloned()
                    .or_else(|| builtin_format(id).map(String::from))?,
            ),
        };
        Some(XStyle {
            bold,
            color,
            fill,
            num_fmt: num_fmt.filter(|c| !c.eq_ignore_ascii_case("general")),
            wrap: x.wrap,
        })
    }
}

/// A font's `<color>`: `Some(None)` for the default text color (automatic,
/// black, or the theme's text color untinted), `Some(Some(argb))` for an RGB
/// color, `None` for any other theme or indexed color.
fn font_color(t: &Tag) -> Option<Option<u32>> {
    if t.attr("auto").is_some_and(|v| is_true(&v)) {
        return Some(None);
    }
    if let Some(rgb) = t.attr("rgb") {
        return argb(&rgb).map(|c| (c & 0xFF_FFFF != 0).then_some(c));
    }
    let untinted = t
        .attr("tint")
        .is_none_or(|v| v.trim().parse::<f64>() == Ok(0.0));
    match (t.attr("theme").as_deref(), t.attr("indexed").as_deref()) {
        (Some("1"), None) if untinted => Some(None),
        (None, Some("8" | "64")) => Some(None),
        _ => None,
    }
}

/// `"FFFF0000"` (or `"FF0000"`) → `0xFFFF0000`.
fn argb(v: &str) -> Option<u32> {
    let v = v.trim();
    let n = u32::from_str_radix(v, 16).ok()?;
    match v.len() {
        8 => Some(n),
        6 => Some(0xFF00_0000 | n),
        _ => None,
    }
}

/// The code of a built-in number format (`numFmtId` below 164 that a file
/// uses without defining), as Excel shows it in an en-US locale. `None` for
/// the locale-specific ids.
fn builtin_format(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        14 => "m/d/yyyy",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => "m/d/yyyy h:mm",
        37 => "#,##0 ;(#,##0)",
        38 => "#,##0 ;[Red](#,##0)",
        39 => "#,##0.00;(#,##0.00)",
        40 => "#,##0.00;[Red](#,##0.00)",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mmss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => return None,
    })
}
