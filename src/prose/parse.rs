//! Exact-byte-offset Markdown parser for Prose buffers.
//!
//! Every parsed block, line, inline span, and concealment hole stores byte
//! offsets directly into the canonical UTF-8 buffer text. Nothing is rewritten
//! or normalized, so cursor positions, selections, undo, spell-check overlays,
//! and `C-c C-t` raw-Markdown toggling stay 100% lossless.

use std::collections::HashMap;
use std::ops::Range;

/// One key/value entry parsed out of YAML (`---`) or TOML (`+++`) frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FmField {
    pub key: String,
    pub value: String,
}

/// Document frontmatter at byte offset `0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter {
    /// Full byte range covering opening delimiter through closing delimiter line.
    pub range: Range<usize>,
    /// Extracted key/value fields in source order.
    pub fields: Vec<FmField>,
    /// Shortcut accessors for common blog/chapter frontmatter keys.
    pub title: Option<String>,
    pub date: Option<String>,
    pub draft: bool,
    pub tags: Vec<String>,
    pub summary: Option<String>,
}

/// One heading in the document outline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadingInfo {
    /// 1..=6.
    pub level: u8,
    /// Cleaned display title (without leading `#` or inline formatting markers).
    pub title: String,
    /// Byte offset of the heading line start.
    pub start: usize,
    /// Byte offset of the heading content start (after `# `).
    pub content_start: usize,
    /// Word count in this heading's section (up to the next heading of same or higher level).
    pub section_words: usize,
}

/// A footnote definition (`[^id]: text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FootnoteDef {
    pub id: String,
    pub body: String,
    /// Byte range of the definition line(s).
    pub range: Range<usize>,
}

/// A right-margin annotation attached to a document block (either a Tufte-style
/// footnote sidenote or an HTML editorial comment `<!-- note -->`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarginNote {
    pub kind: MarginNoteKind,
    /// Short label (`"1"`, `"note"`, etc.).
    pub label: String,
    /// Display text for the margin rail.
    pub body: String,
    /// Byte offset to jump to when clicked.
    pub target_offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginNoteKind {
    Footnote,
    Editorial,
}

/// Inline formatting style for a byte span within a single line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineKind {
    Bold,
    Italic,
    BoldItalic,
    Strikethrough,
    Code,
    Link,
    FootnoteRef,
}

/// One parsed inline span within a source line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineSpan {
    pub kind: InlineKind,
    /// Full byte range in the buffer (including opening & closing delimiters).
    pub full: Range<usize>,
    /// Visible content byte range (excluding delimiters / link URL).
    pub content: Range<usize>,
    /// Concealed byte ranges within `full` that hide when cursor is outside `full`.
    pub holes: Vec<Range<usize>>,
    /// Footnote ID for `InlineKind::FootnoteRef`, or URL for `InlineKind::Link`.
    pub meta: Option<String>,
}

/// List item marker style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListMarker {
    Bullet,
    Ordered(String),
    Task { checked: bool },
}

/// One structural block in the Markdown document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProseBlock {
    /// YAML or TOML frontmatter at the top of the document.
    Frontmatter(Frontmatter),
    /// ATX heading (`#`..`######`).
    Heading {
        level: u8,
        /// Full line range (excluding trailing `\n`).
        range: Range<usize>,
        /// Byte range of leading `#... ` prefix (concealed when cursor outside line).
        marker: Range<usize>,
        /// Visible heading text byte range.
        content: Range<usize>,
    },
    /// One blank separator line (kept so cursor on empty lines still renders cleanly).
    Blank { range: Range<usize> },
    /// A paragraph of one or more contiguous source lines.
    Paragraph {
        /// Individual line byte ranges (excluding `\n`).
        lines: Vec<Range<usize>>,
        /// Full byte range from first line start to last line end.
        range: Range<usize>,
        /// True when the preceding non-blank block was also a paragraph (used for book-style indents).
        follows_paragraph: bool,
    },
    /// A blockquote (`> ...`) of one or more contiguous quoted lines.
    Blockquote {
        /// `(full_line_range, marker_range_to_conceal)` for each line.
        lines: Vec<(Range<usize>, Range<usize>)>,
        range: Range<usize>,
    },
    /// A fenced code block (`` ```lang `` ... `` ``` ``).
    CodeBlock {
        lang: String,
        /// Opening fence line range.
        open_fence: Range<usize>,
        /// Closing fence line range, if present.
        close_fence: Option<Range<usize>>,
        /// Interior code line ranges (excluding `\n`).
        code_lines: Vec<Range<usize>>,
        /// Full byte range.
        range: Range<usize>,
    },
    /// One list item line (`- `, `1. `, `- [ ] `, `- [x] `).
    ListItem {
        indent: usize,
        marker: ListMarker,
        /// Full line range (excluding `\n`).
        range: Range<usize>,
        /// Prefix range (indent + marker + space) concealed when cursor outside line.
        prefix: Range<usize>,
        /// Content range after prefix.
        content: Range<usize>,
    },
    /// Horizontal rule / scene break (`---`, `***`, `* * *`).
    SceneBreak { range: Range<usize> },
    /// Standalone image line (`![alt](src)`).
    Image {
        alt: String,
        src: String,
        range: Range<usize>,
    },
    /// Footnote definition line (`[^id]: body`).
    FootnoteDef {
        id: String,
        range: Range<usize>,
        prefix: Range<usize>,
        content: Range<usize>,
    },
    /// Standalone editorial HTML comment (`<!-- note -->`).
    Comment { body: String, range: Range<usize> },
}

impl ProseBlock {
    pub fn range(&self) -> Range<usize> {
        match self {
            Self::Frontmatter(fm) => fm.range.clone(),
            Self::Heading { range, .. }
            | Self::Blank { range }
            | Self::Paragraph { range, .. }
            | Self::Blockquote { range, .. }
            | Self::CodeBlock { range, .. }
            | Self::ListItem { range, .. }
            | Self::SceneBreak { range }
            | Self::Image { range, .. }
            | Self::FootnoteDef { range, .. }
            | Self::Comment { range, .. } => range.clone(),
        }
    }
}

/// Complete parsed Markdown document structure.
#[derive(Clone, Debug, Default)]
pub struct ParsedProse {
    pub blocks: Vec<ProseBlock>,
    pub headings: Vec<HeadingInfo>,
    pub footnotes: HashMap<String, FootnoteDef>,
}

/// Split `text` into `(line_start, line_end)` byte ranges (excluding `\r?\n`).
fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            out.push(start..end);
            start = i + 1;
        }
    }
    let end = if text.len() > start && bytes[text.len() - 1] == b'\r' {
        text.len() - 1
    } else {
        text.len()
    };
    out.push(start..end);
    out
}

/// Parse a full Markdown document into [`ParsedProse`].
pub fn parse_markdown(text: &str) -> ParsedProse {
    let lines = line_ranges(text);
    let mut blocks = Vec::new();
    let mut headings = Vec::new();
    let mut footnotes = HashMap::new();
    let mut i = 0;

    // 1. Optional YAML (`---`) or TOML (`+++`) frontmatter at line 0.
    if let Some((fm, next_i)) = try_parse_frontmatter(text, &lines) {
        blocks.push(ProseBlock::Frontmatter(fm));
        i = next_i;
    }

    let mut prev_non_blank_was_paragraph = false;

    while i < lines.len() {
        let r = lines[i].clone();
        let line = &text[r.clone()];
        let trimmed = line.trim();

        // Blank line.
        if trimmed.is_empty() {
            blocks.push(ProseBlock::Blank { range: r });
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~).
        if let Some((fence_ch, fence_len, lang)) = parse_fence_open(trimmed) {
            let open_fence = r.clone();
            let mut code_lines = Vec::new();
            let mut close_fence = None;
            let mut end = r.end;
            i += 1;
            while i < lines.len() {
                let lr = lines[i].clone();
                let ltxt = &text[lr.clone()];
                end = lr.end;
                if is_fence_close(ltxt.trim(), fence_ch, fence_len) {
                    close_fence = Some(lr);
                    i += 1;
                    break;
                }
                code_lines.push(lr);
                i += 1;
            }
            blocks.push(ProseBlock::CodeBlock {
                lang,
                open_fence,
                close_fence,
                code_lines,
                range: r.start..end,
            });
            prev_non_blank_was_paragraph = false;
            continue;
        }

        // ATX Heading (# .. ######).
        if let Some((level, marker_len)) = parse_atx_heading(line) {
            let marker = r.start..(r.start + marker_len);
            let content = (r.start + marker_len)..r.end;
            let title = strip_inline_markers(text[content.clone()].trim());
            headings.push(HeadingInfo {
                level,
                title,
                start: r.start,
                content_start: content.start,
                section_words: 0,
            });
            blocks.push(ProseBlock::Heading {
                level,
                range: r,
                marker,
                content,
            });
            prev_non_blank_was_paragraph = false;
            i += 1;
            continue;
        }

        // Thematic / Scene break (`---`, `***`, `___`, `* * *`).
        if is_scene_break(trimmed) {
            blocks.push(ProseBlock::SceneBreak { range: r });
            prev_non_blank_was_paragraph = false;
            i += 1;
            continue;
        }

        // Standalone HTML editorial comment (`<!-- ... -->`).
        if let Some(body) = parse_html_comment(trimmed) {
            blocks.push(ProseBlock::Comment { body, range: r });
            i += 1;
            continue;
        }

        // Standalone image (`![alt](src)`).
        if let Some((alt, src)) = parse_standalone_image(trimmed) {
            blocks.push(ProseBlock::Image { alt, src, range: r });
            prev_non_blank_was_paragraph = false;
            i += 1;
            continue;
        }

        // Footnote definition (`[^id]: body`).
        if let Some((id, prefix_len)) = parse_footnote_def(line) {
            let prefix = r.start..(r.start + prefix_len);
            let content = (r.start + prefix_len)..r.end;
            let body = text[content.clone()].trim().to_string();
            footnotes.insert(
                id.clone(),
                FootnoteDef {
                    id: id.clone(),
                    body,
                    range: r.clone(),
                },
            );
            blocks.push(ProseBlock::FootnoteDef {
                id,
                range: r,
                prefix,
                content,
            });
            prev_non_blank_was_paragraph = false;
            i += 1;
            continue;
        }

        // Blockquote (`> ...`).
        if let Some(marker_len) = parse_blockquote_prefix(line) {
            let mut qlines = vec![(r.clone(), r.start..(r.start + marker_len))];
            let start = r.start;
            let mut end = r.end;
            i += 1;
            while i < lines.len() {
                let lr = lines[i].clone();
                let ltxt = &text[lr.clone()];
                if let Some(ml) = parse_blockquote_prefix(ltxt) {
                    end = lr.end;
                    qlines.push((lr.clone(), lr.start..(lr.start + ml)));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(ProseBlock::Blockquote {
                lines: qlines,
                range: start..end,
            });
            prev_non_blank_was_paragraph = false;
            continue;
        }

        // List item (`- `, `* `, `+ `, `1. `, `- [ ] `, `- [x] `).
        if let Some((indent, marker, prefix_len)) = parse_list_item(line) {
            let prefix = r.start..(r.start + prefix_len);
            let content = (r.start + prefix_len)..r.end;
            blocks.push(ProseBlock::ListItem {
                indent,
                marker,
                range: r,
                prefix,
                content,
            });
            prev_non_blank_was_paragraph = false;
            i += 1;
            continue;
        }

        // Paragraph: group consecutive plain prose lines.
        let start = r.start;
        let mut end = r.end;
        let mut plines = vec![r];
        i += 1;
        while i < lines.len() {
            let lr = lines[i].clone();
            let ltxt = &text[lr.clone()];
            let lt = ltxt.trim();
            if lt.is_empty()
                || parse_fence_open(lt).is_some()
                || parse_atx_heading(ltxt).is_some()
                || is_scene_break(lt)
                || parse_html_comment(lt).is_some()
                || parse_standalone_image(lt).is_some()
                || parse_footnote_def(ltxt).is_some()
                || parse_blockquote_prefix(ltxt).is_some()
                || parse_list_item(ltxt).is_some()
            {
                break;
            }
            end = lr.end;
            plines.push(lr);
            i += 1;
        }
        blocks.push(ProseBlock::Paragraph {
            lines: plines,
            range: start..end,
            follows_paragraph: prev_non_blank_was_paragraph,
        });
        prev_non_blank_was_paragraph = true;
    }

    // Fill per-section prose word counts for the outline rail, using the same
    // block filtering as `compute_stats` (excluding code blocks, HTML comments,
    // frontmatter, scene breaks, and Markdown syntax markers).
    for idx in 0..headings.len() {
        let start = headings[idx].start;
        let level = headings[idx].level;
        let end = headings[idx + 1..]
            .iter()
            .find(|h| h.level <= level)
            .map_or(text.len(), |h| h.start);
        let mut words = 0usize;
        for block in &blocks {
            let br = block.range();
            if br.start < start || br.start >= end {
                continue;
            }
            words += match block {
                ProseBlock::Frontmatter(_)
                | ProseBlock::Blank { .. }
                | ProseBlock::CodeBlock { .. }
                | ProseBlock::SceneBreak { .. }
                | ProseBlock::Comment { .. } => 0,
                ProseBlock::Heading { content, .. }
                | ProseBlock::ListItem { content, .. }
                | ProseBlock::FootnoteDef { content, .. } => {
                    crate::prose::stats::count_words(&text[content.clone()])
                }
                ProseBlock::Image { alt, .. } => crate::prose::stats::count_words(alt),
                ProseBlock::Paragraph { range, .. } | ProseBlock::Blockquote { range, .. } => {
                    crate::prose::stats::count_words(&text[range.clone()])
                }
            };
        }
        headings[idx].section_words = words;
    }

    ParsedProse {
        blocks,
        headings,
        footnotes,
    }
}

fn try_parse_frontmatter(text: &str, lines: &[Range<usize>]) -> Option<(Frontmatter, usize)> {
    let first = text.get(lines.first()?.clone())?.trim();
    let (delim, is_toml) = match first {
        "---" => ("---", false),
        "+++" => ("+++", true),
        _ => return None,
    };
    let close_idx = (1..lines.len()).find(|&idx| text[lines[idx].clone()].trim() == delim)?;
    // Require at least one line inside frontmatter so a top horizontal rule isn't eaten.
    if close_idx == 1 {
        return None;
    }
    let mut fields = Vec::new();
    let mut title = None;
    let mut date = None;
    let mut draft = false;
    let mut tags = Vec::new();
    let mut summary = None;

    for r in &lines[1..close_idx] {
        let line = text[r.clone()].trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let sep = if is_toml { '=' } else { ':' };
        let Some((k, v)) = line.split_once(sep) else {
            // YAML list continuation for tags (`- tag`)
            if let Some(item) = line.strip_prefix("- ")
                && fields
                    .last()
                    .is_some_and(|f: &FmField| f.key.eq_ignore_ascii_case("tags"))
            {
                let t = unquote(item.trim());
                if !t.is_empty() {
                    tags.push(t);
                }
            }
            continue;
        };
        let key = k.trim().to_string();
        let val = unquote(v.trim());
        match key.to_ascii_lowercase().as_str() {
            "title" if !val.is_empty() => title = Some(val.clone()),
            "date" | "published" if !val.is_empty() => date = Some(val.clone()),
            "draft" => draft = val.eq_ignore_ascii_case("true"),
            "summary" | "description" | "subtitle" if !val.is_empty() => {
                summary = Some(val.clone())
            }
            "tags" | "categories" => {
                let inner = val.trim_start_matches('[').trim_end_matches(']');
                for part in inner.split(',') {
                    let t = unquote(part.trim());
                    if !t.is_empty() {
                        tags.push(t);
                    }
                }
            }
            _ => {}
        }
        fields.push(FmField { key, value: val });
    }

    if fields.is_empty() {
        return None;
    }

    let range = lines[0].start..lines[close_idx].end;
    Some((
        Frontmatter {
            range,
            fields,
            title,
            date,
            draft,
            tags,
            summary,
        },
        close_idx + 1,
    ))
}

fn unquote(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    // Backtick fences cannot contain backticks in the info string.
    if first == '`' && rest.contains('`') {
        return None;
    }
    let lang = rest.split_whitespace().next().unwrap_or("").to_string();
    Some((first, count, lang))
}

fn is_fence_close(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

pub(crate) fn parse_atx_heading(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let hash_start = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    let level = i - hash_start;
    if level == 0 || level > 6 {
        return None;
    }
    if i < bytes.len() && bytes[i] != b' ' && bytes[i] != b'\t' {
        return None;
    }
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    Some((level as u8, i))
}

fn is_scene_break(trimmed: &str) -> bool {
    let mut ch = None;
    let mut count = 0usize;
    for c in trimmed.chars() {
        if c == ' ' || c == '\t' {
            continue;
        }
        if c != '-' && c != '*' && c != '_' {
            return false;
        }
        match ch {
            None => ch = Some(c),
            Some(prev) if prev != c => return false,
            _ => {}
        }
        count += 1;
    }
    count >= 3
}

fn parse_html_comment(trimmed: &str) -> Option<String> {
    let inner = trimmed.strip_prefix("<!--")?.strip_suffix("-->")?;
    Some(inner.trim().to_string())
}

fn parse_standalone_image(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix("![")?;
    let close_bracket = rest.find("](")?;
    if !rest.ends_with(')') {
        return None;
    }
    let alt = rest[..close_bracket].to_string();
    let raw_src = rest[close_bracket + 2..rest.len() - 1].trim();
    if raw_src.is_empty() {
        return None;
    }
    // CommonMark angle-bracket destination (`<path with spaces.png>`), which
    // may be followed by whitespace and an optional title (`"title"`).
    let src = if let Some(after_open) = raw_src.strip_prefix('<') {
        let close_angle = after_open.find('>')?;
        let trailing = &after_open[close_angle + 1..];
        if !trailing.is_empty() && !trailing.starts_with(char::is_whitespace) {
            return None;
        }
        after_open[..close_angle].to_string()
    } else {
        // Strip optional title `"title"` after URL.
        raw_src.split_whitespace().next().unwrap_or("").to_string()
    };
    if src.is_empty() {
        return None;
    }
    Some((alt, src))
}

fn parse_footnote_def(line: &str) -> Option<(String, usize)> {
    let rest = line.strip_prefix("[^")?;
    let close = rest.find("]:")?;
    if close == 0 {
        return None;
    }
    let id = &rest[..close];
    if id.contains(char::is_whitespace) {
        return None;
    }
    let mut prefix_len = 2 + close + 2; // "[^" + id + "]:"
    let bytes = line.as_bytes();
    while prefix_len < bytes.len() && (bytes[prefix_len] == b' ' || bytes[prefix_len] == b'\t') {
        prefix_len += 1;
    }
    Some((id.to_string(), prefix_len))
}

fn parse_blockquote_prefix(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    if bytes.get(i) != Some(&b'>') {
        return None;
    }
    i += 1;
    if bytes.get(i) == Some(&b' ') {
        i += 1;
    }
    Some(i)
}

fn parse_list_item(line: &str) -> Option<(usize, ListMarker, usize)> {
    let bytes = line.as_bytes();
    let mut indent = 0;
    while indent < bytes.len() && bytes[indent] == b' ' {
        indent += 1;
    }
    let rest = &line[indent..];
    // Unordered (`- `, `* `, `+ `) and task lists (`- [ ] `, `- [x] `).
    if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        if after.starts_with("[ ] ") {
            return Some((indent, ListMarker::Task { checked: false }, indent + 6));
        }
        if after.starts_with("[x] ") || after.starts_with("[X] ") {
            return Some((indent, ListMarker::Task { checked: true }, indent + 6));
        }
        return Some((indent, ListMarker::Bullet, indent + 2));
    }
    // Ordered (`1. `, `2) `).
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 6 {
        let sep = rest.as_bytes().get(digits).copied();
        if (sep == Some(b'.') || sep == Some(b')'))
            && rest.as_bytes().get(digits + 1) == Some(&b' ')
        {
            let num = rest[..=digits].to_string();
            return Some((indent, ListMarker::Ordered(num), indent + digits + 2));
        }
    }
    None
}

/// Strip inline Markdown markers from a heading title for clean outline display.
pub fn strip_inline_markers(s: &str) -> String {
    let spans = parse_inline_spans(s, 0);
    if spans.is_empty() {
        return s.to_string();
    }
    let mut holes: Vec<Range<usize>> = spans.into_iter().flat_map(|sp| sp.holes).collect();
    holes.sort_by_key(|h| h.start);
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    for h in holes {
        if h.start > pos {
            out.push_str(&s[pos..h.start]);
        }
        pos = pos.max(h.end);
    }
    if pos < s.len() {
        out.push_str(&s[pos..]);
    }
    out
}

/// Parse non-overlapping inline spans within a single line `line` starting at
/// buffer byte offset `base`.
pub fn parse_inline_spans(line: &str, base: usize) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Escaped character: skip next UTF-8 char cleanly.
        if bytes[i] == b'\\' && i + 1 < len {
            let next_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + next_len;
            continue;
        }

        // Inline code: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = line[i + 1..].find('`')
            && rel_end > 0
        {
            let end = i + 1 + rel_end + 1;
            spans.push(InlineSpan {
                kind: InlineKind::Code,
                full: (base + i)..(base + end),
                content: (base + i + 1)..(base + end - 1),
                holes: vec![(base + i)..(base + i + 1), (base + end - 1)..(base + end)],
                meta: None,
            });
            i = end;
            continue;
        }

        // Footnote reference: [^id]
        if bytes[i] == b'['
            && bytes.get(i + 1) == Some(&b'^')
            && let Some(rel_end) = line[i + 2..].find(']')
            && rel_end > 0
            && !line[i + 2..i + 2 + rel_end].contains(char::is_whitespace)
            && bytes.get(i + 2 + rel_end + 1) != Some(&b':')
        {
            let id = line[i + 2..i + 2 + rel_end].to_string();
            let end = i + 2 + rel_end + 1;
            spans.push(InlineSpan {
                kind: InlineKind::FootnoteRef,
                full: (base + i)..(base + end),
                content: (base + i + 2)..(base + end - 1),
                holes: vec![(base + i)..(base + i + 2), (base + end - 1)..(base + end)],
                meta: Some(id),
            });
            i = end;
            continue;
        }

        // Inline link: [label](url)
        if bytes[i] == b'['
            && (i == 0 || bytes[i - 1] != b'!')
            && let Some(rel_close) = line[i + 1..].find("](")
            && rel_close > 0
        {
            let label_end = i + 1 + rel_close;
            let url_start = label_end + 2;
            if let Some(rel_paren) = line[url_start..].find(')') {
                let end = url_start + rel_paren + 1;
                let url = line[url_start..url_start + rel_paren].to_string();
                spans.push(InlineSpan {
                    kind: InlineKind::Link,
                    full: (base + i)..(base + end),
                    content: (base + i + 1)..(base + label_end),
                    holes: vec![(base + i)..(base + i + 1), (base + label_end)..(base + end)],
                    meta: Some(url),
                });
                i = end;
                continue;
            }
        }

        // Bold + Italic: ***...***
        if line[i..].starts_with("***")
            && let Some(rel_end) = find_closing_delim(line, i + 3, "***")
        {
            let end = i + 3 + rel_end + 3;
            spans.push(InlineSpan {
                kind: InlineKind::BoldItalic,
                full: (base + i)..(base + end),
                content: (base + i + 3)..(base + end - 3),
                holes: vec![(base + i)..(base + i + 3), (base + end - 3)..(base + end)],
                meta: None,
            });
            i = end;
            continue;
        }

        // Bold: **...** or __...__
        if (line[i..].starts_with("**") || line[i..].starts_with("__"))
            && (bytes[i] == b'*' || is_word_boundary_before(line, i))
        {
            let delim = &line[i..i + 2];
            if let Some(rel_end) = find_closing_delim(line, i + 2, delim) {
                let end = i + 2 + rel_end + 2;
                spans.push(InlineSpan {
                    kind: InlineKind::Bold,
                    full: (base + i)..(base + end),
                    content: (base + i + 2)..(base + end - 2),
                    holes: vec![(base + i)..(base + i + 2), (base + end - 2)..(base + end)],
                    meta: None,
                });
                i = end;
                continue;
            }
        }

        // Strikethrough: ~~...~~
        if line[i..].starts_with("~~")
            && let Some(rel_end) = find_closing_delim(line, i + 2, "~~")
        {
            let end = i + 2 + rel_end + 2;
            spans.push(InlineSpan {
                kind: InlineKind::Strikethrough,
                full: (base + i)..(base + end),
                content: (base + i + 2)..(base + end - 2),
                holes: vec![(base + i)..(base + i + 2), (base + end - 2)..(base + end)],
                meta: None,
            });
            i = end;
            continue;
        }

        // Italic: *...* or _..._
        if (bytes[i] == b'*' || (bytes[i] == b'_' && is_word_boundary_before(line, i)))
            && bytes.get(i + 1) != Some(&bytes[i])
            && bytes.get(i + 1).is_some_and(|&b| !b.is_ascii_whitespace())
        {
            let delim = &line[i..i + 1];
            if let Some(rel_end) = find_closing_single(line, i + 1, bytes[i]) {
                let end = i + 1 + rel_end + 1;
                if bytes[i] == b'*' || is_word_boundary_after(line, end) {
                    spans.push(InlineSpan {
                        kind: InlineKind::Italic,
                        full: (base + i)..(base + end),
                        content: (base + i + 1)..(base + end - 1),
                        holes: vec![(base + i)..(base + i + 1), (base + end - 1)..(base + end)],
                        meta: None,
                    });
                    let _ = delim;
                    i = end;
                    continue;
                }
            }
        }

        // Advance one UTF-8 char.
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }

    spans
}

fn is_word_boundary_before(s: &str, i: usize) -> bool {
    i == 0
        || s[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
}

fn is_word_boundary_after(s: &str, i: usize) -> bool {
    i >= s.len() || s[i..].chars().next().is_none_or(|c| !c.is_alphanumeric())
}

fn find_closing_delim(line: &str, from: usize, delim: &str) -> Option<usize> {
    let rest = line.get(from..)?;
    if rest.starts_with(char::is_whitespace) {
        return None;
    }
    let idx = rest.find(delim)?;
    if idx == 0 || rest[..idx].ends_with(char::is_whitespace) {
        return None;
    }
    Some(idx)
}

fn find_closing_single(line: &str, from: usize, ch: u8) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let next_len = line
                .get(i + 1..)
                .and_then(|s| s.chars().next())
                .map_or(0, char::len_utf8);
            i += 1 + next_len;
            continue;
        }
        if bytes[i] == ch {
            if i > from && !bytes[i - 1].is_ascii_whitespace() {
                return Some(i - from);
            }
            return None;
        }
        i += 1;
    }
    None
}

/// Collect any footnote references (`[^id]`) inside `line` (returning IDs in
/// appearance order, deduplicated).
pub fn collect_footnote_refs(line: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for sp in parse_inline_spans(line, 0) {
        if sp.kind == InlineKind::FootnoteRef
            && let Some(id) = sp.meta
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_headings_code_and_footnotes() {
        let doc = "---\ntitle: Hello World\ndate: 2026-12-29\ntags: [rust, writing]\ndraft: true\n---\n\n# Chapter One\n\nA **bold** and *italic* [link](https://example.com) with note[^1].\n\n> A quiet quote.\n\n```rust\nfn main() {}\n```\n\n* * *\n\n<!-- check pacing -->\n\n[^1]: Margin footnote text.\n";
        let parsed = parse_markdown(doc);
        assert!(matches!(parsed.blocks[0], ProseBlock::Frontmatter(_)));
        if let ProseBlock::Frontmatter(fm) = &parsed.blocks[0] {
            assert_eq!(fm.title.as_deref(), Some("Hello World"));
            assert_eq!(fm.date.as_deref(), Some("2026-12-29"));
            assert!(fm.draft);
            assert_eq!(fm.tags, vec!["rust", "writing"]);
        }
        assert_eq!(parsed.headings.len(), 1);
        assert_eq!(parsed.headings[0].title, "Chapter One");
        assert!(parsed.footnotes.contains_key("1"));
        assert!(
            parsed
                .blocks
                .iter()
                .any(|b| matches!(b, ProseBlock::CodeBlock { lang, .. } if lang == "rust"))
        );
        assert!(
            parsed
                .blocks
                .iter()
                .any(|b| matches!(b, ProseBlock::SceneBreak { .. }))
        );
        assert!(
            parsed
                .blocks
                .iter()
                .any(|b| matches!(b, ProseBlock::Comment { body, .. } if body == "check pacing"))
        );
    }

    #[test]
    fn inline_spans_preserve_exact_byte_offsets() {
        let line = "See **bold** and `code` and [Macros](https://macros.dev)[^1].";
        let spans = parse_inline_spans(line, 100);
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[0].kind, InlineKind::Bold);
        assert_eq!(
            &line[spans[0].content.start - 100..spans[0].content.end - 100],
            "bold"
        );
        assert_eq!(spans[1].kind, InlineKind::Code);
        assert_eq!(
            &line[spans[1].content.start - 100..spans[1].content.end - 100],
            "code"
        );
        assert_eq!(spans[2].kind, InlineKind::Link);
        assert_eq!(
            &line[spans[2].content.start - 100..spans[2].content.end - 100],
            "Macros"
        );
        assert_eq!(spans[2].meta.as_deref(), Some("https://macros.dev"));
        assert_eq!(spans[3].kind, InlineKind::FootnoteRef);
        assert_eq!(spans[3].meta.as_deref(), Some("1"));
    }

    #[test]
    fn parses_standalone_images_including_angle_bracket_paths_with_spaces() {
        let doc = "\
![](images/plain.png)

![Caption](<./Screenshot 2026-12-28 at 10.58\u{202f}PM.png>)

![Titled](<assets/my chart (1).webp> \"Quarterly\")

![With title](hero.jpg \"Hero\")
";
        let parsed = parse_markdown(doc);
        let imgs: Vec<(&str, &str)> = parsed
            .blocks
            .iter()
            .filter_map(|b| match b {
                ProseBlock::Image { alt, src, .. } => Some((alt.as_str(), src.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            imgs,
            vec![
                ("", "images/plain.png"),
                ("Caption", "./Screenshot 2026-12-28 at 10.58\u{202f}PM.png"),
                ("Titled", "assets/my chart (1).webp"),
                ("With title", "hero.jpg"),
            ]
        );
    }

    #[test]
    fn backslash_before_multibyte_utf8_does_not_panic() {
        for line in [
            "Hello \\— world",
            "Café \\é and \\😀 tail",
            "Trailing backslash \\",
            "*italic \\— span* and **bold \\é span**",
        ] {
            let spans = parse_inline_spans(line, 0);
            for sp in &spans {
                assert!(line.is_char_boundary(sp.full.start));
                assert!(line.is_char_boundary(sp.full.end));
                assert!(line.is_char_boundary(sp.content.start));
                assert!(line.is_char_boundary(sp.content.end));
            }
        }
    }

    #[test]
    fn heading_section_words_exclude_code_blocks_and_comments() {
        let doc = "\
---
title: Ignored Frontmatter Words
---

# One

Hello world.

```rust
fn ignored_code() { let a = 1; let b = 2; }
```

<!-- ignored editorial note words -->

## Two

Three words here.
";
        let parsed = parse_markdown(doc);
        let stats = crate::prose::stats::compute_stats(doc, &parsed);
        assert_eq!(stats.words, 7);
        assert_eq!(parsed.headings.len(), 2);
        assert_eq!(parsed.headings[0].title, "One");
        assert_eq!(parsed.headings[0].section_words, 7);
        assert_eq!(parsed.headings[1].title, "Two");
        assert_eq!(parsed.headings[1].section_words, 4);
    }
}
