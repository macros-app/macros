//! Fast, zero-dependency plain-text URL scanner (display-column aware) and linear-time regex/search
//! match spans for terminal rows.

use crate::selection::GridPoint;
use crate::unicode_width::cell_width;

/// A plain-text URL detected in a terminal row (for Cmd+Hover / Cmd+Click without explicit OSC 8).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DetectedUrl {
    pub url: String,
    pub line: usize,
    pub start_col: usize,
    /// Inclusive ending column index.
    pub end_col: usize,
}

impl DetectedUrl {
    pub const fn contains(&self, col: usize) -> bool {
        col >= self.start_col && col <= self.end_col
    }
}

/// A search match span within the combined scrollback + viewport grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchMatch {
    pub line: usize,
    pub start_col: usize,
    pub length: usize,
}

impl SearchMatch {
    pub const fn end_col(&self) -> usize {
        self.start_col + self.length.saturating_sub(1)
    }

    pub const fn point(&self) -> GridPoint {
        GridPoint::new(self.line, self.start_col)
    }

    pub const fn contains(&self, line: usize, col: usize) -> bool {
        self.line == line && col >= self.start_col && col < self.start_col + self.length
    }
}

/// Zero-dependency plain-text URL scanner for terminal rows (`https://`, `http://`, `file://`).
pub struct UrlDetector;

impl UrlDetector {
    const SCHEMES: &'static [&'static str] = &["https://", "http://", "file://"];

    fn is_trailing_trim(ch: char) -> bool {
        matches!(
            ch,
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '`' | '>' | ']' | ')' | '}'
        )
    }

    /// Detects all plain-text URLs in `text`, returning `(url, start_char_idx, end_char_idx_inclusive)`.
    pub fn detect_url_char_spans(text: &str) -> Vec<(String, usize, usize)> {
        if !text.contains("://") {
            return Vec::new();
        }
        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let mut results = Vec::new();

        let mut i = 0;
        while i < n {
            let mut matched_scheme_len = 0;
            for &scheme in Self::SCHEMES {
                let s_len = scheme.len();
                if i + s_len <= n && chars[i..i + s_len].iter().copied().eq(scheme.chars()) {
                    matched_scheme_len = s_len;
                    break;
                }
            }

            if matched_scheme_len == 0 {
                i += 1;
                continue;
            }

            let mut end = i + matched_scheme_len;
            while end < n {
                let ch = chars[end];
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '`') {
                    break;
                }
                end += 1;
            }

            // Trim trailing sentence punctuation while preserving balanced parentheses (e.g. Wikipedia).
            let mut trim_end = end;
            while trim_end > i + matched_scheme_len {
                let last = chars[trim_end - 1];
                if last == ')' {
                    let slice = &chars[i..trim_end];
                    let opens = slice.iter().filter(|&&c| c == '(').count();
                    let closes = slice.iter().filter(|&&c| c == ')').count();
                    if closes <= opens {
                        break;
                    }
                    trim_end -= 1;
                } else if Self::is_trailing_trim(last) {
                    trim_end -= 1;
                } else {
                    break;
                }
            }

            if trim_end > i + matched_scheme_len {
                let candidate: String = chars[i..trim_end].iter().collect();
                results.push((candidate, i, trim_end - 1));
            }
            i = (i + 1).max(end);
        }
        results
    }

    /// Detects all plain-text URLs in `row_text`, returning their display-width-accurate grid
    /// column spans (accounting for double-width CJK/emoji and zero-width combining marks).
    pub fn detect_urls(row_text: &str, line: usize) -> Vec<DetectedUrl> {
        let spans = Self::detect_url_char_spans(row_text);
        if spans.is_empty() {
            return Vec::new();
        }
        // Build per-char (start_col, end_col_inclusive) display-column table.
        let mut col = 0usize;
        let mut char_cols: Vec<(usize, usize)> = Vec::new();
        for ch in row_text.chars() {
            let w = cell_width(ch);
            if w == 0 {
                let prev_col = col.saturating_sub(1);
                char_cols.push((prev_col, prev_col));
            } else {
                let start = col;
                let end = col + w - 1;
                char_cols.push((start, end));
                col += w;
            }
        }
        spans
            .into_iter()
            .filter_map(|(url, sc, ec)| {
                let start_col = char_cols.get(sc)?.0;
                let end_col = char_cols.get(ec)?.1;
                Some(DetectedUrl {
                    url,
                    line,
                    start_col,
                    end_col,
                })
            })
            .collect()
    }

    /// Returns the detected URL covering display column `col` on `row_text`, if any.
    pub fn url_at(col: usize, row_text: &str, line: usize) -> Option<DetectedUrl> {
        Self::detect_urls(row_text, line)
            .into_iter()
            .find(|u| u.contains(col))
    }
}

// --- Zero-dependency linear-time Thompson NFA regex engine for scrollback search ---

#[derive(Debug, Clone)]
enum RegexClass {
    Any,
    Literal(char),
    Digit(bool),
    Word(bool),
    Space(bool),
    Set {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl RegexClass {
    fn matches(&self, ch: char, case_sensitive: bool) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Literal(lit) => {
                if case_sensitive {
                    ch == *lit
                } else {
                    ch.to_lowercase().eq(lit.to_lowercase())
                }
            }
            Self::Digit(neg) => ch.is_ascii_digit() ^ neg,
            Self::Word(neg) => (ch.is_alphanumeric() || ch == '_') ^ neg,
            Self::Space(neg) => ch.is_whitespace() ^ neg,
            Self::Set { negated, ranges } => {
                let hit = ranges.iter().any(|&(lo, hi)| {
                    if case_sensitive {
                        ch >= lo && ch <= hi
                    } else {
                        let lc = ch.to_ascii_lowercase();
                        lc >= lo.to_ascii_lowercase() && lc <= hi.to_ascii_lowercase()
                    }
                });
                hit ^ negated
            }
        }
    }
}

#[derive(Debug, Clone)]
enum NfaState {
    Match,
    StartAnchor(usize),
    EndAnchor(usize),
    Consume(RegexClass, usize),
    Split(usize, usize),
}

struct NfaProgram {
    states: Vec<NfaState>,
    start: usize,
}

impl NfaProgram {
    fn compile(pattern: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = RegexCompiler {
            chars: &chars,
            pos: 0,
            depth: 0,
            states: Vec::new(),
        };
        let (start, ends) = p.parse_alt()?;
        if p.pos != p.chars.len() {
            return Err(format!("unexpected character at position {}", p.pos));
        }
        let match_id = p.push(NfaState::Match)?;
        p.patch(&ends, match_id);
        Ok(Self {
            states: p.states,
            start,
        })
    }

    /// Finds all non-overlapping matches as `(start_char_idx, end_char_idx_exclusive)` in `chars`.
    fn find_all(&self, chars: &[char], case_sensitive: bool) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let n = chars.len();
        let mut start = 0usize;
        while start <= n {
            if let Some(end) = self.longest_match_at(chars, start, case_sensitive)
                && end > start
            {
                out.push((start, end));
                start = end;
                continue;
            }
            start += 1;
        }
        out
    }

    fn longest_match_at(
        &self,
        chars: &[char],
        start_pos: usize,
        case_sensitive: bool,
    ) -> Option<usize> {
        let mut current = Vec::new();
        let mut next = Vec::new();
        let mut visited = vec![0u32; self.states.len()];
        let mut stamp = 1u32;

        self.add_closure(
            self.start,
            start_pos,
            chars.len(),
            &mut current,
            &mut visited,
            stamp,
        );
        let mut best: Option<usize> = current
            .iter()
            .any(|&s| matches!(self.states[s], NfaState::Match))
            .then_some(start_pos);

        let mut pos = start_pos;
        while pos < chars.len() && !current.is_empty() {
            let ch = chars[pos];
            pos += 1;
            next.clear();
            stamp = stamp.wrapping_add(1);
            if stamp == 0 {
                visited.fill(0);
                stamp = 1;
            }
            for &sid in &current {
                if let NfaState::Consume(ref cls, target) = self.states[sid]
                    && cls.matches(ch, case_sensitive)
                {
                    self.add_closure(target, pos, chars.len(), &mut next, &mut visited, stamp);
                }
            }
            std::mem::swap(&mut current, &mut next);
            if current
                .iter()
                .any(|&s| matches!(self.states[s], NfaState::Match))
            {
                best = Some(pos);
            }
        }
        best
    }

    fn add_closure(
        &self,
        start: usize,
        pos: usize,
        len: usize,
        list: &mut Vec<usize>,
        visited: &mut [u32],
        stamp: u32,
    ) {
        let mut stack = vec![start];
        while let Some(sid) = stack.pop() {
            if sid >= self.states.len() || visited[sid] == stamp {
                continue;
            }
            visited[sid] = stamp;
            match self.states[sid] {
                NfaState::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                NfaState::StartAnchor(target) => {
                    if pos == 0 {
                        stack.push(target);
                    }
                }
                NfaState::EndAnchor(target) => {
                    if pos == len {
                        stack.push(target);
                    }
                }
                NfaState::Consume(_, _) | NfaState::Match => {
                    list.push(sid);
                }
            }
        }
    }
}

struct RegexCompiler<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
    states: Vec<NfaState>,
}

const UNPATCHED: usize = usize::MAX;
const MAX_REGEX_NESTING_DEPTH: usize = 64;
const MAX_REGEX_STATES: usize = 4096;

impl<'a> RegexCompiler<'a> {
    fn push(&mut self, state: NfaState) -> Result<usize, String> {
        if self.states.len() >= MAX_REGEX_STATES {
            return Err("regex exceeds maximum complexity".to_string());
        }
        let id = self.states.len();
        self.states.push(state);
        Ok(id)
    }

    fn patch(&mut self, outs: &[(usize, bool)], target: usize) {
        for &(sid, second) in outs {
            match &mut self.states[sid] {
                NfaState::Consume(_, dst)
                | NfaState::StartAnchor(dst)
                | NfaState::EndAnchor(dst) => *dst = target,
                NfaState::Split(a, b) => {
                    if second {
                        *b = target;
                    } else {
                        *a = target;
                    }
                }
                NfaState::Match => {}
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<(usize, Vec<(usize, bool)>), String> {
        let (mut start, mut outs) = self.parse_concat()?;
        while self.peek() == Some('|') {
            self.pos += 1;
            let (rhs_start, mut rhs_outs) = self.parse_concat()?;
            let split = self.push(NfaState::Split(start, rhs_start))?;
            start = split;
            outs.append(&mut rhs_outs);
        }
        Ok((start, outs))
    }

    fn parse_concat(&mut self) -> Result<(usize, Vec<(usize, bool)>), String> {
        let mut first: Option<(usize, Vec<(usize, bool)>)> = None;
        while let Some(ch) = self.peek() {
            if matches!(ch, ')' | '|') {
                break;
            }
            let atom = self.parse_quantified()?;
            first = Some(match first {
                None => atom,
                Some((s1, outs1)) => {
                    self.patch(&outs1, atom.0);
                    (s1, atom.1)
                }
            });
        }
        match first {
            Some(frag) => Ok(frag),
            None => {
                // Empty branch: epsilon split to unpatched target.
                let s = self.push(NfaState::Split(UNPATCHED, UNPATCHED))?;
                Ok((s, vec![(s, false), (s, true)]))
            }
        }
    }

    fn parse_quantified(&mut self) -> Result<(usize, Vec<(usize, bool)>), String> {
        let (start, mut outs) = self.parse_atom()?;
        if let Some(q) = self.peek() {
            match q {
                '*' => {
                    self.pos += 1;
                    let split = self.push(NfaState::Split(start, UNPATCHED))?;
                    self.patch(&outs, split);
                    return Ok((split, vec![(split, true)]));
                }
                '+' => {
                    self.pos += 1;
                    let split = self.push(NfaState::Split(start, UNPATCHED))?;
                    self.patch(&outs, split);
                    return Ok((start, vec![(split, true)]));
                }
                '?' => {
                    self.pos += 1;
                    let split = self.push(NfaState::Split(start, UNPATCHED))?;
                    outs.push((split, true));
                    return Ok((split, outs));
                }
                _ => {}
            }
        }
        Ok((start, outs))
    }

    fn parse_atom(&mut self) -> Result<(usize, Vec<(usize, bool)>), String> {
        let ch = self
            .peek()
            .ok_or_else(|| "unexpected end of regex".to_string())?;
        self.pos += 1;
        match ch {
            '(' => {
                if self.depth >= MAX_REGEX_NESTING_DEPTH {
                    return Err("regex nesting depth exceeded".to_string());
                }
                self.depth += 1;
                let inner = self.parse_alt();
                self.depth -= 1;
                let inner = inner?;
                if self.peek() != Some(')') {
                    return Err("unclosed '(' in regex".to_string());
                }
                self.pos += 1;
                Ok(inner)
            }
            '^' => {
                let s = self.push(NfaState::StartAnchor(UNPATCHED))?;
                Ok((s, vec![(s, false)]))
            }
            '$' => {
                let s = self.push(NfaState::EndAnchor(UNPATCHED))?;
                Ok((s, vec![(s, false)]))
            }
            '.' => {
                let s = self.push(NfaState::Consume(RegexClass::Any, UNPATCHED))?;
                Ok((s, vec![(s, false)]))
            }
            '[' => self.parse_char_class(),
            '\\' => {
                let esc = self
                    .peek()
                    .ok_or_else(|| "trailing backslash in regex".to_string())?;
                self.pos += 1;
                let cls = match esc {
                    'd' => RegexClass::Digit(false),
                    'D' => RegexClass::Digit(true),
                    'w' => RegexClass::Word(false),
                    'W' => RegexClass::Word(true),
                    's' => RegexClass::Space(false),
                    'S' => RegexClass::Space(true),
                    other => RegexClass::Literal(other),
                };
                let s = self.push(NfaState::Consume(cls, UNPATCHED))?;
                Ok((s, vec![(s, false)]))
            }
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{ch}'")),
            lit => {
                let s = self.push(NfaState::Consume(RegexClass::Literal(lit), UNPATCHED))?;
                Ok((s, vec![(s, false)]))
            }
        }
    }

    fn parse_char_class(&mut self) -> Result<(usize, Vec<(usize, bool)>), String> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ']' && !ranges.is_empty() {
                self.pos += 1;
                let s = self.push(NfaState::Consume(
                    RegexClass::Set { negated, ranges },
                    UNPATCHED,
                ))?;
                return Ok((s, vec![(s, false)]));
            }
            let c = self.next_class_char()?;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']') {
                self.pos += 1;
                let hi = self.next_class_char()?;
                ranges.push(if c <= hi { (c, hi) } else { (hi, c) });
            } else {
                ranges.push((c, c));
            }
        }
        Err("unclosed '[' in regex".to_string())
    }

    fn next_class_char(&mut self) -> Result<char, String> {
        let ch = self
            .peek()
            .ok_or_else(|| "unclosed '[' in regex".to_string())?;
        self.pos += 1;
        if ch == '\\' {
            let esc = self
                .peek()
                .ok_or_else(|| "trailing backslash in character class".to_string())?;
            self.pos += 1;
            Ok(esc)
        } else {
            Ok(ch)
        }
    }
}

/// Finds all non-overlapping regex matches in `text`, returning `(start_char_idx, end_char_idx_exclusive)`.
pub(crate) fn regex_char_spans(
    text: &str,
    pattern: &str,
    case_sensitive: bool,
) -> Result<Vec<(usize, usize)>, String> {
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    let prog = NfaProgram::compile(pattern)?;
    let chars: Vec<char> = text.chars().collect();
    Ok(prog.find_all(&chars, case_sensitive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::GridPoint;
    use crate::terminal::Terminal;

    #[test]
    fn detect_urls_computes_display_columns_past_wide_cjk_and_emoji() {
        // "日 " occupies 3 display columns (2 + 1), so URL starts at col 3, not char index 2.
        let urls = UrlDetector::detect_urls("日 https://example.com/ok.", 0);
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].url, "https://example.com/ok");
        assert_eq!(urls[0].start_col, 3);
        assert_eq!(urls[0].end_col, 3 + "https://example.com/ok".len() - 1);
        assert!(UrlDetector::url_at(3, "日 https://example.com/ok.", 0).is_some());
        assert!(UrlDetector::url_at(2, "日 https://example.com/ok.", 0).is_none());
    }

    #[test]
    fn wrapped_urls_and_wrapped_literal_and_regex_search() {
        let mut term = Terminal::new(20, 6, 100);
        // 33-char URL wraps across row 0 (20 cols) and row 1 (13 cols).
        term.feed_str("https://example.com/very/long/url\r\n");
        // Wrapped phrase across row 2 and row 3.
        term.feed_str("prefix error_code_429_throttled suffix\r\n");

        // Hovering on row 0 OR row 1 recovers the full wrapped URL and row-local span.
        let (u0, s0, e0) = term.url_at(GridPoint::new(0, 5)).expect("url on row 0");
        assert_eq!(u0, "https://example.com/very/long/url");
        assert_eq!((s0, e0), (0, 19));

        let (u1, s1, e1) = term.url_at(GridPoint::new(1, 3)).expect("url on row 1");
        assert_eq!(u1, "https://example.com/very/long/url");
        assert_eq!((s1, e1), (0, 12));

        // Literal search finds match spanning soft wrap across rows 2 and 3.
        let hits = term.search_matches("error_code_429_throttled", false);
        assert_eq!(
            hits.len(),
            2,
            "wrapped match should emit one span per row: {hits:?}"
        );
        assert_eq!(hits[0].line, 2);
        assert_eq!(hits[0].start_col, 7);
        assert_eq!(hits[0].length, 13);
        assert_eq!(hits[1].line, 3);
        assert_eq!(hits[1].start_col, 0);
        assert_eq!(hits[1].length, 11);

        // Regex search finds pattern spanning soft wrap across rows 2 and 3.
        let regex_hits = term.search_regex(r"error_code_\d+_[a-z]+", false).unwrap();
        assert_eq!(regex_hits, hits);

        // Invalid regex returns Err cleanly without panicking.
        assert!(term.search_regex("(unclosed", false).is_err());

        // Deeply nested parentheses and overly large patterns are rejected safely.
        let deep = format!("{}a{}", "(".repeat(256), ")".repeat(256));
        assert!(term.search_regex(&deep, false).is_err());

        let huge = "a*".repeat(MAX_REGEX_STATES);
        assert!(term.search_regex(&huge, false).is_err());
    }
}
