//! Kitty Text Sizing Protocol (`OSC 66 ; <meta> ; <text> ST`) parser and scaled-run table.
//!
//! Supports scaling text across `s × (w * s)` terminal grid cells (`s=1..=7`, `w=0..=7`),
//! fractional numerator/denominator scaling (`n=`, `d=`), and vertical/horizontal alignment
//! (`v=0|1|2`, `h=0|1|2`) while keeping [`Cell`](crate::Cell) tightly packed at 12 bytes.

/// Maximum UTF-8 bytes accepted in a single `OSC 66` scaled text payload.
pub const MAX_OSC66_TEXT_BYTES: usize = 256;

/// Parsed metadata parameters for a Kitty `OSC 66 ; <meta> ; <text> ST` sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Osc66Params {
    /// Integer cell height/width multiplier (`s=1..=7`, default `1`).
    pub scale: u8,
    /// Optional explicit single-scale cell width (`w=0..=7`; `0` = auto from Unicode width).
    pub width: u8,
    /// Optional fractional scale numerator (`n=0..=15`; `0` = non-fractional).
    pub frac_num: u8,
    /// Optional fractional scale denominator (`d=0..=15`; must be `> n` when both non-zero).
    pub frac_den: u8,
    /// Vertical alignment inside scaled box (`0` = top, `1` = bottom, `2` = center).
    pub v_align: u8,
    /// Horizontal alignment inside scaled box (`0` = left, `1` = right, `2` = center).
    pub h_align: u8,
}

impl Default for Osc66Params {
    fn default() -> Self {
        Self {
            scale: 1,
            width: 0,
            frac_num: 0,
            frac_den: 0,
            v_align: 0,
            h_align: 0,
        }
    }
}

impl Osc66Params {
    /// Parses colon-separated `k=v` metadata from an `OSC 66` sequence.
    /// Returns `None` if any parameter violates Kitty protocol bounds.
    pub fn parse(meta: &str) -> Option<Self> {
        let mut out = Self::default();
        if !meta.is_empty() {
            for pair in meta.split(':') {
                let Some((k, v)) = pair.split_once('=') else {
                    continue;
                };
                match k {
                    "s" => {
                        let s = v.parse::<u8>().ok()?;
                        if !(1..=7).contains(&s) {
                            return None;
                        }
                        out.scale = s;
                    }
                    "w" => {
                        let w = v.parse::<u8>().ok()?;
                        if w > 7 {
                            return None;
                        }
                        out.width = w;
                    }
                    "n" => {
                        let n = v.parse::<u8>().ok()?;
                        if n > 15 {
                            return None;
                        }
                        out.frac_num = n;
                    }
                    "d" => {
                        let d = v.parse::<u8>().ok()?;
                        if d > 15 {
                            return None;
                        }
                        out.frac_den = d;
                    }
                    "v" => {
                        let va = v.parse::<u8>().ok()?;
                        if va > 2 {
                            return None;
                        }
                        out.v_align = va;
                    }
                    "h" => {
                        let ha = v.parse::<u8>().ok()?;
                        if ha > 2 {
                            return None;
                        }
                        out.h_align = ha;
                    }
                    _ => {}
                }
            }
        }
        // Per Kitty spec: when fractional scaling is active (`n > 0` and `d > 0`), `n` must be `< d`.
        if out.frac_num > 0 && out.frac_den > 0 && out.frac_num >= out.frac_den {
            return None;
        }
        Some(out)
    }

    /// Effective font-size multiplier combining integer `scale` and optional fraction `n / d`.
    #[inline]
    pub fn font_scale(self) -> f32 {
        let base = f32::from(self.scale.max(1));
        if self.frac_num > 0 && self.frac_den > self.frac_num {
            base * (f32::from(self.frac_num) / f32::from(self.frac_den))
        } else {
            base
        }
    }
}

/// Stored metadata & UTF-8 text for a scaled `OSC 66` text block anchored at a `SCALED_LEAD` cell.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScaledTextRun {
    pub text: String,
    pub scale: u8,
    pub span_cols: u16,
    pub span_rows: u16,
    pub frac_num: u8,
    pub frac_den: u8,
    pub v_align: u8,
    pub h_align: u8,
}

impl ScaledTextRun {
    /// Effective font-size multiplier for rendering this scaled text run.
    #[inline]
    pub fn font_scale(&self) -> f32 {
        let base = f32::from(self.scale.max(1));
        if self.frac_num > 0 && self.frac_den > self.frac_num {
            base * (f32::from(self.frac_num) / f32::from(self.frac_den))
        } else {
            base
        }
    }
}

/// Side table storing `OSC 66` scaled text runs (`0` = empty sentinel) so `Cell` stays 12 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaledTextTable {
    entries: Vec<ScaledTextRun>,
}

impl Default for ScaledTextTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ScaledTextTable {
    pub fn new() -> Self {
        Self {
            entries: vec![ScaledTextRun::default()],
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.len() <= 1
    }

    pub fn store(&mut self, run: ScaledTextRun) -> u32 {
        let id = self.entries.len() as u32;
        self.entries.push(run);
        id
    }

    #[inline(always)]
    pub fn get(&self, id: u32) -> Option<&ScaledTextRun> {
        let idx = id as usize;
        if idx > 0 { self.entries.get(idx) } else { None }
    }
}
