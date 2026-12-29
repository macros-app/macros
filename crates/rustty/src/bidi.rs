//! Pure-Rust Unicode Bidirectional Algorithm (UAX #9) line-level visual reordering and paired
//! bracket mirroring for terminal rows, with an O(N) fast skip path for pure-LTR rows.

use crate::cell::{Cell, CellFlags, GraphemeTable};
use crate::grid::GridRow;

/// Paragraph / line base direction for terminal BiDi reordering (`SPD` / `SCP` / `DECSET 2501`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BidiDirection {
    /// Detect base direction from the first strong character on the line (defaults to LTR).
    #[default]
    Auto,
    /// Explicit Left-to-Right base direction.
    Ltr,
    /// Explicit Right-to-Left base direction.
    Rtl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BidiClass {
    L,
    R,
    Al,
    En,
    An,
    Es,
    Et,
    Cs,
    Nsm,
    Ws,
    On,
}

#[inline]
fn classify_char(ch: char) -> BidiClass {
    let v = ch as u32;
    if v < 0x80 {
        return match v as u8 {
            b'A'..=b'Z' | b'a'..=b'z' => BidiClass::L,
            b'0'..=b'9' => BidiClass::En,
            b'+' | b'-' => BidiClass::Es,
            b'#' | b'$' | b'%' => BidiClass::Et,
            b',' | b'.' | b':' | b'/' => BidiClass::Cs,
            b' ' | b'\t' => BidiClass::Ws,
            _ => BidiClass::On,
        };
    }
    match v {
        // Hebrew, Samaritan, Mandaic, NKo, Thaana, Adlam, Phoenician, etc. (Strong R)
        0x0590..=0x05FF
        | 0x07C0..=0x085F
        | 0x08A0..=0x08FF
        | 0x200F
        | 0xFB1D..=0xFB4F
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1E95F => BidiClass::R,
        // Arabic, Syriac, Arabic Presentation Forms (Strong AL)
        0x0600..=0x065F
        | 0x066E..=0x06EF
        | 0x06FA..=0x07BF
        | 0x0860..=0x089F
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF => BidiClass::Al,
        // Arabic-Indic digits (AN)
        0x0660..=0x0669 | 0x06F0..=0x06F9 => BidiClass::An,
        // Combining marks (NSM)
        0x0300..=0x036F | 0x0483..=0x0489 | 0xFE00..=0xFE0F => BidiClass::Nsm,
        // Whitespace
        0x00A0 | 0x2000..=0x200A | 0x3000 => BidiClass::Ws,
        // Strong LTR letters/ideographs (Latin, Greek, Cyrillic, CJK, Hangul, Kana, Indic, etc.)
        _ if ch.is_alphabetic() => BidiClass::L,
        _ if ch.is_numeric() => BidiClass::En,
        _ => BidiClass::On,
    }
}

/// Returns the mirrored counterpart of a paired bracket/delimiter inside an RTL run (UAX #9 L4).
#[inline]
pub const fn bidi_mirror_char(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '⟨' => '⟩',
        '⟩' => '⟨',
        _ => ch,
    }
}

#[inline]
fn cell_first_char(cell: Cell, graphemes: &GraphemeTable) -> char {
    if cell.is_empty() || cell.is_wide_spacer() || cell.is_scaled_spacer() {
        ' '
    } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
        graphemes.get(cell.codepoint).chars().next().unwrap_or(' ')
    } else {
        char::from_u32(cell.codepoint).unwrap_or(' ')
    }
}

/// Fast O(N) check whether `cells` contains any RTL scalar (`R` or `AL`).
#[inline]
pub fn row_has_rtl(cells: &[Cell], graphemes: &GraphemeTable) -> bool {
    for &cell in cells {
        if cell.codepoint == 0 || cell.is_wide_spacer() {
            continue;
        }
        if !cell.flags.contains(CellFlags::HAS_GRAPHEME) && cell.codepoint < 0x0590 {
            continue;
        }
        let cls = classify_char(cell_first_char(cell, graphemes));
        if matches!(cls, BidiClass::R | BidiClass::Al) {
            return true;
        }
    }
    false
}

/// Reorders `row` into visual left-to-right display order according to UAX #9 rules (P2/P3,
/// W1–W7, N1–N2, I1–I2, L1–L4), keeping wide-character `(WIDE, WIDE_SPACER)` pairs atomic and
/// mirroring paired brackets in RTL runs.
///
/// Returns `None` when the row is already in visual LTR order (the fast-path for >99% of rows).
pub fn reorder_row_visual(
    row: &GridRow,
    graphemes: &GraphemeTable,
    base_dir: BidiDirection,
) -> Option<GridRow> {
    if row.cells.is_empty() {
        return None;
    }
    if base_dir != BidiDirection::Rtl && !row_has_rtl(&row.cells, graphemes) {
        return None;
    }

    // Group cells into atomic visual items (keeping WIDE + WIDE_SPACER paired).
    let mut items: Vec<(usize, usize, BidiClass)> = Vec::with_capacity(row.cells.len());
    let mut i = 0;
    while i < row.cells.len() {
        let cell = row.cells[i];
        let span = if cell.is_wide() && i + 1 < row.cells.len() && row.cells[i + 1].is_wide_spacer()
        {
            2
        } else {
            1
        };
        let cls = classify_char(cell_first_char(cell, graphemes));
        items.push((i, span, cls));
        i += span;
    }

    // P2/P3: determine paragraph embedding level (0 = LTR, 1 = RTL).
    let base_level: u8 = match base_dir {
        BidiDirection::Ltr => 0,
        BidiDirection::Rtl => 1,
        BidiDirection::Auto => {
            let mut detected = 0u8;
            for &(_, _, cls) in &items {
                match cls {
                    BidiClass::L => {
                        detected = 0;
                        break;
                    }
                    BidiClass::R | BidiClass::Al => {
                        detected = 1;
                        break;
                    }
                    _ => {}
                }
            }
            detected
        }
    };

    let n = items.len();
    let mut types: Vec<BidiClass> = items.iter().map(|&(_, _, c)| c).collect();

    // W1/W2/W3: resolve NSM, EN after AL -> AN, AL -> R.
    let mut last_strong = if base_level == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    };
    for idx in 0..n {
        match types[idx] {
            BidiClass::Nsm => {
                types[idx] = if idx > 0 {
                    types[idx - 1]
                } else {
                    BidiClass::On
                };
            }
            BidiClass::L => last_strong = BidiClass::L,
            BidiClass::R => last_strong = BidiClass::R,
            BidiClass::Al => {
                last_strong = BidiClass::Al;
                types[idx] = BidiClass::R;
            }
            BidiClass::En if last_strong == BidiClass::Al => {
                types[idx] = BidiClass::An;
            }
            _ => {}
        }
    }

    // W4/W5/W6: numeric separators & terminators.
    for idx in 0..n {
        let prev = if idx > 0 { Some(types[idx - 1]) } else { None };
        let next = if idx + 1 < n {
            Some(types[idx + 1])
        } else {
            None
        };
        match types[idx] {
            BidiClass::Es if prev == Some(BidiClass::En) && next == Some(BidiClass::En) => {
                types[idx] = BidiClass::En;
            }
            BidiClass::Cs if prev == Some(BidiClass::En) && next == Some(BidiClass::En) => {
                types[idx] = BidiClass::En;
            }
            BidiClass::Cs if prev == Some(BidiClass::An) && next == Some(BidiClass::An) => {
                types[idx] = BidiClass::An;
            }
            BidiClass::Et if prev == Some(BidiClass::En) || next == Some(BidiClass::En) => {
                types[idx] = BidiClass::En;
            }
            BidiClass::Es | BidiClass::Et | BidiClass::Cs => {
                types[idx] = BidiClass::On;
            }
            _ => {}
        }
    }

    // W7: EN preceded by strong L becomes L.
    let mut prev_strong = if base_level == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    };
    for t in &mut types {
        match *t {
            BidiClass::L => prev_strong = BidiClass::L,
            BidiClass::R => prev_strong = BidiClass::R,
            BidiClass::En if prev_strong == BidiClass::L => *t = BidiClass::L,
            _ => {}
        }
    }

    // N1/N2: resolve runs of neutrals (WS/ON) between surrounding strong types (R/AN/EN count as R).
    let strong_dir = |c: BidiClass| -> Option<BidiClass> {
        match c {
            BidiClass::L => Some(BidiClass::L),
            BidiClass::R | BidiClass::En | BidiClass::An => Some(BidiClass::R),
            _ => None,
        }
    };
    let emb_dir = if base_level == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    };
    let mut idx = 0;
    while idx < n {
        if strong_dir(types[idx]).is_some() {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < n && strong_dir(types[idx]).is_none() {
            idx += 1;
        }
        let before = if start > 0 {
            strong_dir(types[start - 1]).unwrap_or(emb_dir)
        } else {
            emb_dir
        };
        let after = if idx < n {
            strong_dir(types[idx]).unwrap_or(emb_dir)
        } else {
            emb_dir
        };
        let resolved = if before == after { before } else { emb_dir };
        for t in &mut types[start..idx] {
            *t = resolved;
        }
    }

    // I1/I2: assign resolved embedding levels.
    let mut levels = vec![base_level; n];
    for idx in 0..n {
        if base_level == 0 {
            match types[idx] {
                BidiClass::R => levels[idx] = 1,
                BidiClass::An | BidiClass::En => levels[idx] = 2,
                _ => levels[idx] = 0,
            }
        } else {
            match types[idx] {
                BidiClass::L | BidiClass::En | BidiClass::An => levels[idx] = 2,
                _ => levels[idx] = 1,
            }
        }
    }

    // L1: reset trailing whitespace at the end of the line to base embedding level so
    // unused trailing cells on an LTR line don't get dragged into an RTL span.
    for idx in (0..n).rev() {
        let orig_cls = items[idx].2;
        if orig_cls == BidiClass::Ws {
            levels[idx] = base_level;
        } else {
            break;
        }
    }

    // L2: reverse contiguous runs from highest level down to lowest odd level.
    let max_level = levels.iter().copied().max().unwrap_or(0);
    if max_level == 0 {
        return None;
    }
    let mut order: Vec<usize> = (0..n).collect();
    for lvl in (1..=max_level).rev() {
        let mut pos = 0;
        while pos < n {
            if levels[order[pos]] < lvl {
                pos += 1;
                continue;
            }
            let start = pos;
            while pos < n && levels[order[pos]] >= lvl {
                pos += 1;
            }
            order[start..pos].reverse();
        }
    }

    // Materialize visually reordered GridRow, applying L4 bracket mirroring on odd levels.
    let mut out_cells = Vec::with_capacity(row.cells.len());
    for item_idx in order {
        let (cell_start, span, _) = items[item_idx];
        let is_rtl_level = (levels[item_idx] & 1) == 1;
        for offset in 0..span {
            let mut cell = row.cells[cell_start + offset];
            if is_rtl_level
                && offset == 0
                && !cell.flags.contains(CellFlags::HAS_GRAPHEME)
                && !cell.is_scaled_lead()
                && !cell.is_scaled_spacer()
                && let Some(ch) = char::from_u32(cell.codepoint)
            {
                let mirrored = bidi_mirror_char(ch);
                if mirrored != ch {
                    cell.codepoint = mirrored as u32;
                }
            }
            out_cells.push(cell);
        }
    }

    let mut out = row.clone();
    out.cells = out_cells;
    Some(out)
}
