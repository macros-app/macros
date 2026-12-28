//! Pure-Rust Unicode display width calculation (East Asian Width + emoji + combining marks)
//! and zero-allocation streaming UTF-8 decoder for split PTY reads.

/// Returns the terminal column width of a Unicode scalar: `0` (combining/control/ZWJ),
/// `1` (normal), or `2` (East Asian Wide/Fullwidth & standard wide emoji).
#[inline(always)]
pub fn cell_width(ch: char) -> usize {
    let v = ch as u32;
    // Ultra-fast ASCII path
    if (0x20..0x7F).contains(&v) {
        return 1;
    }
    if v < 0x20 || (0x7F..0xA0).contains(&v) {
        return 0;
    }
    if v < 0x0300 {
        return 1;
    }
    if is_zero_width(v) {
        return 0;
    }
    if is_wide(v) {
        return 2;
    }
    1
}

/// Returns `true` if `v` is a zero-width combining mark, invisible formatter, variation selector,
/// ZWJ, emoji Fitzpatrick skin-tone modifier, or emoji tag character.
#[inline(always)]
pub fn is_zero_width(v: u32) -> bool {
    if v >= 0x0300 && crate::kitty_placeholder::is_kitty_diacritic(v) {
        return true;
    }
    matches!(
        v,
        0x0300..=0x036F       // Combining Diacritical Marks
            | 0x0483..=0x0489 // Cyrillic combining marks
            | 0x0591..=0x05BD // Hebrew accents / points
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A // Arabic honorifics
            | 0x064B..=0x065F // Arabic harakat
            | 0x0670          // Arabic superscript alef
            | 0x06D6..=0x06DC // Arabic small high marks
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0900..=0x0902 // Devanagari combining signs
            | 0x093A
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D          // Devanagari virama
            | 0x0951..=0x0957
            | 0x0E31          // Thai combining vowels/tones
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
            | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
            | 0x200B..=0x200F // ZWSP, ZWNJ, ZWJ, LRM, RLM
            | 0x202A..=0x202E // Bidi embeddings
            | 0x2060..=0x206F // Word joiner & invisible operators
            | 0x20D0..=0x20FF // Combining Diacritical Marks for Symbols (incl. U+20E3 keycap)
            | 0xFE00..=0xFE0F // Variation Selectors (VS1..VS16)
            | 0xFE20..=0xFE2F // Combining Half Marks
            | 0xFEFF          // BOM / ZWNBSP
            | 0x1F3FB..=0x1F3FF // Emoji Fitzpatrick skin-tone modifiers
            | 0xE0020..=0xE007F // Emoji Tag characters (subdivision flags)
            | 0xE0100..=0xE01EF // Variation Selectors Supplement
    )
}

/// Returns `true` if `ch` is a Unicode Regional Indicator Symbol (`U+1F1E6..=U+1F1FF`),
/// pairs of which combine into a single 2-column flag emoji grapheme cluster.
#[inline(always)]
pub fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

/// Returns `true` if `ch` is a single-width Unicode emoji-capable symbol whose display
/// width upgrades from 1 to 2 columns when followed by Variation Selector-16 (`U+FE0F`)
/// under Mode 2027 grapheme cluster rules.
#[inline(always)]
pub fn is_vs16_upgradable(ch: char) -> bool {
    let v = ch as u32;
    matches!(
        v,
        0x0023 | 0x002A | 0x0030..=0x0039 // #, *, 0..9 (keycap sequences)
            | 0x00A9 | 0x00AE             // © ®
            | 0x203C | 0x2049             // ‼ ⁉
            | 0x2122 | 0x2139             // ™ ℹ
            | 0x2194..=0x2199             // ↔..↙
            | 0x21A9..=0x21AA             // ↩ ↪
            | 0x2328 | 0x23CF             // ⌨ ⏏
            | 0x23ED..=0x23EF | 0x23F1..=0x23F2 | 0x23F8..=0x23FA
            | 0x24C2                      // Ⓜ
            | 0x25AA..=0x25AB | 0x25B6 | 0x25C0 | 0x25FB..=0x25FC
            | 0x2600..=0x2604 | 0x260E | 0x2611 | 0x2618 | 0x261D | 0x2620
            | 0x2622..=0x2623 | 0x2626 | 0x262A | 0x262E..=0x262F
            | 0x2638..=0x263A | 0x2640 | 0x2642
            | 0x265F..=0x2660 | 0x2663 | 0x2665..=0x2666 | 0x2668 | 0x267B | 0x267E
            | 0x2692 | 0x2694..=0x2697 | 0x2699 | 0x269B..=0x269C
            | 0x26A0 | 0x26A7 | 0x26B0..=0x26B1 | 0x26C8 | 0x26CF
            | 0x26D1 | 0x26D3 | 0x26E9 | 0x26F0..=0x26F1 | 0x26F4 | 0x26F7..=0x26F9
            | 0x2702 | 0x2708..=0x2709 | 0x270C..=0x270D | 0x270F | 0x2712
            | 0x2714 | 0x2716 | 0x271D | 0x2721 | 0x2733..=0x2734
            | 0x2744 | 0x2747 | 0x2763..=0x2764
            | 0x27A1 | 0x2934..=0x2935 | 0x2B05..=0x2B07
            | 0x3030 | 0x303D | 0x3297 | 0x3299
    )
}

/// Returns `true` if `ch` can join onto a preceding grapheme cluster ending in ZWJ (`U+200D`).
#[inline(always)]
pub fn can_join_after_zwj(ch: char) -> bool {
    let v = ch as u32;
    // Extended pictographics, gender/symbol pictographs, and non-ASCII script joiners
    // (e.g., family/profession emoji sequences, Devanagari/Arabic ZWJ sequences).
    v >= 0x0600 && !ch.is_whitespace() && !ch.is_control()
}

/// Returns `true` if `v` is an East Asian Wide/Fullwidth or default-emoji-presentation
/// (`Emoji_Presentation=Yes`) double-width codepoint.
#[inline(always)]
pub fn is_wide(v: u32) -> bool {
    if v < 0x1100 {
        return false;
    }
    matches!(
        v,
        0x1100..=0x115F       // Hangul Jamo init
            | 0x231A..=0x231B // ⌚⌛ Watch, Hourglass
            | 0x2329..=0x232A // 〈〉 Angle brackets
            | 0x23E9..=0x23EC // ⏩..⏬ Media double triangles
            | 0x23F0          // ⏰ Alarm clock
            | 0x23F3          // ⏳ Hourglass not done
            | 0x25FD..=0x25FE // ◽◾ Medium small squares
            | 0x2614..=0x2615 // ☔☕ Umbrella, Hot beverage
            | 0x2648..=0x2653 // ♈..♓ Zodiac
            | 0x267F          // ♿ Wheelchair
            | 0x2693          // ⚓ Anchor
            | 0x26A1          // ⚡ High voltage
            | 0x26AA..=0x26AB // ⚪⚫ Medium circles
            | 0x26BD..=0x26BE // ⚽⚾ Sports balls
            | 0x26C4..=0x26C5 // ⛄⛅ Snowman, Sun behind cloud
            | 0x26CE          // ⛎ Ophiuchus
            | 0x26D4          // ⛔ No entry
            | 0x26EA          // ⛪ Church
            | 0x26F2..=0x26F3 // ⛲⛳ Fountain, Flag in hole
            | 0x26F5          // ⛵ Sailboat
            | 0x26FA          // ⛺ Tent
            | 0x26FD          // ⛽ Fuel pump
            | 0x2705          // ✅ Check mark button
            | 0x270A..=0x270B // ✊✋ Raised fist/hand
            | 0x2728          // ✨ Sparkles
            | 0x274C          // ❌ Cross mark
            | 0x274E          // ❎ Cross mark button
            | 0x2753..=0x2755 // ❓..❕ Question/exclamation ornaments
            | 0x2757          // ❗ Exclamation mark
            | 0x2795..=0x2797 // ➕..➗ Heavy math operators
            | 0x27B0          // ➰ Curly loop
            | 0x27BF          // ➿ Double curly loop
            | 0x2B1B..=0x2B1C // ⬛⬜ Large squares
            | 0x2B50          // ⭐ Star
            | 0x2B55          // ⭕ Hollow red circle
            | 0x2E80..=0x303E // CJK Radicals..Punctuation
            | 0x3041..=0x33FF // Hiragana, Katakana, Bopomofo, CJK Compat
            | 0x3400..=0x4DBF // CJK Unified Extension A
            | 0x4E00..=0xA4CF // CJK Unified Ideographs + Yi
            | 0xA960..=0xA97F // Hangul Jamo Extended-A
            | 0xAC00..=0xD7A3 // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFE10..=0xFE19 // Vertical forms
            | 0xFE30..=0xFE6F // CJK Compatibility Forms
            | 0xFF00..=0xFF60 // Fullwidth Forms
            | 0xFFE0..=0xFFE6 // Fullwidth Symbols
            | 0x1F000..=0x1FAFF // Emoji & Pictographs
            | 0x20000..=0x3FFFD // CJK Extensions B..I
    )
}

/// Incremental, zero-allocation byte-by-byte UTF-8 decoder resilient to multi-byte sequences
/// split across PTY reads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Utf8StreamDecoder {
    codepoint: u32,
    remaining: u8,
    min_codepoint: u32,
}

impl Utf8StreamDecoder {
    pub const fn new() -> Self {
        Self {
            codepoint: 0,
            remaining: 0,
            min_codepoint: 0,
        }
    }

    #[inline(always)]
    pub const fn is_idle(&self) -> bool {
        self.remaining == 0
    }

    #[inline(always)]
    pub fn reset(&mut self) {
        self.codepoint = 0;
        self.remaining = 0;
        self.min_codepoint = 0;
    }

    /// Feeds one byte. Returns a decoded `char` when complete, or `None` if more bytes are needed.
    /// Emits `U+FFFD` replacement character on malformed UTF-8 sequences.
    #[inline(always)]
    pub fn decode(&mut self, byte: u8) -> Option<char> {
        if self.remaining == 0 {
            if byte < 0x80 {
                return Some(byte as char);
            } else if (byte & 0xE0) == 0xC0 {
                self.codepoint = (byte & 0x1F) as u32;
                self.remaining = 1;
                self.min_codepoint = 0x80;
                return None;
            } else if (byte & 0xF0) == 0xE0 {
                self.codepoint = (byte & 0x0F) as u32;
                self.remaining = 2;
                self.min_codepoint = 0x800;
                return None;
            } else if (byte & 0xF8) == 0xF0 {
                self.codepoint = (byte & 0x07) as u32;
                self.remaining = 3;
                self.min_codepoint = 0x10000;
                return None;
            } else {
                return Some('\u{FFFD}');
            }
        }

        // Expect UTF-8 continuation byte `10xxxxxx`
        if (byte & 0xC0) != 0x80 {
            self.remaining = 0;
            if byte < 0x80 {
                return Some(byte as char);
            }
            return Some('\u{FFFD}');
        }

        self.codepoint = (self.codepoint << 6) | (byte & 0x3F) as u32;
        self.remaining -= 1;
        if self.remaining == 0 {
            let cp = self.codepoint;
            let min_cp = self.min_codepoint;
            if cp < min_cp || cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
                return Some('\u{FFFD}');
            }
            return Some(char::from_u32(cp).unwrap_or('\u{FFFD}'));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_presentation_symbols_are_single_width() {
        // Common CLI checklist / tree / spinner symbols in U+2300..=U+28FF must be
        // width 1 so TUIs that compute cursor offsets via wcwidth stay aligned.
        for ch in [
            '✓', '✔', '✕', '✖', '✗', '✘', '☐', '☑', '☒', '★', '☆', '●', '○', '❯', '➜', '⎿', '⣿',
            '⚠', 'ℹ', '☀', '♠', '♥', '♪',
        ] {
            assert_eq!(
                cell_width(ch),
                1,
                "U+{:04X} ({ch}) should be single-width",
                ch as u32
            );
        }
    }

    #[test]
    fn emoji_presentation_and_cjk_remain_double_width() {
        for ch in [
            '✅', '❌', '⚡', '✨', '⭐', '⭕', '⌚', '☕', '🚀', '日', '한', 'Ａ',
        ] {
            assert_eq!(
                cell_width(ch),
                2,
                "U+{:04X} ({ch}) should be double-width",
                ch as u32
            );
        }
    }
}
