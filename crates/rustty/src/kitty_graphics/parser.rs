//! Kitty Graphics Protocol APC command parser (`ESC _ G ... ESC \\`).

use super::*;

/// Parsed Kitty Graphics Protocol command (`ESC _ G key=val,...;base64 ESC \`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyGraphicsCommand {
    pub action: char,
    pub format: KittyImageFormat,
    pub transmission: KittyTransmissionMedium,
    pub compression: Option<char>,
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub data_size: Option<usize>,
    pub data_offset: usize,
    pub columns: Option<usize>,
    pub rows: Option<usize>,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub cell_x_offset: u32,
    pub cell_y_offset: u32,
    pub z_index: i32,
    /// `C=1` suppresses advancing the cursor after displaying an image.
    pub do_not_move_cursor: bool,
    /// `U=1` creates a virtual placement for Kitty Unicode placeholders (`U+10EEEE`).
    pub is_virtual: bool,
    /// `0` = respond, `1` = suppress OK, `2` = suppress all.
    pub quiet: u8,
    pub more_chunks: bool,
    pub delete_target: Option<char>,
    /// Raw base64 payload (decoded after chunked `m=1..0` reassembly).
    pub base64_payload: String,
}

impl KittyGraphicsCommand {
    /// Parses an APC payload starting with `'G'` (`0x47`). Returns `None` if not a Kitty graphics
    /// command.
    pub fn parse(apc_payload: &[u8]) -> Option<Self> {
        if apc_payload.first() != Some(&b'G') {
            return None;
        }
        let rest = &apc_payload[1..];
        let (header_bytes, body_bytes) = match rest.iter().position(|&b| b == b';') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, &[][..]),
        };

        let header = String::from_utf8_lossy(header_bytes);
        let mut action = 't';
        let mut format = KittyImageFormat::Rgba32;
        let mut transmission = KittyTransmissionMedium::Direct;
        let mut compression = None;
        let mut image_id = 0u32;
        let mut image_number = 0u32;
        let mut placement_id = 0u32;
        let mut pixel_width = 0usize;
        let mut pixel_height = 0usize;
        let mut data_size = None;
        let mut data_offset = 0usize;
        let mut columns = None;
        let mut rows = None;
        let mut src_x = 0u32;
        let mut src_y = 0u32;
        let mut src_w = 0u32;
        let mut src_h = 0u32;
        let mut cell_x_offset = 0u32;
        let mut cell_y_offset = 0u32;
        let mut z_index = 0i32;
        let mut do_not_move_cursor = false;
        let mut is_virtual = false;
        let mut quiet = 0u8;
        let mut more_chunks = false;
        let mut delete_target = None;

        if !header.is_empty() {
            for pair in header.split(',') {
                let Some((key, val)) = pair.split_once('=') else {
                    continue;
                };
                match key {
                    "a" => {
                        if let Some(ch) = val.chars().next() {
                            action = ch;
                        }
                    }
                    "f" => {
                        if let Ok(n) = val.parse::<u16>()
                            && let Some(fmt) = KittyImageFormat::from_u16(n)
                        {
                            format = fmt;
                        }
                    }
                    "t" => {
                        transmission = match val {
                            "f" => KittyTransmissionMedium::File,
                            "t" => KittyTransmissionMedium::TempFile,
                            "s" => KittyTransmissionMedium::SharedMemory,
                            _ => KittyTransmissionMedium::Direct,
                        };
                    }
                    "o" => compression = val.chars().next(),
                    "i" => {
                        if let Ok(n) = val.parse::<u32>() {
                            image_id = n;
                        }
                    }
                    "I" => {
                        if let Ok(n) = val.parse::<u32>() {
                            image_number = n;
                        }
                    }
                    "p" => {
                        if let Ok(n) = val.parse::<u32>() {
                            placement_id = n;
                        }
                    }
                    "s" => {
                        if let Ok(n) = val.parse::<usize>() {
                            pixel_width = n;
                        }
                    }
                    "v" => {
                        if let Ok(n) = val.parse::<usize>() {
                            pixel_height = n;
                        }
                    }
                    "S" => data_size = val.parse::<usize>().ok(),
                    "O" => {
                        if let Ok(n) = val.parse::<usize>() {
                            data_offset = n;
                        }
                    }
                    "c" => columns = val.parse::<usize>().ok().filter(|&n| n > 0),
                    "r" => rows = val.parse::<usize>().ok().filter(|&n| n > 0),
                    "x" => {
                        if let Ok(n) = val.parse::<u32>() {
                            src_x = n;
                        }
                    }
                    "y" => {
                        if let Ok(n) = val.parse::<u32>() {
                            src_y = n;
                        }
                    }
                    "w" => {
                        if let Ok(n) = val.parse::<u32>() {
                            src_w = n;
                        }
                    }
                    "h" => {
                        if let Ok(n) = val.parse::<u32>() {
                            src_h = n;
                        }
                    }
                    "X" => {
                        if let Ok(n) = val.parse::<u32>() {
                            cell_x_offset = n;
                        }
                    }
                    "Y" => {
                        if let Ok(n) = val.parse::<u32>() {
                            cell_y_offset = n;
                        }
                    }
                    "z" => {
                        if let Ok(n) = val.parse::<i32>() {
                            z_index = n;
                        }
                    }
                    "C" => do_not_move_cursor = val == "1",
                    "U" => is_virtual = val == "1",
                    "q" => {
                        if let Ok(n) = val.parse::<u8>() {
                            quiet = n;
                        }
                    }
                    "m" => more_chunks = val == "1",
                    "d" => delete_target = val.chars().next(),
                    _ => {}
                }
            }
        }

        let base64_payload = if body_bytes.is_empty() {
            String::new()
        } else {
            String::from_utf8_lossy(body_bytes).into_owned()
        };

        Some(Self {
            action,
            format,
            transmission,
            compression,
            image_id,
            image_number,
            placement_id,
            pixel_width,
            pixel_height,
            data_size,
            data_offset,
            columns,
            rows,
            src_x,
            src_y,
            src_w,
            src_h,
            cell_x_offset,
            cell_y_offset,
            z_index,
            do_not_move_cursor,
            is_virtual,
            quiet,
            more_chunks,
            delete_target,
            base64_payload,
        })
    }
}
