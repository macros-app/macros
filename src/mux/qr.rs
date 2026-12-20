//! Pure-Rust QR code → crisp PNG rasterizer for the `*mux*` pairing UI.
//!
//! Uses `qrcode` (MIT/Apache-2.0) + Macros' existing `image` PNG encoder so
//! `*mux*` can display a sharp inline QR image via `set-line-image` rather
//! than fragile Unicode half-blocks.

use std::io::Cursor;
use std::path::Path;

use image::{GrayImage, ImageFormat, Luma};
use qrcode::{Color, EcLevel, QrCode};

/// Quiet-zone border in QR modules (standard QR spec requires >= 4).
const QUIET_MODULES: usize = 4;
/// Pixel scale per QR module (sharp integer upscaling, ~220–260 px square).
const MODULE_PX: usize = 6;

/// Encode `payload` as a crisp monochrome PNG byte buffer.
pub fn render_qr_png_bytes(payload: &str) -> Result<Vec<u8>, String> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M)
        .map_err(|e| format!("QR encode failed: {e}"))?;
    let modules = code.width();
    let total_modules = modules + QUIET_MODULES * 2;
    let img_px = (total_modules * MODULE_PX) as u32;

    let mut img = GrayImage::from_pixel(img_px, img_px, Luma([255u8]));
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx, my)] == Color::Dark {
                let x0 = ((mx + QUIET_MODULES) * MODULE_PX) as u32;
                let y0 = ((my + QUIET_MODULES) * MODULE_PX) as u32;
                for dy in 0..MODULE_PX as u32 {
                    for dx in 0..MODULE_PX as u32 {
                        img.put_pixel(x0 + dx, y0 + dy, Luma([0u8]));
                    }
                }
            }
        }
    }

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("QR PNG encode failed: {e}"))?;
    Ok(out.into_inner())
}

/// Write a crisp monochrome QR code PNG for `payload` atomically to `path`.
pub fn write_qr_png(payload: &str, path: &Path) -> Result<(), String> {
    let bytes = render_qr_png_bytes(payload)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create QR dir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("png.tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_crisp_png_for_pairing_uri() {
        let uri = "macros+pair://macros-mbp.tail-scale.ts.net?code=K7M4-Q9PX";
        let png = render_qr_png_bytes(uri).unwrap();
        // PNG magic signature
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png).unwrap();
        assert_eq!(decoded.width(), decoded.height());
        assert!(decoded.width() >= 150, "expected crisp QR >= 150px");
    }
}
