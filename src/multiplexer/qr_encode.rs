//! Pure-Rust ISO/IEC 18004 QR Code encoder (Byte mode, Error Correction Level M,
//! Versions 1..=20) — replaces the `qrcode` crate.

/// A square QR code matrix of dark (`true`) and light (`false`) modules.
pub(crate) struct QrMatrix {
    size: usize,
    modules: Vec<bool>,
}

impl QrMatrix {
    pub(crate) fn size(&self) -> usize {
        self.size
    }

    pub(crate) fn is_dark(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

/// Per-version EC Level M parameters from ISO/IEC 18004 Table 9 (Versions 1..=20).
/// `(total_codewords, ec_per_block, g1_blocks, g1_data_cw, g2_blocks, g2_data_cw)`
struct VersionM {
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl VersionM {
    const fn total_data(&self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }
}

const VERSIONS_M: [VersionM; 20] = [
    VersionM {
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 16,
        g2_blocks: 0,
        g2_data: 0,
    }, // V1
    VersionM {
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data: 28,
        g2_blocks: 0,
        g2_data: 0,
    }, // V2
    VersionM {
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 44,
        g2_blocks: 0,
        g2_data: 0,
    }, // V3
    VersionM {
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 32,
        g2_blocks: 0,
        g2_data: 0,
    }, // V4
    VersionM {
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 43,
        g2_blocks: 0,
        g2_data: 0,
    }, // V5
    VersionM {
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data: 27,
        g2_blocks: 0,
        g2_data: 0,
    }, // V6
    VersionM {
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data: 31,
        g2_blocks: 0,
        g2_data: 0,
    }, // V7
    VersionM {
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data: 38,
        g2_blocks: 2,
        g2_data: 39,
    }, // V8
    VersionM {
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    }, // V9
    VersionM {
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 43,
        g2_blocks: 1,
        g2_data: 44,
    }, // V10
    VersionM {
        ec_per_block: 30,
        g1_blocks: 1,
        g1_data: 50,
        g2_blocks: 4,
        g2_data: 51,
    }, // V11
    VersionM {
        ec_per_block: 22,
        g1_blocks: 6,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
    }, // V12
    VersionM {
        ec_per_block: 22,
        g1_blocks: 8,
        g1_data: 37,
        g2_blocks: 1,
        g2_data: 38,
    }, // V13
    VersionM {
        ec_per_block: 24,
        g1_blocks: 4,
        g1_data: 40,
        g2_blocks: 5,
        g2_data: 41,
    }, // V14
    VersionM {
        ec_per_block: 24,
        g1_blocks: 5,
        g1_data: 41,
        g2_blocks: 5,
        g2_data: 42,
    }, // V15
    VersionM {
        ec_per_block: 28,
        g1_blocks: 7,
        g1_data: 45,
        g2_blocks: 3,
        g2_data: 46,
    }, // V16
    VersionM {
        ec_per_block: 28,
        g1_blocks: 10,
        g1_data: 46,
        g2_blocks: 1,
        g2_data: 47,
    }, // V17
    VersionM {
        ec_per_block: 26,
        g1_blocks: 9,
        g1_data: 43,
        g2_blocks: 4,
        g2_data: 44,
    }, // V18
    VersionM {
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 44,
        g2_blocks: 11,
        g2_data: 45,
    }, // V19
    VersionM {
        ec_per_block: 26,
        g1_blocks: 3,
        g1_data: 41,
        g2_blocks: 13,
        g2_data: 42,
    }, // V20
];

/// Alignment pattern center coordinates for Versions 1..=20 (ISO/IEC 18004 Annex E).
const ALIGNMENT_CENTERS: [&[usize]; 20] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
    &[6, 30, 54],
    &[6, 32, 58],
    &[6, 34, 62],
    &[6, 26, 46, 66],
    &[6, 26, 48, 70],
    &[6, 26, 50, 74],
    &[6, 30, 54, 78],
    &[6, 30, 56, 82],
    &[6, 30, 58, 86],
    &[6, 34, 62, 90],
];

/// Encode `data` in Byte mode at Error Correction Level M (ISO/IEC 18004).
pub(crate) fn encode_ec_m(data: &[u8]) -> Result<QrMatrix, String> {
    // Pick smallest version 1..=20 whose Byte-mode bit budget fits `data`.
    let (version, spec) = VERSIONS_M
        .iter()
        .enumerate()
        .find(|(idx, s)| {
            let v = idx + 1;
            let count_bits = if v <= 9 { 8 } else { 16 };
            let needed_bits = 4 + count_bits + data.len() * 8;
            needed_bits <= s.total_data() * 8
        })
        .map(|(idx, s)| (idx + 1, s))
        .ok_or_else(|| format!("QR payload too large ({} bytes)", data.len()))?;

    let data_codewords = encode_byte_mode_codewords(data, version, spec.total_data());
    let final_codewords = add_ec_and_interleave(&data_codewords, spec);

    let size = 17 + 4 * version;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    place_function_patterns(version, size, &mut base, &mut is_func);
    place_codewords(&final_codewords, size, &mut base, &is_func);

    // Evaluate all 8 mask patterns and select the lowest-penalty one.
    let mut best_modules = Vec::new();
    let mut best_penalty = u32::MAX;
    for mask in 0..8u8 {
        let mut cand = base.clone();
        apply_mask(mask, size, &mut cand, &is_func);
        place_format_bits(mask, size, &mut cand);
        if version >= 7 {
            place_version_bits(version, size, &mut cand);
        }
        let penalty = compute_penalty(&cand, size);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_modules = cand;
        }
    }

    Ok(QrMatrix {
        size,
        modules: best_modules,
    })
}

fn encode_byte_mode_codewords(data: &[u8], version: usize, total_data_cw: usize) -> Vec<u8> {
    let mut bits = Vec::with_capacity(total_data_cw * 8);
    let push_bits = |bits: &mut Vec<bool>, val: usize, width: usize| {
        for shift in (0..width).rev() {
            bits.push(((val >> shift) & 1) != 0);
        }
    };

    // Mode indicator: Byte = 0100.
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len(), count_bits);
    for &b in data {
        push_bits(&mut bits, b as usize, 8);
    }

    let capacity_bits = total_data_cw * 8;
    // Terminator: up to 4 zero bits.
    let term = (capacity_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    // Pad to byte boundary.
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }

    let mut cw = Vec::with_capacity(total_data_cw);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | (bit as u8);
        }
        cw.push(byte);
    }

    // Pad with alternating 0xEC / 0x11 codewords.
    let mut pad_idx = 0;
    while cw.len() < total_data_cw {
        cw.push(if pad_idx % 2 == 0 { 0xEC } else { 0x11 });
        pad_idx += 1;
    }
    cw
}

// --- GF(256) Reed-Solomon Error Correction (poly x^8 + x^4 + x^3 + x^2 + 1 = 0x11D) ---

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut acc = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            acc ^= x;
        }
        let hi = (x & 0x80) != 0;
        x <<= 1;
        if hi {
            x ^= 0x1D;
        }
        y >>= 1;
    }
    acc
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i] ^= c;
            next[i + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let generator = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(generator[1..].iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn add_ec_and_interleave(data: &[u8], spec: &VersionM) -> Vec<u8> {
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);

    let mut pos = 0;
    for _ in 0..spec.g1_blocks {
        let block = &data[pos..pos + spec.g1_data];
        pos += spec.g1_data;
        ec_blocks.push(rs_remainder(block, spec.ec_per_block));
        data_blocks.push(block);
    }
    for _ in 0..spec.g2_blocks {
        let block = &data[pos..pos + spec.g2_data];
        pos += spec.g2_data;
        ec_blocks.push(rs_remainder(block, spec.ec_per_block));
        data_blocks.push(block);
    }

    let max_data = spec.g1_data.max(spec.g2_data);
    let mut out = Vec::with_capacity(data.len() + ec_blocks.len() * spec.ec_per_block);
    for i in 0..max_data {
        for block in &data_blocks {
            if let Some(&b) = block.get(i) {
                out.push(b);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            out.push(ec[i]);
        }
    }
    out
}

// --- Matrix Placement, Masking & Penalty ------------------------------------

fn set_func(
    size: usize,
    modules: &mut [bool],
    is_func: &mut [bool],
    x: usize,
    y: usize,
    dark: bool,
) {
    let idx = y * size + x;
    modules[idx] = dark;
    is_func[idx] = true;
}

fn place_finder(size: usize, modules: &mut [bool], is_func: &mut [bool], cx: usize, cy: usize) {
    for dy in -4isize..=4 {
        for dx in -4isize..=4 {
            let x = cx as isize + dx;
            let y = cy as isize + dy;
            if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_func(size, modules, is_func, x as usize, y as usize, dark);
            }
        }
    }
}

fn place_alignment(size: usize, modules: &mut [bool], is_func: &mut [bool], cx: usize, cy: usize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            set_func(
                size,
                modules,
                is_func,
                (cx as isize + dx) as usize,
                (cy as isize + dy) as usize,
                dark,
            );
        }
    }
}

fn place_function_patterns(
    version: usize,
    size: usize,
    modules: &mut [bool],
    is_func: &mut [bool],
) {
    // Timing patterns.
    for i in 0..size {
        let dark = i % 2 == 0;
        set_func(size, modules, is_func, 6, i, dark);
        set_func(size, modules, is_func, i, 6, dark);
    }

    // Three finder patterns + separators.
    place_finder(size, modules, is_func, 3, 3);
    place_finder(size, modules, is_func, size - 4, 3);
    place_finder(size, modules, is_func, 3, size - 4);

    // Alignment patterns (skip corners overlapping finder patterns).
    let centers = ALIGNMENT_CENTERS[version - 1];
    let n = centers.len();
    for (iy, &cy) in centers.iter().enumerate() {
        for (ix, &cx) in centers.iter().enumerate() {
            if (ix == 0 && iy == 0) || (ix == 0 && iy + 1 == n) || (ix + 1 == n && iy == 0) {
                continue;
            }
            place_alignment(size, modules, is_func, cx, cy);
        }
    }

    // Reserve format information areas (filled after masking) + fixed dark module.
    for i in 0..=8 {
        if i != 6 {
            set_func(size, modules, is_func, 8, i, false);
            set_func(size, modules, is_func, i, 8, false);
        }
    }
    for i in 0..8 {
        set_func(size, modules, is_func, size - 1 - i, 8, false);
    }
    for i in 0..7 {
        set_func(size, modules, is_func, 8, size - 1 - i, false);
    }
    set_func(size, modules, is_func, 8, size - 8, true);

    // Reserve version information areas for v >= 7.
    if version >= 7 {
        for i in 0..6 {
            for j in 0..3 {
                set_func(size, modules, is_func, size - 11 + j, i, false);
                set_func(size, modules, is_func, i, size - 11 + j, false);
            }
        }
    }
}

fn place_codewords(codewords: &[u8], size: usize, modules: &mut [bool], is_func: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut right = size as isize - 1;

    while right >= 1 {
        if right == 6 {
            right -= 1; // Skip vertical timing column.
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(mask: u8, size: usize, modules: &mut [bool], is_func: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (x + y).is_multiple_of(3),
                4 => (y / 2 + x / 3).is_multiple_of(2),
                5 => (x * y) % 2 + (x * y) % 3 == 0,
                6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
                7 => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
                _ => false,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn place_format_bits(mask: u8, size: usize, modules: &mut [bool]) {
    // EC Level M indicator = 00 (2 bits), followed by 3-bit mask.
    let data: u32 = mask as u32;
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if (rem & (1 << (i + 10))) != 0 {
            rem ^= 0x537 << i;
        }
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    let bit = |i: usize| ((bits >> i) & 1) != 0;

    // Copy 1: around top-left finder.
    for i in 0..=5 {
        modules[i * size + 8] = bit(i);
    }
    modules[7 * size + 8] = bit(6);
    modules[8 * size + 8] = bit(7);
    modules[8 * size + 7] = bit(8);
    for i in 9..15 {
        modules[8 * size + (14 - i)] = bit(i);
    }

    // Copy 2: top-right and bottom-left.
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = bit(i);
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = bit(i);
    }
    modules[(size - 8) * size + 8] = true; // Fixed dark module.
}

fn place_version_bits(version: usize, size: usize, modules: &mut [bool]) {
    let mut rem = (version as u32) << 12;
    for i in (0..6).rev() {
        if (rem & (1 << (i + 12))) != 0 {
            rem ^= 0x1F25 << i;
        }
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        modules[b * size + a] = dark;
        modules[a * size + b] = dark;
    }
}

fn compute_penalty(modules: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;

    // Rule 1: adjacent runs of >= 5 same-color modules in rows and columns.
    for y in 0..size {
        let mut run_color = false;
        let mut run_len = 0u32;
        for x in 0..size {
            let c = modules[y * size + x];
            if x == 0 || c != run_color {
                run_color = c;
                run_len = 1;
            } else {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            }
        }
    }
    for x in 0..size {
        let mut run_color = false;
        let mut run_len = 0u32;
        for y in 0..size {
            let c = modules[y * size + x];
            if y == 0 || c != run_color {
                run_color = c;
                run_len = 1;
            } else {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            }
        }
    }

    // Rule 2: 2x2 blocks of same color.
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                penalty += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns with 4-module light quiet side.
    const P1: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const P2: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            let row = &modules[y * size + x..y * size + x + 11];
            if row == P1 || row == P2 {
                penalty += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size.saturating_sub(11) {
            let m1 = (0..11).all(|k| modules[(y + k) * size + x] == P1[k]);
            let m2 = (0..11).all(|k| modules[(y + k) * size + x] == P2[k]);
            if m1 || m2 {
                penalty += 40;
            }
        }
    }

    // Rule 4: dark-module balance.
    let dark = modules.iter().filter(|&&m| m).count();
    let total = size * size;
    let pct_diff = ((dark * 20).abs_diff(total * 10)) / total;
    penalty += (pct_diff as u32) * 10;

    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_versions_with_valid_finders_and_dimensions() {
        // Short payload -> Version 1 (21x21).
        let v1 = encode_ec_m(b"hello").unwrap();
        assert_eq!(v1.size(), 21);
        assert!(v1.is_dark(0, 0));
        assert!(v1.is_dark(3, 3));
        assert!(!v1.is_dark(1, 1));
        assert!(v1.is_dark(8, 21 - 8)); // Fixed dark module.

        // Typical pairing URI (~57 bytes) -> Version 4 (33x33) or 5 (37x37).
        let uri = b"macros+pair://macros-mbp.tail-scale.ts.net?code=K7M4-Q9PX";
        let qr = encode_ec_m(uri).unwrap();
        assert_eq!(qr.size(), 33);
        assert!(qr.is_dark(0, 0));
        assert!(qr.is_dark(qr.size() - 1, 0));
        assert!(qr.is_dark(0, qr.size() - 1));

        // Large payload (>= v7 exercises version-info bit placement).
        let big = vec![b'A'; 200];
        let qr_big = encode_ec_m(&big).unwrap();
        assert!(qr_big.size() >= 45);
    }
}
