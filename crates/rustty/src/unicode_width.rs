//! Pure-Rust Unicode 16/17 display width calculation (East Asian Width + `Emoji_Presentation` +
//! combining/default-ignorable marks), O(1) packed BMP lookup table with configurable
//! `East_Asian_Width=Ambiguous` width, UAX #29 grapheme cluster boundary classification (Mode
//! 2027), and zero-allocation streaming UTF-8 decoder for split PTY reads.

use std::sync::OnceLock;

#[inline(always)]
fn in_ranges(v: u32, ranges: &[(u32, u32)]) -> bool {
    ranges
        .binary_search_by(|&(lo, hi)| {
            if v < lo {
                std::cmp::Ordering::Greater
            } else if v > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Sorted inclusive ranges of Unicode zero-width scalars (`Mn`, `Me`, default-ignorable `Cf`,
/// Hangul Jamo medial vowels/trailing consonants `V`/`T`, variation selectors, emoji modifiers/tags).
const ZERO_WIDTH_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036F), // Combining Diacritical Marks
    (0x0483, 0x0489), // Cyrillic combining marks
    (0x0591, 0x05BD), // Hebrew accents / points
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A), // Arabic honorifics
    (0x061C, 0x061C), // Arabic Letter Mark
    (0x064B, 0x065F), // Arabic harakat
    (0x0670, 0x0670), // Arabic superscript alef
    (0x06D6, 0x06DC), // Arabic small high marks
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711), // Syriac
    (0x0730, 0x074A),
    (0x07A6, 0x07B0), // Thaana
    (0x07EB, 0x07F3), // NKo
    (0x07FD, 0x07FD),
    (0x0816, 0x0819), // Samaritan
    (0x081B, 0x0823),
    (0x0825, 0x0827),
    (0x0829, 0x082D),
    (0x0859, 0x085B), // Mandaic
    (0x0898, 0x089F), // Arabic Extended-B
    (0x08CA, 0x08E1), // Arabic Extended-A
    (0x08E3, 0x0902), // Arabic + Devanagari combining signs
    (0x093A, 0x093A),
    (0x093C, 0x093C),
    (0x0941, 0x0948),
    (0x094D, 0x094D), // Devanagari virama
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0981), // Bengali
    (0x09BC, 0x09BC),
    (0x09C1, 0x09C4),
    (0x09CD, 0x09CD), // Bengali virama
    (0x09E2, 0x09E3),
    (0x09FE, 0x09FE),
    (0x0A01, 0x0A02), // Gurmukhi
    (0x0A3C, 0x0A3C),
    (0x0A41, 0x0A42),
    (0x0A47, 0x0A48),
    (0x0A4B, 0x0A4D), // Gurmukhi virama
    (0x0A51, 0x0A51),
    (0x0A70, 0x0A71),
    (0x0A75, 0x0A75),
    (0x0A81, 0x0A82), // Gujarati
    (0x0ABC, 0x0ABC),
    (0x0AC1, 0x0AC5),
    (0x0AC7, 0x0AC8),
    (0x0ACD, 0x0ACD), // Gujarati virama
    (0x0AE2, 0x0AE3),
    (0x0AFA, 0x0AFF),
    (0x0B01, 0x0B01), // Oriya
    (0x0B3C, 0x0B3C),
    (0x0B3F, 0x0B3F),
    (0x0B41, 0x0B44),
    (0x0B4D, 0x0B4D), // Oriya virama
    (0x0B55, 0x0B56),
    (0x0B62, 0x0B63),
    (0x0B82, 0x0B82), // Tamil
    (0x0BC0, 0x0BC0),
    (0x0BCD, 0x0BCD), // Tamil virama
    (0x0C00, 0x0C00), // Telugu
    (0x0C04, 0x0C04),
    (0x0C3C, 0x0C3C),
    (0x0C3E, 0x0C40),
    (0x0C46, 0x0C48),
    (0x0C4A, 0x0C4D), // Telugu virama
    (0x0C55, 0x0C56),
    (0x0C62, 0x0C63),
    (0x0C81, 0x0C81), // Kannada
    (0x0CBC, 0x0CBC),
    (0x0CBF, 0x0CBF),
    (0x0CC6, 0x0CC6),
    (0x0CCC, 0x0CCD), // Kannada virama
    (0x0CE2, 0x0CE3),
    (0x0D00, 0x0D01), // Malayalam
    (0x0D3B, 0x0D3C),
    (0x0D41, 0x0D44),
    (0x0D4D, 0x0D4D), // Malayalam virama
    (0x0D62, 0x0D63),
    (0x0D81, 0x0D81), // Sinhala
    (0x0DCA, 0x0DCA),
    (0x0DD2, 0x0DD4),
    (0x0DD6, 0x0DD6),
    (0x0E31, 0x0E31), // Thai combining vowels/tones
    (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1), // Lao
    (0x0EB4, 0x0EBC),
    (0x0EC8, 0x0ECE),
    (0x0F18, 0x0F19), // Tibetan
    (0x0F35, 0x0F35),
    (0x0F37, 0x0F37),
    (0x0F39, 0x0F39),
    (0x0F71, 0x0F7E),
    (0x0F80, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC),
    (0x0FC6, 0x0FC6),
    (0x102D, 0x1030), // Myanmar
    (0x1032, 0x1037),
    (0x1039, 0x103A),
    (0x103D, 0x103E),
    (0x1058, 0x1059),
    (0x105E, 0x1060),
    (0x1071, 0x1074),
    (0x1082, 0x1082),
    (0x1085, 0x1086),
    (0x108D, 0x108D),
    (0x109D, 0x109D),
    (0x1160, 0x11FF), // Hangul Jamo medial vowels (V) & trailing consonants (T)
    (0x135D, 0x135F), // Ethiopic
    (0x1712, 0x1714), // Tagalog
    (0x1732, 0x1733), // Hanunoo
    (0x1752, 0x1753), // Buhid
    (0x1772, 0x1773), // Tagbanwa
    (0x17B4, 0x17B5), // Khmer
    (0x17B7, 0x17BD),
    (0x17C6, 0x17C6),
    (0x17C9, 0x17D3),
    (0x17DD, 0x17DD),
    (0x180B, 0x180F), // Mongolian Free Variation Selectors + Vowel Separator
    (0x1885, 0x1886),
    (0x18A9, 0x18A9),
    (0x1AB0, 0x1AFF), // Combining Diacritical Marks Extended
    (0x1DC0, 0x1DFF), // Combining Diacritical Marks Supplement
    (0x200B, 0x200F), // ZWSP, ZWNJ, ZWJ, LRM, RLM
    (0x202A, 0x202E), // Bidi embeddings
    (0x2060, 0x206F), // Word joiner & invisible operators
    (0x20D0, 0x20FF), // Combining Diacritical Marks for Symbols (incl. U+20E3 keycap)
    (0x2CEF, 0x2CF1), // Coptic
    (0x2D7F, 0x2D7F), // Tifinagh
    (0x2DE0, 0x2DFF), // Cyrillic Extended-A
    (0x302A, 0x302D), // Ideographic tone marks
    (0x3099, 0x309A), // Combining Katakana-Hiragana voiced sound marks
    (0xA66F, 0xA672), // Cyrillic Extended-B
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1), // Bamum
    (0xA802, 0xA802), // Syloti Nagri
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA825, 0xA826),
    (0xA82C, 0xA82C),
    (0xA8C4, 0xA8C5), // Saurashtra
    (0xA8E0, 0xA8F1), // Devanagari Extended
    (0xA8FF, 0xA8FF),
    (0xD7B0, 0xD7FF), // Hangul Jamo Extended-B (V/T)
    (0xFE00, 0xFE0F), // Variation Selectors (VS1..VS16)
    (0xFE20, 0xFE2F), // Combining Half Marks
    (0xFEFF, 0xFEFF), // BOM / ZWNBSP
    (0xFFF9, 0xFFFB), // Interlinear annotation controls
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A03),
    (0x10A05, 0x10A06),
    (0x10A0C, 0x10A0F),
    (0x10A38, 0x10A3A),
    (0x10A3F, 0x10A3F),
    (0x11001, 0x11001), // Brahmi
    (0x11038, 0x11046),
    (0x1107F, 0x11081),
    (0x110B3, 0x110B6),
    (0x110B9, 0x110BA),
    (0x1D167, 0x1D169), // Musical combining symbols
    (0x1D173, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1F3FB, 0x1F3FF), // Emoji Fitzpatrick skin-tone modifiers
    (0xE0001, 0xE0001), // Language tag
    (0xE0020, 0xE007F), // Emoji Tag characters (subdivision flags)
    (0xE0100, 0xE01EF), // Variation Selectors Supplement
];

/// Sorted inclusive ranges of East Asian Wide/Fullwidth (`W`/`F`) and default-emoji-presentation
/// (`Emoji_Presentation=Yes`) double-width Unicode 16/17 codepoints.
const WIDE_RANGES: &[(u32, u32)] = &[
    (0x1100, 0x115F), // Hangul Jamo init (L)
    (0x231A, 0x231B), // ⌚⌛ Watch, Hourglass
    (0x2329, 0x232A), // 〈〉 Angle brackets
    (0x23E9, 0x23EC), // ⏩..⏬ Media double triangles
    (0x23F0, 0x23F0), // ⏰ Alarm clock
    (0x23F3, 0x23F3), // ⏳ Hourglass not done
    (0x25FD, 0x25FE), // ◽◾ Medium small squares
    (0x2614, 0x2615), // ☔☕ Umbrella, Hot beverage
    (0x2648, 0x2653), // ♈..♓ Zodiac
    (0x267F, 0x267F), // ♿ Wheelchair
    (0x2693, 0x2693), // ⚓ Anchor
    (0x26A1, 0x26A1), // ⚡ High voltage
    (0x26AA, 0x26AB), // ⚪⚫ Medium circles
    (0x26BD, 0x26BE), // ⚽⚾ Sports balls
    (0x26C4, 0x26C5), // ⛄⛅ Snowman, Sun behind cloud
    (0x26CE, 0x26CE), // ⛎ Ophiuchus
    (0x26D4, 0x26D4), // ⛔ No entry
    (0x26EA, 0x26EA), // ⛪ Church
    (0x26F2, 0x26F3), // ⛲⛳ Fountain, Flag in hole
    (0x26F5, 0x26F5), // ⛵ Sailboat
    (0x26FA, 0x26FA), // ⛺ Tent
    (0x26FD, 0x26FD), // ⛽ Fuel pump
    (0x2705, 0x2705), // ✅ Check mark button
    (0x270A, 0x270B), // ✊✋ Raised fist/hand
    (0x2728, 0x2728), // ✨ Sparkles
    (0x274C, 0x274C), // ❌ Cross mark
    (0x274E, 0x274E), // ❎ Cross mark button
    (0x2753, 0x2755), // ❓..❕ Question/exclamation ornaments
    (0x2757, 0x2757), // ❗ Exclamation mark
    (0x2795, 0x2797), // ➕..➗ Heavy math operators
    (0x27B0, 0x27B0), // ➰ Curly loop
    (0x27BF, 0x27BF), // ➿ Double curly loop
    (0x2B1B, 0x2B1C), // ⬛⬜ Large squares
    (0x2B50, 0x2B50), // ⭐ Star
    (0x2B55, 0x2B55), // ⭕ Hollow red circle
    (0x2E80, 0x2E99), // CJK Radicals Supplement
    (0x2E9B, 0x2EF3),
    (0x2F00, 0x2FD5), // Kangxi Radicals
    (0x2FF0, 0x3029), // Ideographic Description & CJK Symbols
    (0x302E, 0x303E), // CJK Symbols (excluding combining tone marks 302A..302D)
    (0x3041, 0x3096), // Hiragana
    (0x309B, 0x30FF), // Katakana (excluding combining 3099..309A)
    (0x3105, 0x312F), // Bopomofo
    (0x3131, 0x318E), // Hangul Compatibility Jamo
    (0x3190, 0x31E5), // Kanbun..CJK Strokes
    (0x31EF, 0x321E), // Enclosed CJK Letters
    (0x3220, 0x3247),
    (0x3250, 0x4DBF), // CJK Compat + Extension A
    (0x4E00, 0xA48C), // CJK Unified Ideographs + Yi Syllables
    (0xA490, 0xA4C6), // Yi Radicals
    (0xA960, 0xA97C), // Hangul Jamo Extended-A
    (0xAC00, 0xD7A3), // Hangul Syllables
    (0xF900, 0xFAFF), // CJK Compatibility Ideographs
    (0xFE10, 0xFE19), // Vertical forms
    (0xFE30, 0xFE52), // CJK Compatibility Forms
    (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B),
    (0xFF01, 0xFF60),   // Fullwidth Forms
    (0xFFE0, 0xFFE6),   // Fullwidth Symbols
    (0x16FE0, 0x16FE4), // Ideographic Symbols and Punctuation
    (0x16FF0, 0x16FF1),
    (0x17000, 0x187F7), // Tangut
    (0x18800, 0x18CD5), // Tangut Components & Khitan Small Script
    (0x18CFF, 0x18D08),
    (0x1AFF0, 0x1B167), // Kana Extended-B / Supplement / Small Kana
    (0x1B170, 0x1B2FB), // Nushu
    (0x1F004, 0x1F004), // 🀄 Mahjong Tile Red Dragon
    (0x1F0CF, 0x1F0CF), // 🃏 Playing Card Black Joker
    (0x1F18E, 0x1F18E), // 🆎
    (0x1F191, 0x1F19A), // 🆑..🆚
    (0x1F1E6, 0x1F1FF), // Regional Indicator Symbols (flags)
    (0x1F200, 0x1F202), // Squared Kana
    (0x1F210, 0x1F23B), // Enclosed Ideographic Supplement
    (0x1F240, 0x1F248),
    (0x1F250, 0x1F251),
    (0x1F260, 0x1F265),
    (0x1F300, 0x1F320), // Misc Symbols & Pictographs (Emoji_Presentation=Yes)
    (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C),
    (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA),
    (0x1F3CF, 0x1F3D3),
    (0x1F3E0, 0x1F3F0),
    (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F3FA),
    (0x1F400, 0x1F43E),
    (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC),
    (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F57A, 0x1F57A),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F), // Emoticons
    (0x1F680, 0x1F6C5), // Transport & Map
    (0x1F6CC, 0x1F6CC),
    (0x1F6D0, 0x1F6D2),
    (0x1F6D5, 0x1F6D7),
    (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC),
    (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB), // Geometric Shapes Extended (colored circles/squares)
    (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A), // Supplemental Symbols & Pictographs
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FAFF), // Symbols & Pictographs Extended-A (Unicode 13..16)
    (0x20000, 0x2FFFD), // CJK Unified Extensions B..F
    (0x30000, 0x3FFFD), // CJK Unified Extensions G..I
];

/// Sorted inclusive BMP ranges with Unicode `East_Asian_Width=Ambiguous` (`A`) property
/// (used when `ambiguous_width_is_wide` is enabled for CJK terminals).
const AMBIGUOUS_RANGES: &[(u32, u32)] = &[
    (0x00A1, 0x00A1), // ¡
    (0x00A4, 0x00A4), // ¤
    (0x00A7, 0x00A8), // § ¨
    (0x00AA, 0x00AA), // ª
    (0x00AE, 0x00AE), // ®
    (0x00B0, 0x00B4), // ° ± ² ³ ´
    (0x00B6, 0x00BA), // ¶..º
    (0x00BC, 0x00BF), // ¼..¿
    (0x00C6, 0x00C6), // Æ
    (0x00D0, 0x00D0), // Ð
    (0x00D7, 0x00D8), // × Ø
    (0x00DE, 0x00E1), // Þ..á
    (0x00E6, 0x00E6), // æ
    (0x00E8, 0x00EA), // è..ê
    (0x00EC, 0x00ED), // ì..í
    (0x00F0, 0x00F0), // ð
    (0x00F2, 0x00F3), // ò..ó
    (0x00F7, 0x00FA), // ÷..ú
    (0x00FC, 0x00FC), // ü
    (0x00FE, 0x00FE), // þ
    (0x0391, 0x03A1), // Greek uppercase Α..Ρ
    (0x03A3, 0x03A9), // Σ..Ω
    (0x03B1, 0x03C1), // Greek lowercase α..ρ
    (0x03C3, 0x03C9), // σ..ω
    (0x0401, 0x0401), // Cyrillic Ё
    (0x0410, 0x044F), // Cyrillic А..я
    (0x0451, 0x0451), // Cyrillic ё
    (0x2010, 0x2010), // ‐
    (0x2013, 0x2016), // –..‖
    (0x2018, 0x2019), // ‘ ’
    (0x201C, 0x201D), // “ ”
    (0x2020, 0x2022), // † ‡ •
    (0x2024, 0x2027), // ․..‧
    (0x2030, 0x2030), // ‰
    (0x2032, 0x2033), // ′ ″
    (0x2035, 0x2035), // ‵
    (0x203B, 0x203B), // ※
    (0x203E, 0x203E), // ‾
    (0x2103, 0x2103), // ℃
    (0x2105, 0x2105), // ℅
    (0x2109, 0x2109), // ℉
    (0x2116, 0x2116), // №
    (0x2121, 0x2122), // ℡ ™
    (0x2160, 0x216B), // Roman numerals Ⅰ..Ⅻ
    (0x2170, 0x2179), // ⅰ..ⅹ
    (0x2190, 0x2199), // Arrows ←..↙
    (0x2200, 0x22FF), // Mathematical Operators
    (0x2460, 0x24E9), // Enclosed Alphanumerics
    (0x2500, 0x257F), // Box Drawing
    (0x2580, 0x259F), // Block Elements
    (0x25A0, 0x25FF), // Geometric Shapes
    (0x2605, 0x2606), // ★ ☆
    (0x2609, 0x2609), // ☉
    (0x260E, 0x260F), // ☎ ☏
    (0x2640, 0x2640), // ♀
    (0x2642, 0x2642), // ♂
    (0x2660, 0x266A), // Card suits & music notes
    (0x266C, 0x266D), // ♬ ♭
    (0x266F, 0x266F), // ♯
];

/// Packed 2-bit-per-codepoint O(1) lookup table for all 65,536 BMP scalars (16 KiB total):
/// `0` = zero-width, `1` = narrow, `2` = wide, `3` = East Asian Ambiguous.
static BMP_WIDTH_LUT: OnceLock<Box<[u8; 16_384]>> = OnceLock::new();

#[inline(always)]
fn bmp_width_lut() -> &'static [u8; 16_384] {
    BMP_WIDTH_LUT.get_or_init(|| {
        let mut lut = Box::new([0x55u8; 16_384]); // default all 4 slots per byte to `1` (narrow)
        let mut set = |cp: u32, tag: u8| {
            let idx = (cp >> 2) as usize;
            let shift = (cp & 3) * 2;
            lut[idx] = (lut[idx] & !(0b11 << shift)) | ((tag & 0b11) << shift);
        };
        // Apply lowest-priority first: Ambiguous (3), then Wide (2), then Zero-width (0).
        for &(lo, hi) in AMBIGUOUS_RANGES {
            for cp in lo..=hi.min(0xFFFF) {
                set(cp, 3);
            }
        }
        for &(lo, hi) in WIDE_RANGES {
            if lo > 0xFFFF {
                break;
            }
            for cp in lo..=hi.min(0xFFFF) {
                set(cp, 2);
            }
        }
        for cp in 0x0000u32..0x0020 {
            set(cp, 0);
        }
        for cp in 0x007Fu32..0x00A0 {
            set(cp, 0);
        }
        for &(lo, hi) in ZERO_WIDTH_RANGES {
            if lo > 0xFFFF {
                break;
            }
            for cp in lo..=hi.min(0xFFFF) {
                set(cp, 0);
            }
        }
        for &cp in crate::kitty_placeholder::KITTY_DIACRITICS {
            let v = cp as u32;
            if v <= 0xFFFF {
                set(v, 0);
            }
        }
        lut
    })
}

/// Returns the terminal column width of a Unicode scalar: `0` (combining/control/ZWJ/Jamo V+T),
/// `1` (normal), or `2` (East Asian Wide/Fullwidth & `Emoji_Presentation=Yes`).
#[inline(always)]
pub fn cell_width(ch: char) -> usize {
    cell_width_with_ambiguous(ch, false)
}

/// Like [`cell_width`], optionally treating Unicode `East_Asian_Width=Ambiguous` scalars as
/// double-width (`2` columns) when `ambiguous_wide` is `true`.
#[inline(always)]
pub fn cell_width_with_ambiguous(ch: char, ambiguous_wide: bool) -> usize {
    let v = ch as u32;
    // Ultra-fast ASCII path
    if (0x20..0x7F).contains(&v) {
        return 1;
    }
    if v < 0x20 || (0x7F..0xA0).contains(&v) {
        return 0;
    }
    if v <= 0xFFFF {
        let lut = bmp_width_lut();
        let tag = (lut[(v >> 2) as usize] >> ((v & 3) * 2)) & 0b11;
        return match tag {
            0 => 0,
            2 => 2,
            3 if ambiguous_wide => 2,
            _ => 1,
        };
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
/// ZWJ, Hangul Jamo V/T, emoji Fitzpatrick skin-tone modifier, or emoji tag character.
#[inline(always)]
pub fn is_zero_width(v: u32) -> bool {
    if v >= 0x0300 && crate::kitty_placeholder::is_kitty_diacritic(v) {
        return true;
    }
    in_ranges(v, ZERO_WIDTH_RANGES)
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
            // SMP text-presentation emoji-capable pictographs (e.g. 🌡 🖥 🗑 🗺 🛰)
            | 0x1F321 | 0x1F324..=0x1F32C | 0x1F336 | 0x1F37D | 0x1F396..=0x1F397
            | 0x1F399..=0x1F39B | 0x1F39E..=0x1F39F | 0x1F3CB..=0x1F3CE
            | 0x1F3D4..=0x1F3DF | 0x1F3F3 | 0x1F3F5 | 0x1F3F7
            | 0x1F43F | 0x1F441 | 0x1F4FD | 0x1F549..=0x1F54A
            | 0x1F56F..=0x1F570 | 0x1F573..=0x1F579 | 0x1F587 | 0x1F58A..=0x1F58D
            | 0x1F590 | 0x1F5A5 | 0x1F5A8 | 0x1F5B1..=0x1F5B2 | 0x1F5BC
            | 0x1F5C2..=0x1F5C4 | 0x1F5D1..=0x1F5D3 | 0x1F5DC..=0x1F5DE
            | 0x1F5E1 | 0x1F5E3 | 0x1F5E8 | 0x1F5EF | 0x1F5F3 | 0x1F5FA
            | 0x1F6CB | 0x1F6CD..=0x1F6CF | 0x1F6E0..=0x1F6E5 | 0x1F6E9
            | 0x1F6F0 | 0x1F6F3
    )
}

/// Returns `true` if `ch` is a default-emoji-presentation scalar that supports text
/// presentation narrowing from 2 columns to 1 column when followed by Variation Selector-15
/// (`U+FE0E`) under Mode 2027.
#[inline(always)]
pub fn is_vs15_narrowable(ch: char) -> bool {
    let v = ch as u32;
    matches!(
        v,
        0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F201..=0x1F202
            | 0x1F21A
            | 0x1F22F
            | 0x1F232..=0x1F23A
            | 0x1F250..=0x1F251
            | 0x1F300..=0x1F6FF
            | 0x1F7E0..=0x1FAFF
    )
}

/// Returns `true` if `ch` is an Indic virama / halant (`InCB=Linker`) used in UAX #29 GB9c
/// conjunct clusters (Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam).
#[inline(always)]
pub fn is_indic_linker(ch: char) -> bool {
    matches!(
        ch as u32,
        0x094D | 0x09CD | 0x0A4D | 0x0ACD | 0x0B4D | 0x0BCD | 0x0C4D | 0x0CCD | 0x0D4D
    )
}

/// Returns `true` if `ch` is an Indic consonant (`InCB=Consonant`) for UAX #29 GB9c.
#[inline(always)]
pub fn is_indic_consonant(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0915..=0x0939 | 0x0958..=0x095F // Devanagari
            | 0x0995..=0x09A8 | 0x09AA..=0x09B0 | 0x09B2 | 0x09B6..=0x09B9 // Bengali
            | 0x0A15..=0x0A28 | 0x0A2A..=0x0A30 | 0x0A32..=0x0A33 | 0x0A35..=0x0A36 | 0x0A38..=0x0A39 // Gurmukhi
            | 0x0A95..=0x0AA8 | 0x0AAA..=0x0AB0 | 0x0AB2..=0x0AB3 | 0x0AB5..=0x0AB9 // Gujarati
            | 0x0B15..=0x0B28 | 0x0B2A..=0x0B30 | 0x0B32..=0x0B33 | 0x0B35..=0x0B39 // Oriya
            | 0x0B95 | 0x0B99..=0x0B9A | 0x0B9C | 0x0B9E..=0x0B9F | 0x0BA3..=0x0BA4 | 0x0BA8..=0x0BAA | 0x0BAE..=0x0BB9 // Tamil
            | 0x0C15..=0x0C28 | 0x0C2A..=0x0C39 // Telugu
            | 0x0C95..=0x0CA8 | 0x0CAA..=0x0CB3 | 0x0CB5..=0x0CB9 // Kannada
            | 0x0D15..=0x0D3A // Malayalam
    )
}

/// Returns `true` if `ch` is a Hangul Jamo Leading consonant (`L`, UAX #29 GB6).
#[inline(always)]
pub fn is_hangul_l(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x115F | 0xA960..=0xA97C)
}

/// Returns `true` if `ch` is a Hangul Jamo Vowel (`V`, UAX #29 GB6/GB7).
#[inline(always)]
pub fn is_hangul_v(ch: char) -> bool {
    matches!(ch as u32, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6)
}

/// Returns `true` if `ch` is a Hangul Jamo Trailing consonant (`T`, UAX #29 GB7/GB8).
#[inline(always)]
pub fn is_hangul_t(ch: char) -> bool {
    matches!(ch as u32, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB)
}

/// Returns `true` if `ch` is a precomposed Hangul LV or LVT syllable (`U+AC00..=U+D7A3`).
#[inline(always)]
pub fn is_hangul_lv_or_lvt(ch: char) -> bool {
    matches!(ch as u32, 0xAC00..=0xD7A3)
}

/// Returns `true` if `ch` can join onto a preceding grapheme cluster ending in ZWJ (`U+200D`).
#[inline(always)]
pub fn can_join_after_zwj(ch: char) -> bool {
    let v = ch as u32;
    // Extended pictographics, gender/symbol pictographs, and non-ASCII script joiners
    // (e.g., family/profession emoji sequences, Devanagari/Arabic ZWJ sequences).
    v >= 0x0600 && !ch.is_whitespace() && !ch.is_control()
}

/// UAX #29 Mode 2027 grapheme cluster continuation check for a non-zero-width `next` scalar
/// following an existing cell cluster `prev_cluster`.
///
/// Covers:
/// - **GB11**: Emoji / script ZWJ continuation (`... + U+200D + next`).
/// - **GB12/GB13**: Regional Indicator pairs (`RI` + `RI`, breaking cleanly after every pair).
/// - **GB9c**: Indic conjunct clusters (`Consonant + [Extend|Linker]* + Linker + [Extend]* + Consonant`).
/// - **GB6/GB7/GB8**: Hangul Jamo composition (`L + L`, `L + LV/LVT`).
pub fn should_join_grapheme_cluster(prev_cluster: &str, next: char) -> bool {
    let Some(last) = prev_cluster.chars().next_back() else {
        return false;
    };

    // GB11: ZWJ joiner
    if last == '\u{200D}' && can_join_after_zwj(next) {
        return true;
    }

    // GB12/GB13: pair consecutive Regional Indicators (odd RI count joins, even starts a new flag)
    if is_regional_indicator(next) {
        let mut ri_count = 0usize;
        for c in prev_cluster.chars().rev() {
            if is_regional_indicator(c) {
                ri_count += 1;
            } else {
                break;
            }
        }
        return ri_count % 2 == 1;
    }

    // GB9c: Indic Conjunct Break — join consonant after an Indic linker (virama) preceded by a consonant
    if is_indic_consonant(next) {
        let mut saw_linker = false;
        for c in prev_cluster.chars().rev() {
            if is_indic_linker(c) {
                saw_linker = true;
            } else if is_indic_consonant(c) {
                return saw_linker;
            } else if !is_zero_width(c as u32) {
                break;
            }
        }
    }

    // GB6: Hangul L + (L | LV | LVT)
    is_hangul_l(last) && (is_hangul_l(next) || is_hangul_lv_or_lvt(next))
}

/// Returns `true` if `v` is an East Asian Wide/Fullwidth or default-emoji-presentation
/// (`Emoji_Presentation=Yes`) double-width codepoint.
#[inline(always)]
pub fn is_wide(v: u32) -> bool {
    if v < 0x1100 {
        return false;
    }
    in_ranges(v, WIDE_RANGES)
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

    #[test]
    fn lookup_tables_are_strictly_sorted_and_non_overlapping() {
        for (name, table) in [
            ("ZERO_WIDTH_RANGES", ZERO_WIDTH_RANGES),
            ("WIDE_RANGES", WIDE_RANGES),
        ] {
            for w in table.windows(2) {
                assert!(
                    w[0].0 <= w[0].1,
                    "{name}: inverted range {:X}..={:X}",
                    w[0].0,
                    w[0].1
                );
                assert!(
                    w[0].1 < w[1].0,
                    "{name}: unsorted or overlapping ranges {:X}..={:X} and {:X}..={:X}",
                    w[0].0,
                    w[0].1,
                    w[1].0,
                    w[1].1
                );
            }
            if let Some(&(lo, hi)) = table.last() {
                assert!(lo <= hi);
            }
        }
    }

    #[test]
    fn uax29_grapheme_rules_indic_hangul_vs15_and_vs16() {
        use crate::terminal::Terminal;

        // Hangul Jamo L (width 2) + V (width 0) + T (width 0) => single 2-col syllable
        assert_eq!(cell_width('\u{1100}'), 2);
        assert_eq!(cell_width('\u{1161}'), 0);
        assert_eq!(cell_width('\u{11A8}'), 0);

        // SMP text-presentation pictograph `🖥` (U+1F5A5) is width 1 by default, upgrades with VS16.
        assert_eq!(cell_width('\u{1F5A5}'), 1);

        let mut term = Terminal::new(20, 4, 100);
        // Indic GB9c Devanagari conjunct: क (U+0915) + ् (U+094D) + ष (U+0937) + X
        term.feed_str("\u{0915}\u{094D}\u{0937}X");
        assert_eq!(term.primary_screen.cursor.col, 2);
        let c0 = term.primary_screen.lines[0].cells[0];
        assert_eq!(term.graphemes.get(c0.codepoint), "\u{0915}\u{094D}\u{0937}");
        assert_eq!(term.primary_screen.lines[0].cells[1].codepoint, 'X' as u32);

        // VS15 narrows ⚡ (U+26A1) from 2 columns to 1 column under Mode 2027.
        term.feed_str("\r\n\u{26A1}\u{FE0E}A");
        assert_eq!(term.primary_screen.cursor.col, 2);
        assert!(!term.primary_screen.lines[1].cells[0].is_wide());
        assert_eq!(term.primary_screen.lines[1].cells[1].codepoint, 'A' as u32);

        // VS16 upgrades 🖥 (U+1F5A5) from 1 column to 2 columns under Mode 2027.
        term.feed_str("\r\n\u{1F5A5}\u{FE0F}B");
        assert_eq!(term.primary_screen.cursor.col, 3);
        assert!(term.primary_screen.lines[2].cells[0].is_wide());
        assert!(term.primary_screen.lines[2].cells[1].is_wide_spacer());
        assert_eq!(term.primary_screen.lines[2].cells[2].codepoint, 'B' as u32);

        // Two consecutive flags (🇺🇸🇯🇵) pair cleanly into two 2-column clusters.
        term.feed_str("\r\n\u{1F1FA}\u{1F1F8}\u{1F1EF}\u{1F1F5}!");
        assert_eq!(term.primary_screen.cursor.col, 5);
        assert_eq!(
            term.graphemes
                .get(term.primary_screen.lines[3].cells[0].codepoint),
            "\u{1F1FA}\u{1F1F8}"
        );
        assert_eq!(
            term.graphemes
                .get(term.primary_screen.lines[3].cells[2].codepoint),
            "\u{1F1EF}\u{1F1F5}"
        );
        assert_eq!(term.primary_screen.lines[3].cells[4].codepoint, '!' as u32);
    }

    #[test]
    fn bmp_lut_matches_binary_search_tables_exhaustively_and_supports_ambiguous_width() {
        for v in 0u32..=0xFFFF {
            let Some(ch) = char::from_u32(v) else {
                continue;
            };
            let expected = if (0x20..0x7F).contains(&v) {
                1
            } else if v < 0x20 || (0x7F..0xA0).contains(&v) || is_zero_width(v) {
                0
            } else if is_wide(v) {
                2
            } else {
                1
            };
            assert_eq!(cell_width(ch), expected, "LUT mismatch at U+{v:04X}");
        }

        // East Asian Ambiguous characters expand from 1 to 2 columns when enabled.
        assert_eq!(cell_width_with_ambiguous('α', false), 1);
        assert_eq!(cell_width_with_ambiguous('α', true), 2);
        assert_eq!(cell_width_with_ambiguous('─', false), 1);
        assert_eq!(cell_width_with_ambiguous('─', true), 2);
        assert_eq!(cell_width_with_ambiguous('A', true), 1);
    }
}
