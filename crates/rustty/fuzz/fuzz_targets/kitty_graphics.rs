#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::base64;
use rustty::sixel::{SixelPalette, decode_sixel};
use rustty::{
    Cell, CellFlags, CellStyle, GraphemeTable, Iterm2GraphicsState, KITTY_DIACRITICS,
    KITTY_PLACEHOLDER_CHAR, KittyGraphicsCommand, KittyGraphicsStore, StyleTable, TerminalColor,
    TerminalRgb, decode_placeholder_cell, diacritic_to_index, index_to_diacritic,
    is_placeholder_cell, sniff_image_dimensions,
};

#[derive(Arbitrary, Debug)]
enum KittyOp {
    RawApc {
        payload: Vec<u8>,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
        cell_w: u8,
        cell_h: u8,
    },
    PrefixedG {
        header_and_body: Vec<u8>,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
        cell_w: u8,
        cell_h: u8,
    },
    TickAnimation(u16),
    Sixel {
        payload: Vec<u8>,
        transparent: bool,
    },
    Iterm2Raw {
        body: String,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
        grid_cols: u8,
        grid_rows: u8,
        cell_w: u8,
        cell_h: u8,
    },
    Iterm2Structured {
        args: String,
        payload: Vec<u8>,
        multipart: bool,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
        grid_cols: u8,
        grid_rows: u8,
        cell_w: u8,
        cell_h: u8,
    },
    SniffImageHeader(Vec<u8>),
    UnicodePlaceholder {
        fg_rgb: Option<(u8, u8, u8)>,
        fg_palette: Option<u8>,
        ul_rgb: Option<(u8, u8, u8)>,
        d1: Option<u16>,
        d2: Option<u16>,
        d3: Option<u16>,
        extra_chars: String,
    },
    Clear,
}

fuzz_target!(|ops: Vec<KittyOp>| {
    let mut store = KittyGraphicsStore::new();
    // Never touch host filesystem paths during fuzzing.
    store.allow_local_transfers = false;
    let mut sixel_palette = SixelPalette::new();
    let mut iterm2 = Iterm2GraphicsState::new();
    let mut styles = StyleTable::new();
    let mut graphemes = GraphemeTable::new();

    for op in ops.into_iter().take(64) {
        match op {
            KittyOp::RawApc {
                payload,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
                cell_w,
                cell_h,
            } => {
                let slice = &payload[..payload.len().min(4096)];
                if let Some(cmd) = KittyGraphicsCommand::parse(slice) {
                    let _ = store.process_with_metrics(
                        cmd,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                        (usize::from(cell_w).max(1), usize::from(cell_h).max(1)),
                    );
                }
            }
            KittyOp::PrefixedG {
                header_and_body,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
                cell_w,
                cell_h,
            } => {
                let mut apc = Vec::with_capacity(header_and_body.len().min(4096) + 1);
                apc.push(b'G');
                apc.extend_from_slice(&header_and_body[..header_and_body.len().min(4096)]);
                if let Some(cmd) = KittyGraphicsCommand::parse(&apc) {
                    let _ = store.process_with_metrics(
                        cmd,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                        (usize::from(cell_w).max(1), usize::from(cell_h).max(1)),
                    );
                }
            }
            KittyOp::TickAnimation(delta_ms) => {
                let _ = store.next_animation_delay_ms();
                let _ = store.tick_animations(u64::from(delta_ms));
            }
            KittyOp::Sixel {
                payload,
                transparent,
            } => {
                let slice = &payload[..payload.len().min(4096)];
                if let Some(img) = decode_sixel(
                    slice,
                    transparent,
                    TerminalRgb::new(0, 0, 0),
                    &mut sixel_palette,
                ) {
                    assert_eq!(img.rgba.len(), img.width * img.height * 4);
                }
            }
            KittyOp::Iterm2Raw {
                body,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
                grid_cols,
                grid_rows,
                cell_w,
                cell_h,
            } => {
                let sample: String = body.chars().take(4096).collect();
                let _ = iterm2.process(
                    &sample,
                    &mut store,
                    cursor_row as usize,
                    cursor_col as usize,
                    is_alt,
                    evicted_base as usize,
                    (usize::from(grid_cols).max(1), usize::from(grid_rows).max(1)),
                    (usize::from(cell_w).max(1), usize::from(cell_h).max(1)),
                );
            }
            KittyOp::Iterm2Structured {
                args,
                payload,
                multipart,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
                grid_cols,
                grid_rows,
                cell_w,
                cell_h,
            } => {
                let args_clean: String = args.chars().take(128).collect();
                let raw = &payload[..payload.len().min(2048)];
                let encoded = base64::encode(raw);
                let grid = (usize::from(grid_cols).max(1), usize::from(grid_rows).max(1));
                let cell = (usize::from(cell_w).max(1), usize::from(cell_h).max(1));
                if multipart {
                    let header = format!("MultipartFile=inline=1;{args_clean}");
                    let _ = iterm2.process(
                        &header,
                        &mut store,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                        grid,
                        cell,
                    );
                    let mid = encoded.len() / 2;
                    let part1 = format!("FilePart={}", &encoded[..mid]);
                    let part2 = format!("FilePart={}", &encoded[mid..]);
                    for part in [&part1, &part2, &"FileEnd".to_string()] {
                        let _ = iterm2.process(
                            part,
                            &mut store,
                            cursor_row as usize,
                            cursor_col as usize,
                            is_alt,
                            evicted_base as usize,
                            grid,
                            cell,
                        );
                    }
                } else {
                    let cmd = format!("File=inline=1;{args_clean}:{encoded}");
                    let _ = iterm2.process(
                        &cmd,
                        &mut store,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                        grid,
                        cell,
                    );
                }
            }
            KittyOp::SniffImageHeader(bytes) => {
                let slice = &bytes[..bytes.len().min(4096)];
                if let Some((w, h)) = sniff_image_dimensions(slice) {
                    assert!(w > 0 && h > 0, "sniffed image dimensions must be non-zero");
                }
            }
            KittyOp::UnicodePlaceholder {
                fg_rgb,
                fg_palette,
                ul_rgb,
                d1,
                d2,
                d3,
                extra_chars,
            } => {
                let mut style = CellStyle::DEFAULT;
                style.foreground = if let Some((r, g, b)) = fg_rgb {
                    TerminalColor::Rgb(r, g, b)
                } else if let Some(idx) = fg_palette {
                    TerminalColor::Palette(idx)
                } else {
                    TerminalColor::Default
                };
                if let Some((r, g, b)) = ul_rgb {
                    style.underline_color = TerminalColor::Rgb(r, g, b);
                }
                let style_id = styles.intern(style);

                let mut cluster = String::new();
                cluster.push(KITTY_PLACEHOLDER_CHAR);
                for idx_opt in [d1, d2, d3] {
                    if let Some(raw_idx) = idx_opt {
                        let idx = usize::from(raw_idx) % (KITTY_DIACRITICS.len() + 4);
                        if let Some(ch) = index_to_diacritic(idx) {
                            assert_eq!(diacritic_to_index(ch), Some(idx));
                            cluster.push(ch);
                        }
                    }
                }
                for ch in extra_chars.chars().take(4) {
                    cluster.push(ch);
                }

                let cell = if cluster.chars().count() == 1 {
                    Cell::new(
                        KITTY_PLACEHOLDER_CHAR as u32,
                        style_id,
                        CellFlags::from_bits(0),
                        0,
                    )
                } else {
                    let gid = graphemes.store(cluster);
                    Cell::new(gid, style_id, CellFlags::HAS_GRAPHEME, 0)
                };
                assert!(is_placeholder_cell(cell, &graphemes));
                if let Some(dec) = decode_placeholder_cell(cell, &styles, &graphemes) {
                    assert!(dec.image_id != 0);
                }
            }
            KittyOp::Clear => {
                store.clear();
                iterm2.clear();
                assert!(store.images.is_empty());
                assert!(store.placements.is_empty());
            }
        }
    }

    // Exercise active frame lookup & base64 round-trip on the decoded images stored.
    for img in store.images.values().take(8) {
        let (_fmt, _w, _h, active_data) = img.active_frame_data();
        let data = &active_data[..active_data.len().min(1024)];
        let encoded = base64::encode(data);
        let decoded = base64::decode(encoded.as_bytes()).expect("encoded base64 must decode");
        assert_eq!(decoded.as_slice(), data);
    }
});
