//! Kitty Graphics Protocol (`ESC _ G key=val,...;base64 ESC \`) parser, chunked transfer
//! reassembly, zlib decompression (`o=z`), local file/temp/shm transfers (`t=f/t/s`),
//! image store, and viewport placement tracking (shared with iTerm2 `OSC 1337` images).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::read::ZlibDecoder;

use crate::base64;

/// Maximum raw or decompressed payload accepted for a single image (64 MiB zip-bomb cap).
const MAX_IMAGE_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Maximum file / shared-memory transfer read size (32 MiB).
const MAX_LOCAL_TRANSFER_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of extra animation frames stored per image.
const MAX_ANIMATION_FRAMES: usize = 128;
/// Maximum animation canvas pixel dimension (guards against OOM).
const MAX_ANIMATION_DIM: usize = 4096;
/// Default frame gap in milliseconds when `z=0` on an active animation frame.
const DEFAULT_FRAME_GAP_MS: u64 = 40;

/// Playback state of an animated [`KittyImage`] (`a=a,s=1|2|3`).
mod io;
mod parser;
mod store;

pub use io::sniff_image_dimensions;
pub use parser::KittyGraphicsCommand;
pub use store::KittyGraphicsStore;

use io::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KittyAnimationState {
    /// `s=1`: stopped on root frame 1.
    #[default]
    Stopped = 1,
    /// `s=2`: loading (plays frames once available without looping yet).
    Loading = 2,
    /// `s=3`: actively playing and looping according to `loop_limit`.
    Running = 3,
}

/// One extra animation frame (`frame_number >= 2`) of a [`KittyImage`], stored as RGBA32.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyAnimationFrame {
    /// 1-based frame number (`2..=N`; frame 1 is the root [`KittyImage::data`]).
    pub frame_number: u32,
    pub width: usize,
    pub height: usize,
    /// RGBA8888 pixel buffer (`width * height * 4` bytes).
    pub data: Arc<Vec<u8>>,
    /// Frame display duration in milliseconds (`< 0` = gapless / skip, `0` = default 40ms).
    pub gap_ms: i32,
}

/// Pixel / container format for stored terminal images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum KittyImageFormat {
    Rgb24 = 24,
    Rgba32 = 32,
    Png = 100,
    /// Encoded raster image container (PNG, JPEG, GIF, WebP — e.g. from iTerm2 `OSC 1337`).
    Encoded = 101,
}

impl KittyImageFormat {
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            24 => Some(Self::Rgb24),
            32 => Some(Self::Rgba32),
            100 => Some(Self::Png),
            _ => None,
        }
    }
}

/// Kitty Graphics transmission medium (`t=d|f|t|s`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KittyTransmissionMedium {
    /// Direct inline base64 data (`t=d`, default).
    #[default]
    Direct,
    /// Regular local file path (`t=f`).
    File,
    /// Temporary local file unlinked after reading (`t=t`, path must contain `tty-graphics-protocol`).
    TempFile,
    /// POSIX shared memory object unlinked after reading (`t=s`).
    SharedMemory,
}

/// Decoded or container-encoded image stored in [`KittyGraphicsStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyImage {
    pub id: u32,
    /// Optional Kitty client image number (`I=`).
    pub image_number: u32,
    pub format: KittyImageFormat,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub data: Arc<Vec<u8>>,
    /// Monotonic revision bumped whenever this image id is uploaded, replaced, or steps frames.
    pub revision: u64,
    /// Additional animation frames (`frame_number >= 2`); empty for static images.
    pub frames: Vec<KittyAnimationFrame>,
    /// Display duration of root frame 1 in milliseconds (`0` = default 40ms when animating).
    pub root_gap_ms: i32,
    /// Current animation playback state (`Stopped`, `Loading`, `Running`).
    pub animation_state: KittyAnimationState,
    /// 0-based active frame index (`0` = root frame 1, `k >= 1` = `frames[k - 1]`).
    pub current_frame: usize,
    /// Kitty `v=` loop control (`0`/`1` = infinite loops when running, `n > 1` = `n - 1` loops).
    pub loop_limit: u32,
    /// Number of completed animation loops since playback started.
    pub loops_completed: u32,
    /// Milliseconds elapsed on the current frame.
    pub elapsed_ms: u64,
}

impl KittyImage {
    /// Returns `(format, pixel_width, pixel_height, bytes)` for the currently displayed frame.
    pub fn active_frame_data(&self) -> (KittyImageFormat, usize, usize, &[u8]) {
        if self.current_frame > 0
            && let Some(frame) = self.frames.get(self.current_frame - 1)
        {
            return (
                KittyImageFormat::Rgba32,
                frame.width,
                frame.height,
                frame.data.as_slice(),
            );
        }
        (
            self.format,
            self.pixel_width,
            self.pixel_height,
            self.data.as_slice(),
        )
    }

    /// Total number of frames (`1` for static images, `1 + frames.len()` for animated images).
    pub fn total_frames(&self) -> usize {
        1 + self.frames.len()
    }

    /// Effective gap duration in milliseconds for 0-based `frame_idx`.
    fn frame_gap_ms(&self, frame_idx: usize) -> Option<u64> {
        let raw = if frame_idx == 0 {
            self.root_gap_ms
        } else {
            self.frames.get(frame_idx - 1)?.gap_ms
        };
        if raw < 0 {
            None
        } else if raw == 0 {
            Some(DEFAULT_FRAME_GAP_MS)
        } else {
            Some(raw as u64)
        }
    }

    /// Extracts RGBA8888 pixels for 1-based `frame_num` (`1` = root, `>= 2` = extra frame).
    fn frame_rgba_copy(&self, frame_num: usize) -> Option<(usize, usize, Vec<u8>)> {
        if frame_num <= 1 {
            let (w, h) = (self.pixel_width, self.pixel_height);
            if w == 0 || h == 0 || w > MAX_ANIMATION_DIM || h > MAX_ANIMATION_DIM {
                return None;
            }
            let pixels = raw_to_rgba(self.format, &self.data, w, h)?;
            return Some((w, h, pixels));
        }
        let frame = self.frames.get(frame_num - 2)?;
        Some((frame.width, frame.height, frame.data.as_ref().clone()))
    }
}

/// Active placement of a [`KittyImage`] onto a terminal grid cell position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyImagePlacement {
    pub image_id: u32,
    pub placement_id: u32,
    /// Absolute line index on primary screen (`scrollback.len() + cursor.row`), or
    /// viewport row on alternate screen.
    pub row: usize,
    pub col: usize,
    pub columns: Option<usize>,
    pub rows: Option<usize>,
    pub z_index: i32,
    /// Source rectangle crop in image pixels (`src_w == 0` or `src_h == 0` means uncropped).
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    /// Sub-cell pixel offset within the anchor cell (`X=`, `Y=`).
    pub cell_x_offset: u32,
    pub cell_y_offset: u32,
    /// `true` for virtual Unicode placeholder placements (`U=1`), which are rendered only
    /// where matching `U+10EEEE` cells appear on the grid.
    pub is_virtual: bool,
    pub is_alternate_screen: bool,
    /// Primary scrollback eviction count at placement time so scrolled-off placements
    /// stay anchored to their logical line even after the ring buffer wraps.
    pub evicted_base: usize,
}

/// Outcome of executing a graphics placement command.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GraphicsCommandOutcome {
    /// Optional Kitty protocol response bytes to write back to the PTY.
    pub reply: Option<String>,
    /// Optional `(cols_span, rows_span)` cursor advance when placement moved the cursor (`C != 1`).
    pub cursor_advance: Option<(usize, usize)>,
}
