//! DEC Sixel Graphics (`DCS P1 ; P2 ; P3 q <sixel-data> ST`) decoder.
//!
//! Supports:
//! - Raster attributes (`" Pan ; Pad ; Ph ; Pv`)
//! - Color register selection (`# Pc`) and RGB% / DEC HLS definitions (`# Pc ; Pu ; Px ; Py ; Pz`)
//! - Run-length encoding (`! Pn <sixel>`)
//! - Graphics carriage return (`$`) and graphics newline (`-`)
//! - Transparent (`P2 = 1`) vs. opaque background fill (`P2 = 0 | 2`)
//! - Shared vs. private color register palettes (DECSET `1070`)
//! - Strict dimension & pixel caps (`4096 × 4096`) to prevent OOM on untrusted input.

use crate::style::TerminalRgb;

/// Maximum decoded Sixel canvas width in pixels.
pub const MAX_SIXEL_WIDTH: usize = 4096;
/// Maximum decoded Sixel canvas height in pixels.
pub const MAX_SIXEL_HEIGHT: usize = 4096;
/// Number of Sixel color registers exposed via `XTSMGRAPHICS`.
pub const SIXEL_COLOR_REGISTERS: usize = 1024;

/// Decoded RGBA8888 Sixel image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSixel {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Persistent Sixel color register table (used when DECSET `1070` private color registers is off).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SixelPalette {
    registers: Vec<TerminalRgb>,
}

impl Default for SixelPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl SixelPalette {
    pub fn new() -> Self {
        let mut registers = vec![TerminalRgb::new(0, 0, 0); SIXEL_COLOR_REGISTERS];
        // Standard VT340 16-color default palette for registers 0..16.
        const VT340_DEFAULT: [(u8, u8, u8); 16] = [
            (0, 0, 0),       // 0: black
            (51, 51, 204),   // 1: blue
            (204, 33, 33),   // 2: red
            (51, 204, 51),   // 3: green
            (204, 51, 204),  // 4: magenta
            (51, 204, 204),  // 5: cyan
            (204, 204, 51),  // 6: yellow
            (135, 135, 135), // 7: gray 50%
            (66, 66, 66),    // 8: gray 25%
            (84, 84, 153),   // 9: light blue
            (153, 66, 66),   // 10: light red
            (84, 153, 84),   // 11: light green
            (153, 84, 153),  // 12: light magenta
            (84, 153, 153),  // 13: light cyan
            (153, 153, 84),  // 14: light yellow
            (204, 204, 204), // 15: gray 75%
        ];
        for (i, &(r, g, b)) in VT340_DEFAULT.iter().enumerate() {
            registers[i] = TerminalRgb::new(r, g, b);
        }
        Self { registers }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> TerminalRgb {
        self.registers[idx % self.registers.len()]
    }

    #[inline]
    pub fn set(&mut self, idx: usize, color: TerminalRgb) {
        let len = self.registers.len();
        self.registers[idx % len] = color;
    }
}

/// Decodes a Sixel DCS payload into an RGBA32 bitmap.
///
/// - `transparent`: when `true` (`P2 = 1`), unset pixels remain transparent `(0, 0, 0, 0)`;
///   when `false`, unset pixels are filled with `bg_color`.
/// - `palette`: mutable palette used during decoding (callers pass a fresh `SixelPalette::new()`
///   when DECSET `1070` private registers are enabled, or a persistent terminal palette when off).
pub fn decode_sixel(
    payload: &[u8],
    transparent: bool,
    bg_color: TerminalRgb,
    palette: &mut SixelPalette,
) -> Option<DecodedSixel> {
    if payload.is_empty() {
        return None;
    }

    // Store pixels row-by-row in `rows: Vec<Vec<[u8; 4]>>` so growth is strictly proportional
    // to actual drawn rows/columns rather than eagerly allocating `4096 × 4096`.
    let bg_pixel = if transparent {
        [0, 0, 0, 0]
    } else {
        [bg_color.r, bg_color.g, bg_color.b, 255]
    };

    let mut rows: Vec<Vec<[u8; 4]>> = Vec::new();
    let mut raster_w: usize = 0;
    let mut raster_h: usize = 0;
    let mut max_x: usize = 0;
    let mut max_y: usize = 0;

    let mut x: usize = 0;
    let mut y: usize = 0;
    let mut active_color_idx: usize = 0;

    let len = payload.len();
    let mut i = 0;
    while i < len {
        let b = payload[i];
        match b {
            // Raster attributes: `" Pan ; Pad ; Ph ; Pv`
            b'"' => {
                i += 1;
                let params = parse_sixel_params(payload, &mut i);
                if params.len() >= 4 {
                    raster_w = params[2].min(MAX_SIXEL_WIDTH);
                    raster_h = params[3].min(MAX_SIXEL_HEIGHT);
                }
            }
            // Color introducer: `# Pc` or `# Pc ; Pu ; Px ; Py ; Pz`
            b'#' => {
                i += 1;
                let params = parse_sixel_params(payload, &mut i);
                if let Some(&pc) = params.first() {
                    active_color_idx = pc % SIXEL_COLOR_REGISTERS;
                    if params.len() >= 5 {
                        let pu = params[1];
                        let px = params[2];
                        let py = params[3];
                        let pz = params[4];
                        let color = match pu {
                            1 => hls_to_rgb(px, py, pz),
                            2 => TerminalRgb::new(pct_to_u8(px), pct_to_u8(py), pct_to_u8(pz)),
                            _ => palette.get(active_color_idx),
                        };
                        palette.set(active_color_idx, color);
                    }
                }
            }
            // Graphics Repeat Introducer: `! Pn <sixel-char>`
            b'!' => {
                i += 1;
                let count = parse_decimal(payload, &mut i).max(1);
                if i < len && (0x3F..=0x7E).contains(&payload[i]) {
                    let bits = payload[i] - 0x3F;
                    i += 1;
                    let color = palette.get(active_color_idx);
                    draw_sixel_run(
                        &mut rows,
                        &mut x,
                        y,
                        bits,
                        count,
                        [color.r, color.g, color.b, 255],
                        bg_pixel,
                        &mut max_x,
                        &mut max_y,
                    );
                }
            }
            // Graphics Carriage Return (`$`): return to left margin of current 6-row band.
            b'$' => {
                x = 0;
                i += 1;
            }
            // Graphics New Line (`-`): advance down one 6-pixel band and reset `x = 0`.
            b'-' => {
                x = 0;
                y = y.saturating_add(6).min(MAX_SIXEL_HEIGHT);
                i += 1;
            }
            // Sixel data byte (`0x3F..=0x7E`, 6 vertical bits).
            0x3F..=0x7E => {
                let bits = b - 0x3F;
                i += 1;
                let color = palette.get(active_color_idx);
                draw_sixel_run(
                    &mut rows,
                    &mut x,
                    y,
                    bits,
                    1,
                    [color.r, color.g, color.b, 255],
                    bg_pixel,
                    &mut max_x,
                    &mut max_y,
                );
            }
            _ => {
                i += 1;
            }
        }
    }

    let width = max_x.max(raster_w).min(MAX_SIXEL_WIDTH);
    let height = max_y.max(raster_h).min(MAX_SIXEL_HEIGHT);
    if width == 0 || height == 0 {
        return None;
    }

    let mut rgba = Vec::with_capacity(width.saturating_mul(height).saturating_mul(4));
    for row_idx in 0..height {
        if let Some(src_row) = rows.get(row_idx) {
            let copy_w = src_row.len().min(width);
            for px in &src_row[..copy_w] {
                rgba.extend_from_slice(px);
            }
            for _ in copy_w..width {
                rgba.extend_from_slice(&bg_pixel);
            }
        } else {
            for _ in 0..width {
                rgba.extend_from_slice(&bg_pixel);
            }
        }
    }

    Some(DecodedSixel {
        width,
        height,
        rgba,
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_sixel_run(
    rows: &mut Vec<Vec<[u8; 4]>>,
    x: &mut usize,
    y: usize,
    bits: u8,
    repeat: usize,
    fg: [u8; 4],
    bg: [u8; 4],
    max_x: &mut usize,
    max_y: &mut usize,
) {
    if *x >= MAX_SIXEL_WIDTH || y >= MAX_SIXEL_HEIGHT {
        return;
    }
    let count = repeat.min(MAX_SIXEL_WIDTH - *x);
    if count == 0 {
        return;
    }
    let start_x = *x;
    let end_x = start_x + count;
    *x = end_x;

    // Even a zero-bit sixel advances the horizontal extent (for opaque background width).
    if end_x > *max_x {
        *max_x = end_x;
    }
    let band_bottom = (y + 6).min(MAX_SIXEL_HEIGHT);
    if bits == 0 {
        if band_bottom > *max_y {
            *max_y = band_bottom;
        }
        return;
    }

    for bit in 0..6 {
        if (bits & (1 << bit)) == 0 {
            continue;
        }
        let py = y + bit;
        if py >= MAX_SIXEL_HEIGHT {
            break;
        }
        if py + 1 > *max_y {
            *max_y = py + 1;
        }
        if rows.len() <= py {
            rows.resize_with(py + 1, Vec::new);
        }
        let row = &mut rows[py];
        if row.len() < end_x {
            row.resize(end_x, bg);
        }
        row[start_x..end_x].fill(fg);
    }
}

fn parse_decimal(payload: &[u8], i: &mut usize) -> usize {
    let mut val: usize = 0;
    while *i < payload.len() && payload[*i].is_ascii_digit() {
        val = val
            .saturating_mul(10)
            .saturating_add((payload[*i] - b'0') as usize)
            .min(65535);
        *i += 1;
    }
    val
}

fn parse_sixel_params(payload: &[u8], i: &mut usize) -> Vec<usize> {
    let mut params = Vec::with_capacity(5);
    loop {
        if *i >= payload.len() {
            break;
        }
        if payload[*i].is_ascii_digit() {
            params.push(parse_decimal(payload, i));
        } else if payload[*i] == b';' {
            if params.is_empty() {
                params.push(0);
            }
            *i += 1;
            continue;
        } else {
            break;
        }
        if *i < payload.len() && payload[*i] == b';' {
            *i += 1;
        } else {
            break;
        }
        if params.len() >= 8 {
            break;
        }
    }
    params
}

#[inline]
fn pct_to_u8(pct: usize) -> u8 {
    ((pct.min(100) * 255 + 50) / 100) as u8
}

/// Converts VT340 DEC HLS (`H: 0..=360` with `0° = blue, 120° = red, 240° = green`,
/// `L: 0..=100`, `S: 0..=100`) to RGB8.
fn hls_to_rgb(h_deg: usize, l_pct: usize, s_pct: usize) -> TerminalRgb {
    let l = (l_pct.min(100) as f32) / 100.0;
    let s = (s_pct.min(100) as f32) / 100.0;
    if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        return TerminalRgb::new(v, v, v);
    }
    // DEC HLS rotates hue by +240° relative to standard HSL (0°=blue, 120°=red, 240°=green).
    let h = ((h_deg + 240) % 360) as f32 / 360.0;
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |mut t: f32| -> u8 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    TerminalRgb::new(
        hue_to_rgb(h + 1.0 / 3.0),
        hue_to_rgb(h),
        hue_to_rgb(h - 1.0 / 3.0),
    )
}
