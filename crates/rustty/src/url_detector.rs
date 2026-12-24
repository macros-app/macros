//! Fast, zero-dependency plain-text URL scanner and search match spans for terminal rows.

use crate::selection::GridPoint;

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

    /// Detects all plain-text URLs in `row_text`, returning their grid column spans.
    pub fn detect_urls(row_text: &str, line: usize) -> Vec<DetectedUrl> {
        if !row_text.contains("://") {
            return Vec::new();
        }
        let chars: Vec<char> = row_text.chars().collect();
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
                results.push(DetectedUrl {
                    url: candidate,
                    line,
                    start_col: i,
                    end_col: trim_end - 1,
                });
            }
            i = (i + 1).max(end);
        }
        results
    }

    /// Returns the detected URL covering `col` on `row_text`, if any.
    pub fn url_at(col: usize, row_text: &str, line: usize) -> Option<DetectedUrl> {
        Self::detect_urls(row_text, line)
            .into_iter()
            .find(|u| u.contains(col))
    }
}
