//! Zlib decompression, file/shared-memory media readers, image sniffing, and RGBA compositing.

use super::*;

pub(super) fn placement_intersects_cell(p: &KittyImagePlacement, row: usize, col: usize) -> bool {
    let r_span = p.rows.unwrap_or(1).max(1);
    let c_span = p.columns.unwrap_or(1).max(1);
    row >= p.row
        && row < p.row.saturating_add(r_span)
        && col >= p.col
        && col < p.col.saturating_add(c_span)
}

pub(super) fn compute_placement_cell_span(
    pixel_width: usize,
    pixel_height: usize,
    src_w: u32,
    src_h: u32,
    columns: Option<usize>,
    rows: Option<usize>,
    cell_px: (usize, usize),
) -> Option<(usize, usize)> {
    let eff_w = if src_w > 0 {
        src_w as usize
    } else {
        pixel_width
    };
    let eff_h = if src_h > 0 {
        src_h as usize
    } else {
        pixel_height
    };
    let cell_w = cell_px.0.max(1);
    let cell_h = cell_px.1.max(1);
    let cols_span = match columns {
        Some(c) => c,
        None if eff_w > 0 => eff_w.div_ceil(cell_w),
        None => 0,
    };
    let rows_span = match rows {
        Some(r) => r,
        None if eff_h > 0 => eff_h.div_ceil(cell_h),
        None => 0,
    };
    if cols_span == 0 && rows_span == 0 {
        None
    } else {
        Some((cols_span.max(1), rows_span.max(1)))
    }
}

pub(super) fn decompress_zlib(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    let limit = (MAX_IMAGE_PAYLOAD_BYTES as u64) + 1;
    decoder
        .by_ref()
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|_| "EINVAL:invalid zlib stream")?;
    if out.len() > MAX_IMAGE_PAYLOAD_BYTES {
        return Err("EFBIG:decompressed payload too large");
    }
    Ok(out)
}

pub(super) fn parse_safe_path(bytes: &[u8]) -> Result<PathBuf, &'static str> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("EINVAL:invalid path");
    }
    let s = std::str::from_utf8(bytes).map_err(|_| "EINVAL:non-utf8 path")?;
    let p = PathBuf::from(s);
    if !p.is_absolute() {
        return Err("EINVAL:path must be absolute");
    }
    Ok(p)
}

pub(super) fn is_allowed_kitty_temp_file(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    if !s.contains("tty-graphics-protocol") {
        return false;
    }
    let Ok(canon) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(tmp_dir) = std::fs::canonicalize(std::env::temp_dir()) else {
        return false;
    };
    canon.starts_with(&tmp_dir)
        || canon.starts_with(Path::new("/tmp"))
        || canon.starts_with(Path::new("/private/tmp"))
        || canon.starts_with(Path::new("/dev/shm"))
}

pub(super) fn read_regular_file_bounded(
    path: &Path,
    offset: usize,
    size: Option<usize>,
) -> Result<Vec<u8>, &'static str> {
    use std::io::{Seek, SeekFrom};

    let meta = std::fs::metadata(path).map_err(|_| "ENOENT:file not found")?;
    if !meta.is_file() {
        return Err("EINVAL:not a regular file");
    }
    let file_len = meta.len() as usize;
    if offset > file_len {
        return Err("EINVAL:offset past EOF");
    }
    let avail = file_len - offset;
    let to_read = size.unwrap_or(avail).min(avail);
    if to_read > MAX_LOCAL_TRANSFER_BYTES {
        return Err("EFBIG:file exceeds transfer limit");
    }
    let mut file = std::fs::File::open(path).map_err(|_| "EACCES:cannot open file")?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|_| "EIO:seek failed")?;
    }
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf).map_err(|_| "EIO:read failed")?;
    Ok(buf)
}

#[cfg(unix)]
pub(super) fn read_shared_memory_bounded(
    name_bytes: &[u8],
    offset: usize,
    size: Option<usize>,
) -> Result<Vec<u8>, &'static str> {
    use std::ffi::CString;
    use std::io::{Seek, SeekFrom};
    use std::os::unix::io::FromRawFd;

    if name_bytes.is_empty() || name_bytes.contains(&0) {
        return Err("EINVAL:invalid shm name");
    }
    let c_name = CString::new(name_bytes).map_err(|_| "EINVAL:invalid shm name")?;
    // SAFETY: `c_name` is a valid NUL-terminated C string; `shm_open` opens a POSIX shared memory object read-only.
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
    if fd < 0 {
        return Err("ENOENT:shm object not found");
    }
    // Always unlink the shm object once opened per Kitty spec so temporary shm objects don't leak.
    // SAFETY: `c_name` is a valid NUL-terminated C string.
    unsafe {
        libc::shm_unlink(c_name.as_ptr());
    }
    // SAFETY: `fd` is a valid, freshly opened file descriptor owned exclusively by us.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata().map_err(|_| "EIO:shm fstat failed")?;
    let shm_len = meta.len() as usize;
    if offset > shm_len {
        return Err("EINVAL:offset past shm end");
    }
    let avail = shm_len - offset;
    let to_read = size.unwrap_or(avail).min(avail);
    if to_read > MAX_LOCAL_TRANSFER_BYTES {
        return Err("EFBIG:shm exceeds transfer limit");
    }
    if offset > 0 {
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|_| "EIO:shm seek failed")?;
    }
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|_| "EIO:shm read failed")?;
    Ok(buf)
}

#[cfg(not(unix))]
pub(super) fn read_shared_memory_bounded(
    _name_bytes: &[u8],
    _offset: usize,
    _size: Option<usize>,
) -> Result<Vec<u8>, &'static str> {
    Err("ENOTSUP:shared memory transfer not supported on this platform")
}

/// Sniffs `(width, height)` in pixels from PNG, GIF, JPEG, or WebP headers without external crates.
pub fn sniff_image_dimensions(data: &[u8]) -> Option<(usize, usize)> {
    // PNG: 8-byte signature + IHDR chunk (width at 16..20, height at 20..24, big-endian u32)
    if data.len() >= 24 && &data[..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]) as usize;
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as usize;
        return (w > 0 && h > 0).then_some((w, h));
    }

    // GIF87a / GIF89a: width at 6..8, height at 8..10 (little-endian u16)
    if data.len() >= 10 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([data[6], data[7]]) as usize;
        let h = u16::from_le_bytes([data[8], data[9]]) as usize;
        return (w > 0 && h > 0).then_some((w, h));
    }

    // WebP: RIFF....WEBP + VP8X / VP8L / VP8 chunk
    if data.len() >= 30 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        match &data[12..16] {
            b"VP8X" => {
                let w = 1
                    + (u32::from(data[24])
                        | (u32::from(data[25]) << 8)
                        | (u32::from(data[26]) << 16)) as usize;
                let h = 1
                    + (u32::from(data[27])
                        | (u32::from(data[28]) << 8)
                        | (u32::from(data[29]) << 16)) as usize;
                return Some((w, h));
            }
            b"VP8L" if data[20] == 0x2F => {
                let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
                let w = ((bits & 0x3FFF) + 1) as usize;
                let h = (((bits >> 14) & 0x3FFF) + 1) as usize;
                return Some((w, h));
            }
            b"VP8 " if &data[23..26] == b"\x9d\x01\x2a" => {
                let w = (u16::from_le_bytes([data[26], data[27]]) & 0x3FFF) as usize;
                let h = (u16::from_le_bytes([data[28], data[29]]) & 0x3FFF) as usize;
                return (w > 0 && h > 0).then_some((w, h));
            }
            _ => {}
        }
    }

    // JPEG: SOI (FF D8) followed by marker segments until SOF0..SOF3/SOF5..SOF7/SOF9..SOF11/SOF13..SOF15
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2;
        while i + 3 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < data.len() && data[i] == 0xFF {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let marker = data[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
                continue;
            }
            if i + 2 > data.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > data.len() {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 7 {
                let h = u16::from_be_bytes([data[i + 3], data[i + 4]]) as usize;
                let w = u16::from_be_bytes([data[i + 5], data[i + 6]]) as usize;
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += seg_len;
        }
    }

    None
}

pub(super) fn filled_rgba(w: usize, h: usize, rgba: [u8; 4]) -> Vec<u8> {
    let total = w.saturating_mul(h);
    let mut buf = Vec::with_capacity(total.saturating_mul(4));
    for _ in 0..total {
        buf.extend_from_slice(&rgba);
    }
    buf
}

pub(super) fn raw_to_rgba(
    format: KittyImageFormat,
    data: &[u8],
    w: usize,
    h: usize,
) -> Option<Vec<u8>> {
    match format {
        KittyImageFormat::Rgba32 => {
            let needed = w.checked_mul(h)?.checked_mul(4)?;
            (data.len() >= needed).then(|| data[..needed].to_vec())
        }
        KittyImageFormat::Rgb24 => {
            let needed = w.checked_mul(h)?.checked_mul(3)?;
            if data.len() < needed {
                return None;
            }
            let mut out = Vec::with_capacity(w.saturating_mul(h).saturating_mul(4));
            for chunk in data[..needed].as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            Some(out)
        }
        KittyImageFormat::Png | KittyImageFormat::Encoded => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn composite_rgba_rect(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_x: usize,
    dst_y: usize,
    overwrite: bool,
) {
    if dst_x >= dst_w || dst_y >= dst_h {
        return;
    }
    let copy_w = src_w.min(dst_w - dst_x);
    let copy_h = src_h.min(dst_h - dst_y);
    for r in 0..copy_h {
        let sy = r;
        let dy = dst_y + r;
        for c in 0..copy_w {
            let si = (sy * src_w + c) * 4;
            let di = (dy * dst_w + (dst_x + c)) * 4;
            let sr = src[si];
            let sg = src[si + 1];
            let sb = src[si + 2];
            let sa = src[si + 3];
            if overwrite || sa == 255 {
                dst[di] = sr;
                dst[di + 1] = sg;
                dst[di + 2] = sb;
                dst[di + 3] = sa;
            } else if sa > 0 {
                let da = dst[di + 3] as u32;
                let sa32 = sa as u32;
                let inv_sa = 255 - sa32;
                let out_a = sa32 + (da * inv_sa + 127) / 255;
                if out_a > 0 {
                    let blend = |sc: u8, dc: u8| -> u8 {
                        let num = sc as u32 * sa32 * 255 + dc as u32 * da * inv_sa;
                        (num / (out_a * 255)).min(255) as u8
                    };
                    dst[di] = blend(sr, dst[di]);
                    dst[di + 1] = blend(sg, dst[di + 1]);
                    dst[di + 2] = blend(sb, dst[di + 2]);
                    dst[di + 3] = out_a.min(255) as u8;
                }
            }
        }
    }
}
