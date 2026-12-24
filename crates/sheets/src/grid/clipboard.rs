//! Clipboard TSV/CSV block parsing and formatting for grid cells.

/// Split clipboard text into a block of cells. Tab-separated with line
/// breaks — the format Excel, Sheets, and Numbers all put on the clipboard —
/// with a single trailing line break dropped. A field that starts with `"`
/// is quoted the way Excel copies a cell holding a tab, newline, or quote
/// (`""` inside is one `"`), so [`to_tsv_block`] round-trips exactly.
pub fn parse_tsv_block(text: &str) -> Vec<Vec<String>> {
    split_delimited(text, '\t')
}

/// Clipboard text as cells, whatever app it came from. Tab-separated text is
/// TSV. Without tabs, two or more lines that all split into the same number
/// (> 1) of fields on `,` `;` or `|` — CSV copied from a text buffer or a
/// terminal — split on that delimiter (the grid's own `preferred` first).
/// Anything else is one column, one line per cell; a single line is never
/// split (so pasting `Smith, John` stays one cell).
pub fn parse_clipboard_block(text: &str, preferred: u8) -> Vec<Vec<String>> {
    if text.contains('\t') {
        return parse_tsv_block(text);
    }
    let mut candidates = vec![preferred as char];
    candidates.extend(
        [',', ';', '|']
            .into_iter()
            .filter(|&d| d != preferred as char),
    );
    for d in candidates {
        if d == '\t' || !text.contains(d) {
            continue;
        }
        let block = split_delimited(text, d);
        let lines = block.iter().filter(|r| r.iter().any(|c| !c.is_empty()));
        let widths: Vec<usize> = lines.map(Vec::len).collect();
        if widths.len() >= 2 && widths[0] > 1 && widths.iter().all(|&w| w == widths[0]) {
            return block;
        }
    }
    parse_tsv_block(text)
}

/// Split `text` into rows of fields on `delim`, with CSV quoting: a field
/// that starts with `"` runs to the closing `"` (which may span lines), `""`
/// inside it being a literal quote. A quote that never closes, or is followed
/// by stray text, leaves the field literal. One trailing line break is
/// dropped; `\r\n` and `\n` both end a row.
fn split_delimited(text: &str, delim: char) -> Vec<Vec<String>> {
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let chars: Vec<char> = text.chars().collect();
    let mut rows = vec![Vec::new()];
    let mut i = 0;
    loop {
        let (field, next) = if chars.get(i) == Some(&'"') {
            match quoted_field(&chars, i, delim) {
                Some(done) => done,
                None => plain_field(&chars, i, delim),
            }
        } else {
            plain_field(&chars, i, delim)
        };
        rows.last_mut().expect("a row").push(field);
        i = next;
        match chars.get(i) {
            None => break,
            Some(&c) if c == delim => i += 1,
            Some('\r') => {
                i += if chars.get(i + 1) == Some(&'\n') {
                    2
                } else {
                    1
                };
                rows.push(Vec::new());
            }
            Some(_) => {
                // '\n'
                i += 1;
                rows.push(Vec::new());
            }
        }
    }
    rows
}

/// An unquoted field from `i`: up to the next delimiter or line break.
fn plain_field(chars: &[char], i: usize, delim: char) -> (String, usize) {
    let end = chars[i..]
        .iter()
        .position(|&c| c == delim || c == '\n' || c == '\r')
        .map_or(chars.len(), |p| i + p);
    let field: String = chars[i..end].iter().collect();
    (field.strip_suffix('\r').unwrap_or(&field).to_string(), end)
}

/// A quoted field opening at `i`, or `None` when the quoting is broken.
fn quoted_field(chars: &[char], i: usize, delim: char) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut j = i + 1;
    loop {
        match chars.get(j)? {
            '"' if chars.get(j + 1) == Some(&'"') => {
                out.push('"');
                j += 2;
            }
            '"' => {
                j += 1;
                return match chars.get(j) {
                    None => Some((out, j)),
                    Some(&c) if c == delim || c == '\n' || c == '\r' => Some((out, j)),
                    Some(_) => None,
                };
            }
            &c => {
                out.push(c);
                j += 1;
            }
        }
    }
}

/// The inverse of [`parse_tsv_block`]: tabs between cells, `\n` after rows.
/// Cell text containing a tab or newline is quoted, the way Excel copies it.
pub fn to_tsv_block(rows: &[Vec<String>]) -> String {
    super::export::to_delimited(rows, '\t')
}
