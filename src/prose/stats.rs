//! Live writing telemetry and craft analysis lenses for Prose buffers:
//!
//! - Word, character, sentence, and paragraph counts + reading time (~238 wpm).
//! - Sentence boundary detection (for Focus: Sentence and Rhythm lens).
//! - Dialogue span detection (for Dialogue lens).
//! - Echo / crutch-word detection (repeated words within a nearby window +
//!   common weak/filler adverbs).

use std::collections::HashMap;
use std::ops::Range;

use super::parse::{ParsedProse, ProseBlock};

/// Reading speed assumed for reading-time estimates (average adult non-fiction/blog).
pub const WORDS_PER_MINUTE: usize = 238;

/// Live writing telemetry computed from a parsed document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProseStats {
    pub words: usize,
    pub chars: usize,
    pub sentences: usize,
    pub paragraphs: usize,
    /// Rounded reading time in minutes (at least 1 when words > 0).
    pub reading_minutes: usize,
}

/// Count words in a slice of prose text (ignoring bare Markdown punctuation).
pub fn count_words(text: &str) -> usize {
    text.split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .count()
}

/// Compute document stats, excluding frontmatter, code blocks, and HTML comments
/// so word counts reflect actual prose.
pub fn compute_stats(text: &str, parsed: &ParsedProse) -> ProseStats {
    let mut words = 0usize;
    let mut chars = 0usize;
    let mut sentences = 0usize;
    let mut paragraphs = 0usize;

    for block in &parsed.blocks {
        match block {
            ProseBlock::Frontmatter(_)
            | ProseBlock::Blank { .. }
            | ProseBlock::CodeBlock { .. }
            | ProseBlock::SceneBreak { .. }
            | ProseBlock::Comment { .. } => {}
            ProseBlock::Heading { content, .. }
            | ProseBlock::ListItem { content, .. }
            | ProseBlock::FootnoteDef { content, .. } => {
                let s = &text[content.clone()];
                words += count_words(s);
                chars += s.chars().count();
                sentences += split_sentences(s, 0).len();
            }
            ProseBlock::Image { alt, .. } => {
                words += count_words(alt);
                chars += alt.chars().count();
            }
            ProseBlock::Paragraph { range, .. } => {
                let s = &text[range.clone()];
                words += count_words(s);
                chars += s.chars().count();
                sentences += split_sentences(s, 0).len().max(1);
                paragraphs += 1;
            }
            ProseBlock::Blockquote { range, .. } => {
                let s = &text[range.clone()];
                words += count_words(s);
                chars += s.chars().count();
                sentences += split_sentences(s, 0).len().max(1);
                paragraphs += 1;
            }
        }
    }

    let reading_minutes = if words == 0 {
        0
    } else {
        words.div_ceil(WORDS_PER_MINUTE)
    };

    ProseStats {
        words,
        chars,
        sentences,
        paragraphs,
        reading_minutes,
    }
}

/// Split `text` (at buffer offset `base`) into sentence byte ranges.
pub fn split_sentences(text: &str, base: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut start = 0;

    // Skip leading whitespace.
    while start < len && bytes[start].is_ascii_whitespace() {
        start += 1;
    }

    let mut i = start;
    while i < len {
        let ch = text[i..].chars().next().unwrap();
        let next_i = i + ch.len_utf8();
        let is_term = matches!(ch, '.' | '!' | '?');
        if is_term {
            // Consume trailing closing quotes/parens or ellipsis dots.
            let mut end = next_i;
            while end < len {
                let c2 = text[end..].chars().next().unwrap();
                if matches!(
                    c2,
                    '.' | '!' | '?' | '"' | '\'' | ')' | ']' | '\u{201D}' | '\u{2019}'
                ) {
                    end += c2.len_utf8();
                } else {
                    break;
                }
            }
            // Only end the sentence at EOF or followed by whitespace (avoiding `e.g.` or URLs).
            let boundary = end >= len || text[end..].starts_with(char::is_whitespace);
            if boundary && end > start {
                out.push((base + start)..(base + end));
                start = end;
                while start < len && bytes[start].is_ascii_whitespace() {
                    start += 1;
                }
                i = start;
                continue;
            }
        }
        i = next_i;
    }

    if start < len {
        let trimmed_end = text[start..].trim_end().len();
        if trimmed_end > 0 {
            out.push((base + start)..(base + start + trimmed_end));
        }
    }
    out
}

/// Find the active sentence byte range containing `cursor` within `block_range`.
pub fn active_sentence_range(
    text: &str,
    block_range: Range<usize>,
    cursor: usize,
) -> Option<Range<usize>> {
    let slice = text.get(block_range.clone())?;
    let sentences = split_sentences(slice, block_range.start);
    sentences
        .iter()
        .find(|r| cursor >= r.start && cursor <= r.end)
        .cloned()
        .or_else(|| {
            // Cursor sitting in whitespace between two sentences: snap to the nearest following or preceding one.
            sentences
                .iter()
                .find(|r| cursor < r.start)
                .or_else(|| sentences.last())
                .cloned()
        })
}

/// Rhythm bucket for a sentence (used by `ProseLens::Rhythm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RhythmBucket {
    /// Punchy short sentence (<= 8 words).
    Short,
    /// Balanced medium sentence (9..=22 words).
    Medium,
    /// Long / potentially sprawling sentence (>= 23 words).
    Long,
}

/// Return `(byte_range, RhythmBucket)` for every sentence in `line` at `base`.
pub fn sentence_rhythms(
    text: &str,
    block_range: Range<usize>,
) -> Vec<(Range<usize>, RhythmBucket)> {
    let Some(slice) = text.get(block_range.clone()) else {
        return Vec::new();
    };
    split_sentences(slice, block_range.start)
        .into_iter()
        .map(|r| {
            let w = count_words(&text[r.clone()]);
            let bucket = if w <= 8 {
                RhythmBucket::Short
            } else if w <= 22 {
                RhythmBucket::Medium
            } else {
                RhythmBucket::Long
            };
            (r, bucket)
        })
        .collect()
}

/// Byte ranges of quoted dialogue (`"..."` or `“...”`) inside `text` at `base`.
pub fn dialogue_ranges(text: &str, base: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut in_quote: Option<(usize, char)> = None;
    for (idx, ch) in text.char_indices() {
        match in_quote {
            None => {
                if ch == '"' {
                    in_quote = Some((idx, '"'));
                } else if ch == '\u{201C}' {
                    in_quote = Some((idx, '\u{201D}'));
                }
            }
            Some((start, close)) => {
                if ch == close {
                    out.push((base + start)..(base + idx + ch.len_utf8()));
                    in_quote = None;
                }
            }
        }
    }
    if let Some((start, _)) = in_quote {
        out.push((base + start)..(base + text.len()));
    }
    out
}

/// Craft flag type for `ProseLens::Echo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoKind {
    /// Repeated notable word within the nearby word window.
    Echo,
    /// Common weak/crutch filler word.
    Crutch,
}

const CRUTCH_WORDS: &[&str] = &[
    "very",
    "really",
    "just",
    "actually",
    "basically",
    "literally",
    "suddenly",
    "simply",
    "somewhat",
    "perhaps",
    "slightly",
    "quite",
    "rather",
    "almost",
    "totally",
    "completely",
];

const STOP_WORDS: &[&str] = &[
    "about", "after", "again", "against", "because", "before", "being", "between", "could",
    "every", "first", "found", "great", "might", "never", "other", "place", "right", "should",
    "since", "small", "sound", "still", "their", "there", "these", "thing", "think", "those",
    "three", "through", "under", "water", "where", "which", "while", "world", "would", "write",
    "years",
];

/// Find echoed notable words (repeated within 35 words) and crutch words inside
/// `text` at buffer offset `base`.
pub fn echo_and_crutch_ranges(text: &str, base: usize) -> Vec<(Range<usize>, EchoKind)> {
    let mut out = Vec::new();
    let mut last_seen: HashMap<String, usize> = HashMap::new();
    let mut word_idx = 0usize;

    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap();
        if !ch.is_alphabetic() {
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < bytes.len() {
            let c = text[i..].chars().next().unwrap();
            if c.is_alphabetic() || c == '\'' || c == '\u{2019}' {
                i += c.len_utf8();
            } else {
                break;
            }
        }
        let raw = &text[start..i];
        let lower = raw.to_ascii_lowercase();
        if CRUTCH_WORDS.contains(&lower.as_str()) {
            out.push(((base + start)..(base + i), EchoKind::Crutch));
        } else if lower.len() >= 5 && !STOP_WORDS.contains(&lower.as_str()) {
            if let Some(&prev) = last_seen.get(&lower)
                && word_idx.saturating_sub(prev) <= 35
            {
                out.push(((base + start)..(base + i), EchoKind::Echo));
            }
            last_seen.insert(lower, word_idx);
        }
        word_idx += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prose::parse::parse_markdown;

    #[test]
    fn stats_exclude_frontmatter_and_code() {
        let doc = "---\ntitle: Ignored\n---\n\n# Heading\n\nOne two three. Four five!\n\n```rust\nlet x = 1;\n```\n";
        let parsed = parse_markdown(doc);
        let stats = compute_stats(doc, &parsed);
        assert_eq!(stats.words, 6); // Heading + One two three Four five
        assert_eq!(stats.paragraphs, 1);
        assert_eq!(stats.reading_minutes, 1);
    }

    #[test]
    fn detects_dialogue_and_crutch_echo_words() {
        let s = "She walked into the luminous room. \"It is very luminous,\" he said.";
        let dial = dialogue_ranges(s, 0);
        assert_eq!(dial.len(), 1);
        assert_eq!(&s[dial[0].clone()], "\"It is very luminous,\"");

        let flags = echo_and_crutch_ranges(s, 0);
        assert!(
            flags
                .iter()
                .any(|(r, k)| &s[r.clone()] == "very" && *k == EchoKind::Crutch)
        );
        assert!(
            flags
                .iter()
                .any(|(r, k)| &s[r.clone()] == "luminous" && *k == EchoKind::Echo)
        );
    }
}
