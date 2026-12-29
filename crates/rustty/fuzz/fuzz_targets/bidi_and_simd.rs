#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::simd;
use rustty::{
    BidiDirection, Cell, CellFlags, GraphemeTable, GridRow, bidi_mirror_char, cell_width,
    reorder_row_visual, row_has_rtl,
};

#[derive(Arbitrary, Debug)]
enum FuzzCellKind {
    Ascii(u8),
    Hebrew(u8),
    Arabic(u8),
    ArabicDigit(u8),
    Combining(u8),
    WideCjk(u8),
    ArbitraryChar(char),
    Grapheme(String),
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    simd_bytes: Vec<u8>,
    cells: Vec<FuzzCellKind>,
    mirror_chars: Vec<char>,
}

fn scalar_printable_ascii(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| !(0x20..=0x7E).contains(&b))
        .unwrap_or(bytes.len())
}

fn scalar_non_control(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| b < 0x20 || b == 0x7F)
        .unwrap_or(bytes.len())
}

fn scalar_osc_special(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| matches!(b, 0x1B | 0x07 | 0x18 | 0x1A))
        .unwrap_or(bytes.len())
}

fn scalar_st_special(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| matches!(b, 0x1B | 0x18 | 0x1A))
        .unwrap_or(bytes.len())
}

fn assert_row_wide_invariants(row: &GridRow) {
    let cols = row.cells.len();
    for (c, cell) in row.cells.iter().enumerate() {
        if cell.is_wide() {
            assert!(
                c + 1 < cols && row.cells[c + 1].is_wide_spacer(),
                "wide lead at col {c} (cols={cols}) not followed by WIDE_SPACER"
            );
        }
        if cell.is_wide_spacer() {
            assert!(
                c > 0 && row.cells[c - 1].is_wide(),
                "orphan WIDE_SPACER at col {c} (cols={cols})"
            );
        }
    }
}

fuzz_target!(|input: FuzzInput| {
    // 1. Differential fuzzing of unsafe SIMD scanners (NEON / AVX2 / SSE2) + SWAR
    //    against naive scalar references across all alignment offsets 0..32.
    let bytes = &input.simd_bytes[..input.simd_bytes.len().min(4096)];
    let max_off = bytes.len().min(32);
    for off in 0..=max_off {
        let slice = &bytes[off..];
        let exp_ascii = scalar_printable_ascii(slice);
        assert_eq!(
            simd::scan_printable_ascii(slice),
            exp_ascii,
            "scan_printable_ascii diverged from scalar at offset {off}"
        );
        assert_eq!(
            simd::scan_printable_ascii_swar(slice),
            exp_ascii,
            "scan_printable_ascii_swar diverged from scalar at offset {off}"
        );

        let exp_non_ctrl = scalar_non_control(slice);
        assert_eq!(
            simd::scan_non_control(slice),
            exp_non_ctrl,
            "scan_non_control diverged from scalar at offset {off}"
        );

        assert_eq!(
            simd::find_osc_special(slice),
            scalar_osc_special(slice),
            "find_osc_special diverged from scalar at offset {off}"
        );
        assert_eq!(
            simd::find_st_special(slice),
            scalar_st_special(slice),
            "find_st_special diverged from scalar at offset {off}"
        );
    }

    // 2. Bracket mirroring must be an involution.
    for ch in input.mirror_chars.into_iter().take(64) {
        let mirrored = bidi_mirror_char(ch);
        assert_eq!(
            bidi_mirror_char(mirrored),
            ch,
            "bidi_mirror_char is not an involution for {ch:?}"
        );
    }

    // 3. UAX #9 BiDi line reordering invariants on mixed LTR/RTL/wide/grapheme rows.
    let mut graphemes = GraphemeTable::new();
    let mut cells: Vec<Cell> = Vec::new();
    for spec in input.cells.into_iter().take(96) {
        if cells.len() >= 120 {
            break;
        }
        match spec {
            FuzzCellKind::Ascii(b) => {
                let ch = char::from(0x20 + (b % 95));
                cells.push(Cell::new(ch as u32, 0, CellFlags::from_bits(0), 0));
            }
            FuzzCellKind::Hebrew(b) => {
                let cp = 0x05D0u32 + u32::from(b % 27);
                cells.push(Cell::new(
                    char::from_u32(cp).unwrap_or('א') as u32,
                    0,
                    CellFlags::from_bits(0),
                    0,
                ));
            }
            FuzzCellKind::Arabic(b) => {
                let cp = 0x0621u32 + u32::from(b % 38);
                cells.push(Cell::new(
                    char::from_u32(cp).unwrap_or('ب') as u32,
                    0,
                    CellFlags::from_bits(0),
                    0,
                ));
            }
            FuzzCellKind::ArabicDigit(b) => {
                let cp = 0x0660u32 + u32::from(b % 10);
                cells.push(Cell::new(
                    char::from_u32(cp).unwrap_or('٠') as u32,
                    0,
                    CellFlags::from_bits(0),
                    0,
                ));
            }
            FuzzCellKind::Combining(b) => {
                let cp = 0x0300u32 + u32::from(b % 64);
                cells.push(Cell::new(
                    char::from_u32(cp).unwrap_or('\u{0301}') as u32,
                    0,
                    CellFlags::from_bits(0),
                    0,
                ));
            }
            FuzzCellKind::WideCjk(b) => {
                let cp = 0x4E00u32 + u32::from(b);
                let lead = Cell::new(
                    char::from_u32(cp).unwrap_or('中') as u32,
                    0,
                    CellFlags::WIDE,
                    0,
                );
                let spacer = Cell::new(0, 0, CellFlags::WIDE_SPACER, 0);
                cells.push(lead);
                cells.push(spacer);
            }
            FuzzCellKind::ArbitraryChar(ch) => {
                let w = cell_width(ch);
                if w == 2 {
                    let lead = Cell::new(ch as u32, 0, CellFlags::WIDE, 0);
                    let spacer = Cell::new(0, 0, CellFlags::WIDE_SPACER, 0);
                    cells.push(lead);
                    cells.push(spacer);
                } else {
                    cells.push(Cell::new(ch as u32, 0, CellFlags::from_bits(0), 0));
                }
            }
            FuzzCellKind::Grapheme(s) => {
                let clean: String = s.chars().take(8).collect();
                if !clean.is_empty() {
                    let id = graphemes.store(clean);
                    cells.push(Cell::new(id, 0, CellFlags::HAS_GRAPHEME, 0));
                }
            }
        }
    }

    let mut row = GridRow::new(cells.len(), Cell::EMPTY);
    row.cells = cells;
    assert_row_wide_invariants(&row);

    let has_rtl = row_has_rtl(&row.cells, &graphemes);
    for dir in [BidiDirection::Auto, BidiDirection::Ltr, BidiDirection::Rtl] {
        let reordered = reorder_row_visual(&row, &graphemes, dir);
        if dir != BidiDirection::Rtl && !has_rtl {
            assert!(
                reordered.is_none(),
                "non-RTL row with {dir:?} must take fast path returning None"
            );
        }
        if let Some(out) = reordered {
            assert_eq!(
                out.cells.len(),
                row.cells.len(),
                "BiDi reordering changed row width"
            );
            assert_row_wide_invariants(&out);
        }
    }
});
