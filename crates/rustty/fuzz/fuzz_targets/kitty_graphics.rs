#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::base64;
use rustty::sixel::{SixelPalette, decode_sixel};
use rustty::{Iterm2GraphicsState, KittyGraphicsCommand, KittyGraphicsStore, TerminalRgb};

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
    Clear,
}

fuzz_target!(|ops: Vec<KittyOp>| {
    let mut store = KittyGraphicsStore::new();
    // Never touch host filesystem paths during fuzzing.
    store.allow_local_transfers = false;
    let mut sixel_palette = SixelPalette::new();
    let mut iterm2 = Iterm2GraphicsState::new();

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
