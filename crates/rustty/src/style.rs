//! Terminal color representation, SGR style attributes, interned `StyleTable`, and 256-color palette.

use crate::flags::define_flags;
use crate::hash::FxHashMap;

/// 24-bit RGB color tuple.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl TerminalRgb {
    #[inline(always)]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    #[inline(always)]
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
        }
    }

    #[inline(always)]
    pub const fn to_hex(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Parses a CSS-style hex color string (`"#1E2128"` or `"1E2128"`).
    pub fn from_hex_str(s: &str) -> Option<Self> {
        let trimmed = s.strip_prefix('#').unwrap_or(s);
        if trimmed.len() != 6 {
            return None;
        }
        let val = u32::from_str_radix(trimmed, 16).ok()?;
        Some(Self::from_hex(val))
    }

    /// Lowercase `#rrggbb` hex representation.
    pub fn to_hex_string(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Dim a color to ~2/3 brightness (SGR 2 faint).
    #[inline(always)]
    pub const fn dim(self) -> Self {
        Self {
            r: ((self.r as u16 * 2) / 3) as u8,
            g: ((self.g as u16 * 2) / 3) as u8,
            b: ((self.b as u16 * 2) / 3) as u8,
        }
    }

    /// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    pub fn relative_luminance(self) -> f64 {
        fn linearize(c: u8) -> f64 {
            let s = f64::from(c) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearize(self.r) + 0.7152 * linearize(self.g) + 0.0722 * linearize(self.b)
    }

    /// WCAG 2.1 contrast ratio between `self` and `other` in `[1.0, 21.0]`.
    pub fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Adjusts foreground color `self` toward white or black (whichever yields higher contrast
    /// against `bg`) until its WCAG 2.1 contrast ratio reaches at least `min_ratio` (clamped to
    /// `[1.0, 21.0]`). Returns `self` unchanged if it already meets `min_ratio`.
    pub fn ensure_contrast(self, bg: Self, min_ratio: f64) -> Self {
        if min_ratio <= 1.0 || self.contrast_ratio(bg) >= min_ratio {
            return self;
        }
        let target_ratio = min_ratio.min(21.0);
        let white = Self::new(255, 255, 255);
        let black = Self::new(0, 0, 0);
        let target = if white.contrast_ratio(bg) >= black.contrast_ratio(bg) {
            white
        } else {
            black
        };
        if target.contrast_ratio(bg) < target_ratio {
            return target;
        }

        let lerp = |t: f64| -> Self {
            let blend = |a: u8, b: u8| -> u8 {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Self::new(
                blend(self.r, target.r),
                blend(self.g, target.g),
                blend(self.b, target.b),
            )
        };

        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..10 {
            let mid = (lo + hi) * 0.5;
            if lerp(mid).contrast_ratio(bg) >= target_ratio {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        lerp(hi)
    }
}

/// Terminal color supporting default theme color, 256-color palette index, or 24-bit TrueColor RGB.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalColor {
    #[default]
    Default,
    Palette(u8),
    Rgb(u8, u8, u8),
}

/// Modern Ghostty / Kitty underline styles (`SGR 4:0` through `4:5`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UnderlineStyle {
    #[default]
    None = 0,
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
}

impl UnderlineStyle {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Single),
            2 => Some(Self::Double),
            3 => Some(Self::Curly),
            4 => Some(Self::Dotted),
            5 => Some(Self::Dashed),
            _ => None,
        }
    }
}

define_flags! {
    /// Bitmask of visual text attributes for a terminal cell.
    pub struct StyleFlags(u16) {
        const BOLD = 1 << 0;
        const FAINT = 1 << 1;
        const ITALIC = 1 << 2;
        const BLINK = 1 << 3;
        const INVERSE = 1 << 4;
        const INVISIBLE = 1 << 5;
        const STRIKETHROUGH = 1 << 6;
        const OVERLINE = 1 << 7;
    }
}

/// Complete rendering style for a cell, interned in [`StyleTable`] so cells store only a 32-bit `style_id`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellStyle {
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub underline_color: TerminalColor,
    pub underline_style: UnderlineStyle,
    pub flags: StyleFlags,
}

impl CellStyle {
    pub const DEFAULT: Self = Self {
        foreground: TerminalColor::Default,
        background: TerminalColor::Default,
        underline_color: TerminalColor::Default,
        underline_style: UnderlineStyle::None,
        flags: StyleFlags::EMPTY,
    };
}

/// Interned style table deduplicating [`CellStyle`] values into compact `u32` IDs (`0` = default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleTable {
    styles: Vec<CellStyle>,
    index_map: FxHashMap<CellStyle, u32>,
}

impl Default for StyleTable {
    fn default() -> Self {
        Self::new()
    }
}

impl StyleTable {
    pub fn new() -> Self {
        let mut index_map = FxHashMap::default();
        index_map.insert(CellStyle::DEFAULT, 0);
        Self {
            styles: vec![CellStyle::DEFAULT],
            index_map,
        }
    }

    pub fn len(&self) -> usize {
        self.styles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// Read-only lookup for an already-interned [`CellStyle`], avoiding `CowTable` cloning when
    /// a style is already present.
    #[inline(always)]
    pub fn lookup(&self, style: CellStyle) -> Option<u32> {
        if style == CellStyle::DEFAULT {
            return Some(0);
        }
        self.index_map.get(&style).copied()
    }

    #[inline(always)]
    pub fn intern(&mut self, style: CellStyle) -> u32 {
        if style == CellStyle::DEFAULT {
            return 0;
        }
        if let Some(&existing) = self.index_map.get(&style) {
            return existing;
        }
        let id = self.styles.len() as u32;
        self.styles.push(style);
        self.index_map.insert(style, id);
        id
    }

    #[inline(always)]
    pub fn get(&self, id: u32) -> CellStyle {
        self.styles
            .get(id as usize)
            .copied()
            .unwrap_or(CellStyle::DEFAULT)
    }
}

/// Standard 256-color xterm palette + theme defaults (mutable via OSC 4 / 10 / 11 / 12).
///
/// Tracks per-index dynamic overrides (`overrides[idx]`) set by running programs via OSC 4,
/// and dynamic fg/bg overrides via OSC 10/11, so host editors with live theme switching can
/// supply fresh theme colors while still honoring program-installed OSC 4/10/11 overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorPalette {
    pub default_foreground: TerminalRgb,
    pub default_background: TerminalRgb,
    pub cursor_color: TerminalRgb,
    pub colors: [TerminalRgb; 256],
    /// Non-`None` for palette slots explicitly overridden via OSC 4.
    pub overrides: [Option<TerminalRgb>; 256],
    pub fg_override: Option<TerminalRgb>,
    pub bg_override: Option<TerminalRgb>,
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self::new(
            TerminalRgb::from_hex(0xECEFF4),
            TerminalRgb::from_hex(0x1E2128),
            TerminalRgb::from_hex(0x88C0D0),
            None,
        )
    }
}

impl ColorPalette {
    pub fn new(
        default_foreground: TerminalRgb,
        default_background: TerminalRgb,
        cursor_color: TerminalRgb,
        ansi16: Option<[TerminalRgb; 16]>,
    ) -> Self {
        let mut colors = Self::default_256_palette();
        if let Some(a16) = ansi16 {
            colors[..16].copy_from_slice(&a16);
        }
        Self {
            default_foreground,
            default_background,
            cursor_color,
            colors,
            overrides: [None; 256],
            fg_override: None,
            bg_override: None,
        }
    }

    #[inline]
    pub fn resolve(&self, color: TerminalColor, is_foreground: bool) -> TerminalRgb {
        match color {
            TerminalColor::Default => {
                if is_foreground {
                    self.fg_override.unwrap_or(self.default_foreground)
                } else {
                    self.bg_override.unwrap_or(self.default_background)
                }
            }
            TerminalColor::Palette(idx) => {
                self.overrides[idx as usize].unwrap_or(self.colors[idx as usize])
            }
            TerminalColor::Rgb(r, g, b) => TerminalRgb::new(r, g, b),
        }
    }

    /// Resolve a color against external host-theme defaults (`dfg`, `dbg`, `sys` 0..15)
    /// while still giving priority to program-installed OSC 4 / 10 / 11 overrides.
    #[inline]
    pub fn resolve_with_host_theme(
        &self,
        color: TerminalColor,
        is_foreground: bool,
        sys: &[TerminalRgb; 16],
        dfg: TerminalRgb,
        dbg: TerminalRgb,
    ) -> TerminalRgb {
        match color {
            TerminalColor::Default => {
                if is_foreground {
                    self.fg_override.unwrap_or(dfg)
                } else {
                    self.bg_override.unwrap_or(dbg)
                }
            }
            TerminalColor::Palette(idx) => {
                if let Some(over) = self.overrides[idx as usize] {
                    return over;
                }
                if (idx as usize) < 16 {
                    sys[idx as usize]
                } else {
                    self.colors[idx as usize]
                }
            }
            TerminalColor::Rgb(r, g, b) => TerminalRgb::new(r, g, b),
        }
    }

    pub fn set_override(&mut self, idx: usize, rgb: TerminalRgb) {
        if idx < 256 {
            self.colors[idx] = rgb;
            self.overrides[idx] = Some(rgb);
        }
    }

    pub fn reset_override(&mut self, idx: usize, base: &[TerminalRgb; 256]) {
        if idx < 256 {
            self.colors[idx] = base[idx];
            self.overrides[idx] = None;
        }
    }

    pub fn reset_all_overrides(&mut self, base: &[TerminalRgb; 256]) {
        self.colors = *base;
        self.overrides = [None; 256];
    }

    pub fn default_256_palette() -> [TerminalRgb; 256] {
        let mut pal = [TerminalRgb::new(0, 0, 0); 256];

        // 0..15: Modern dark ANSI palette
        const ANSI16: [u32; 16] = [
            0x282C34, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xABB2BF,
            0x5C6370, 0xF07178, 0xC3E88D, 0xFFCB6B, 0x82AAFF, 0xC792EA, 0x89DDFF, 0xFFFFFF,
        ];
        for (i, &hex) in ANSI16.iter().enumerate() {
            pal[i] = TerminalRgb::from_hex(hex);
        }

        // 16..231: 6x6x6 RGB color cube
        const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let mut idx = 16;
        for &r in &STEPS {
            for &g in &STEPS {
                for &b in &STEPS {
                    pal[idx] = TerminalRgb::new(r, g, b);
                    idx += 1;
                }
            }
        }

        // 232..255: 24-step grayscale ramp
        for i in 0..24 {
            let v = (8 + i * 10) as u8;
            pal[232 + i] = TerminalRgb::new(v, v, v);
        }

        pal
    }
}
