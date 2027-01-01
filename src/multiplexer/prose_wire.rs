//! Shared Writer (`prose-mode`) image collection, upload staging, and mode
//! helpers used by both the GUI multiplexer host and headless daemon.

use std::collections::HashMap;
use std::path::Path;

use sha2::{Digest as _, Sha256};

use super::protocol::{ErrorCode, MAX_UPLOAD_BYTES, UploadResponse};
use super::server::stage_upload_in_dir;

/// Whether `mode` is the Writer (`prose-mode`) major mode.
pub fn is_prose_major_mode(mode: &str) -> bool {
    let trimmed = mode.trim();
    trimmed.eq_ignore_ascii_case("prose-mode")
        || trimmed.eq_ignore_ascii_case("prose")
        || trimmed.eq_ignore_ascii_case("writer-mode")
        || trimmed.eq_ignore_ascii_case("writer")
}

/// Insert `(sha, bytes)` into a bounded content-addressed blob cache, clearing
/// the cache first when inserting a new entry would reach `cap`.
pub fn insert_blob_bounded(
    blobs: &mut HashMap<String, Vec<u8>>,
    sha: String,
    bytes: Vec<u8>,
    cap: usize,
) {
    if blobs.len() >= cap && !blobs.contains_key(&sha) {
        blobs.clear();
    }
    blobs.entry(sha).or_insert(bytes);
}

/// Collect content-addressed image blobs referenced by Markdown image blocks
/// in a Writer (`prose-mode`) buffer and register them in `blobs`.
pub fn collect_prose_images(
    text: &str,
    doc_path: Option<&Path>,
    blobs: &mut HashMap<String, Vec<u8>>,
    blob_cap: usize,
) -> HashMap<String, String> {
    let mut prose_images = HashMap::new();
    let parsed = crate::prose::parse::parse_markdown(text);
    for block in parsed.blocks {
        let crate::prose::parse::ProseBlock::Image { src, .. } = block else {
            continue;
        };
        if prose_images.contains_key(&src) {
            continue;
        }
        let Some(resolved) = crate::prose::image::resolve_image_path(doc_path, &src) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_UPLOAD_BYTES as u64 {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&resolved) {
            let sha = crate::util::hex_encode(Sha256::digest(&bytes));
            insert_blob_bounded(blobs, sha.clone(), bytes, blob_cap);
            prose_images.insert(src, sha);
        }
    }
    prose_images
}

/// Validate an uploaded Writer image's size and format, then either place it
/// beside `doc_path` (in `asset_dir`) or stage it inside `uploads_dir` when
/// the buffer is unsaved.
pub fn validate_and_place_buffer_image(
    doc_path: Option<&Path>,
    asset_dir: &str,
    uploads_dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, (ErrorCode, String)> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err((
            ErrorCode::PayloadTooLarge,
            format!("upload exceeds {MAX_UPLOAD_BYTES} byte limit"),
        ));
    }
    if !crate::prose::image::is_supported_image_path(Path::new(filename)) {
        return Err((
            ErrorCode::InvalidRequest,
            format!("unsupported image format: {filename}"),
        ));
    }
    if let Some(path) = doc_path {
        let placed = crate::prose::image::place_image_beside_doc(path, asset_dir, filename, bytes)
            .map_err(|e| (ErrorCode::Internal, e))?;
        Ok(UploadResponse {
            path: placed.abs_path.to_string_lossy().into_owned(),
            size: bytes.len(),
            sha256: placed.sha256,
            markdown_src: Some(placed.markdown_src),
            staged: false,
        })
    } else {
        stage_upload_in_dir(uploads_dir, filename, bytes)
    }
}
