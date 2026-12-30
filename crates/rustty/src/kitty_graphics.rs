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

/// Cap on the reassembled base64 of one chunked upload (32 MiB ≈ 24 MiB
/// decoded). The VT parser already caps a single APC payload at 16 MiB, so any
/// legitimate image fits; a client dribbling endless `m=1` chunks hits this and
/// the transfer is abandoned instead of growing the buffer forever.
const MAX_PENDING_BASE64_CHARS: usize = 32 << 20;

/// Cap on the sum of decoded image bytes kept in the store (256 MiB). New
/// uploads evict the oldest images (lowest revision) to make room.
const MAX_TOTAL_IMAGE_BYTES: usize = 256 << 20;

/// Cap on stored image ids. Oldest uploads are evicted with the same rule as
/// the byte budget.
const MAX_IMAGES: usize = 64;

/// Cap on active placements. Pushing past the cap drops the oldest placement.
const MAX_PLACEMENTS: usize = 4096;

/// Playback state of an animated [`KittyImage`] (`a=a,s=1|2|3`).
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

/// Manages chunked Kitty Graphics Protocol uploads, decoded images, and active viewport placements
/// (also backing iTerm2 `OSC 1337` inline images).
///
/// Every store is bounded: terminal output is attacker-influenced (any program
/// running in the pane, or a remote multiplexer peer's forwarded output), so a
/// runaway client must not be able to exhaust editor memory. See
/// [`MAX_PENDING_BASE64_CHARS`], [`MAX_TOTAL_IMAGE_BYTES`], [`MAX_IMAGES`] and
/// [`MAX_PLACEMENTS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyGraphicsStore {
    pub images: HashMap<u32, KittyImage>,
    pub placements: Vec<KittyImagePlacement>,
    /// Whether local file (`t=f`), temp-file (`t=t`), and shared-memory (`t=s`) transfers are allowed.
    pub allow_local_transfers: bool,
    next_auto_id: u32,
    next_revision: u64,
    pending_command: Option<KittyGraphicsCommand>,
    pending_base64: String,
}

impl Default for KittyGraphicsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl KittyGraphicsStore {
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            placements: Vec::new(),
            // Secure default: `t=f`/`t=t`/`t=s` local transfers are opt-in. Terminal
            // output is untrusted (any pane program can emit these sequences), and in
            // the multiplexer the host reads files on behalf of remote peers.
            allow_local_transfers: false,
            next_auto_id: 1,
            next_revision: 1,
            pending_command: None,
            pending_base64: String::new(),
        }
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.pending_command = None;
        self.pending_base64.clear();
    }

    /// Processes a Kitty graphics command on the primary screen and returns an optional response.
    pub fn process(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
    ) -> Option<String> {
        self.process_on_screen(cmd, cursor_row, cursor_col, false, 0)
    }

    /// Processes a Kitty graphics command, tagging placements with screen & scrollback anchor.
    pub fn process_on_screen(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
    ) -> Option<String> {
        self.process_with_metrics(
            cmd,
            cursor_row,
            cursor_col,
            is_alternate_screen,
            evicted_base,
            (8, 16),
        )
        .reply
    }

    /// Processes a Kitty graphics command with cell pixel metrics, returning both the optional
    /// PTY reply and any cursor advance `(cols_span, rows_span)`.
    pub fn process_with_metrics(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
        cell_px: (usize, usize),
    ) -> GraphicsCommandOutcome {
        // Chunked transfer reassembly (`m=1` ... `m=0`) before base64 decoding.
        if self.pending_command.is_some() || cmd.more_chunks {
            if self.pending_command.is_none() {
                self.pending_base64 = cmd.base64_payload.clone();
                self.pending_command = Some(cmd.clone());
            } else {
                self.pending_base64.push_str(&cmd.base64_payload);
            }
            if self.pending_base64.len() > MAX_PENDING_BASE64_CHARS {
                // Over-budget transfer: abandon it rather than grow without
                // bound. A later `m=1` simply starts a fresh (capped) transfer.
                self.pending_command = None;
                self.pending_base64.clear();
                return GraphicsCommandOutcome::default();
            }
            if cmd.more_chunks {
                return GraphicsCommandOutcome::default();
            }
            let Some(base) = self.pending_command.take() else {
                return GraphicsCommandOutcome::default();
            };
            let combined = std::mem::take(&mut self.pending_base64);
            let decoded = base64::decode(combined.as_bytes()).unwrap_or_default();
            return self.execute_complete(
                &base,
                decoded,
                cursor_row,
                cursor_col,
                is_alternate_screen,
                evicted_base,
                cell_px,
            );
        }

        let decoded = if cmd.base64_payload.is_empty() {
            Vec::new()
        } else {
            base64::decode(cmd.base64_payload.as_bytes()).unwrap_or_default()
        };
        self.execute_complete(
            &cmd,
            decoded,
            cursor_row,
            cursor_col,
            is_alternate_screen,
            evicted_base,
            cell_px,
        )
    }

    /// Inserts an already-decoded encoded image (e.g. from iTerm2 `OSC 1337` or Sixel)
    /// and creates an immediate placement at `(cursor_row, cursor_col)`.
    #[allow(clippy::too_many_arguments)]
    pub fn place_inline_image(
        &mut self,
        format: KittyImageFormat,
        data: Vec<u8>,
        pixel_width: usize,
        pixel_height: usize,
        cursor_row: usize,
        cursor_col: usize,
        columns: Option<usize>,
        rows: Option<usize>,
        is_alternate_screen: bool,
        evicted_base: usize,
    ) -> u32 {
        let (pw, ph) = if pixel_width > 0 && pixel_height > 0 {
            (pixel_width, pixel_height)
        } else {
            sniff_image_dimensions(&data).unwrap_or((pixel_width, pixel_height))
        };
        let id = self.alloc_auto_id();
        let rev = self.alloc_revision();
        let stored = self.insert_image_bounded(
            id,
            KittyImage {
                id,
                image_number: 0,
                format,
                pixel_width: pw,
                pixel_height: ph,
                data: Arc::new(data),
                revision: rev,
                frames: Vec::new(),
                root_gap_ms: 0,
                animation_state: KittyAnimationState::Stopped,
                current_frame: 0,
                loop_limit: 0,
                loops_completed: 0,
                elapsed_ms: 0,
            },
        );
        if !stored {
            // Individually over-budget image: dropped instead of stored.
            return id;
        }
        self.push_or_replace_placement(KittyImagePlacement {
            image_id: id,
            placement_id: 0,
            row: cursor_row,
            col: cursor_col,
            columns,
            rows,
            z_index: 0,
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            cell_x_offset: 0,
            cell_y_offset: 0,
            is_virtual: false,
            is_alternate_screen,
            evicted_base,
        });
        id
    }

    /// Advances all actively playing Kitty animations by `delta_ms` milliseconds.
    /// Returns `true` if any image stepped to a different frame.
    pub fn tick_animations(&mut self, delta_ms: u64) -> bool {
        if delta_ms == 0 {
            return false;
        }
        let mut changed = false;
        let mut next_rev = self.next_revision;
        for img in self.images.values_mut() {
            if img.frames.is_empty() || img.animation_state == KittyAnimationState::Stopped {
                continue;
            }
            let total = img.total_frames();
            let gap = img.frame_gap_ms(img.current_frame).unwrap_or(0);
            img.elapsed_ms = img.elapsed_ms.saturating_add(delta_ms);
            if img.elapsed_ms < gap {
                continue;
            }
            img.elapsed_ms = 0;

            // Step forward (skipping gapless negative-gap frames if any, bounded by `total`).
            let mut next_idx = img.current_frame;
            let mut stepped = false;
            for _ in 0..total {
                if next_idx + 1 < total {
                    next_idx += 1;
                } else {
                    if img.animation_state == KittyAnimationState::Loading {
                        // Loading mode pauses on the final loaded frame without looping.
                        break;
                    }
                    // Running mode: check loop limit (`0` or `1` = infinite, `n > 1` = `n - 1` loops).
                    if img.loop_limit > 1 {
                        img.loops_completed = img.loops_completed.saturating_add(1);
                        if img.loops_completed >= img.loop_limit - 1 {
                            img.animation_state = KittyAnimationState::Stopped;
                            break;
                        }
                    }
                    next_idx = 0;
                }
                if img.frame_gap_ms(next_idx).is_some() {
                    stepped = true;
                    break;
                }
            }
            if stepped && next_idx != img.current_frame {
                img.current_frame = next_idx;
                img.revision = next_rev;
                next_rev = next_rev.wrapping_add(1).max(1);
                changed = true;
            }
        }
        self.next_revision = next_rev;
        changed
    }

    /// Returns the shortest delay in milliseconds until the next active animation frame tick,
    /// or `None` if no animations are currently running.
    pub fn next_animation_delay_ms(&self) -> Option<u64> {
        let mut min_delay: Option<u64> = None;
        for img in self.images.values() {
            if img.frames.is_empty() || img.animation_state == KittyAnimationState::Stopped {
                continue;
            }
            if img.animation_state == KittyAnimationState::Loading
                && img.current_frame + 1 >= img.total_frames()
            {
                continue;
            }
            let gap = img
                .frame_gap_ms(img.current_frame)
                .unwrap_or(DEFAULT_FRAME_GAP_MS);
            let rem = gap.saturating_sub(img.elapsed_ms).max(1);
            min_delay = Some(min_delay.map_or(rem, |m| m.min(rem)));
        }
        min_delay
    }

    /// Insert an image, evicting the oldest uploads (lowest revision) when the
    /// count or byte budget would be exceeded. An individually over-budget
    /// image is dropped instead of inserted (the invariant is local, not
    /// dependent on the parser's payload cap). Evicted images' placements are
    /// dropped with them, so no placement references a missing image. Returns
    /// whether the image was stored.
    fn insert_image_bounded(&mut self, id: u32, image: KittyImage) -> bool {
        if image.data.len() > MAX_TOTAL_IMAGE_BYTES {
            return false;
        }
        self.images.insert(id, image);
        loop {
            let total: usize = self.images.values().map(|i| i.data.len()).sum();
            if self.images.len() <= MAX_IMAGES && total <= MAX_TOTAL_IMAGE_BYTES {
                break;
            }
            // Evict the lowest-revision (oldest) image; the new image is
            // always within budget on its own, so this loop terminates with
            // it still present.
            let oldest = self
                .images
                .values()
                .min_by_key(|i| i.revision)
                .map(|i| i.id)
                .expect("bounded store evicted from an empty store");
            if oldest == id {
                break;
            }
            self.images.remove(&oldest);
            self.placements.retain(|p| p.image_id != oldest);
        }
        true
    }

    fn alloc_auto_id(&mut self) -> u32 {
        loop {
            let id = self.next_auto_id;
            self.next_auto_id = self.next_auto_id.wrapping_add(1).max(1);
            if !self.images.contains_key(&id) {
                return id;
            }
        }
    }

    fn alloc_revision(&mut self) -> u64 {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        rev
    }

    fn resolve_image_id(&self, cmd: &KittyGraphicsCommand) -> Option<u32> {
        if cmd.image_id != 0 {
            return Some(cmd.image_id);
        }
        if cmd.image_number != 0 {
            return self
                .images
                .values()
                .filter(|img| img.image_number == cmd.image_number)
                .max_by_key(|img| img.revision)
                .map(|img| img.id);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_complete(
        &mut self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
        cell_px: (usize, usize),
    ) -> GraphicsCommandOutcome {
        let format_reply = |id: u32, num: u32, p: u32, status: &str| -> String {
            let mut hdr = String::new();
            if id != 0 {
                hdr.push_str(&format!("i={id}"));
            }
            if num != 0 {
                if !hdr.is_empty() {
                    hdr.push(',');
                }
                hdr.push_str(&format!("I={num}"));
            }
            if p != 0 {
                if !hdr.is_empty() {
                    hdr.push(',');
                }
                hdr.push_str(&format!("p={p}"));
            }
            if hdr.is_empty() {
                hdr.push_str("i=1");
            }
            format!("\x1b_G{hdr};{status}\x1b\\")
        };

        match cmd.action {
            'q' => {
                let id = if cmd.image_id != 0 { cmd.image_id } else { 1 };
                GraphicsCommandOutcome {
                    reply: (cmd.quiet == 0)
                        .then(|| format_reply(id, cmd.image_number, cmd.placement_id, "OK")),
                    cursor_advance: None,
                }
            }
            't' | 'T' => {
                let raw_bytes = match self.load_transmission_payload(cmd, decoded_payload) {
                    Ok(bytes) => bytes,
                    Err(err_code) => {
                        let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet < 2)
                            .then(|| {
                                format_reply(
                                    cmd.image_id,
                                    cmd.image_number,
                                    cmd.placement_id,
                                    err_code,
                                )
                            });
                        return GraphicsCommandOutcome {
                            reply,
                            cursor_advance: None,
                        };
                    }
                };

                let final_bytes = match cmd.compression {
                    None => raw_bytes,
                    Some('z') => match decompress_zlib(&raw_bytes) {
                        Ok(b) => b,
                        Err(err_code) => {
                            let reply = ((cmd.image_id != 0 || cmd.image_number != 0)
                                && cmd.quiet < 2)
                                .then(|| {
                                    format_reply(
                                        cmd.image_id,
                                        cmd.image_number,
                                        cmd.placement_id,
                                        err_code,
                                    )
                                });
                            return GraphicsCommandOutcome {
                                reply,
                                cursor_advance: None,
                            };
                        }
                    },
                    Some(_) => {
                        let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet < 2)
                            .then(|| {
                                format_reply(
                                    cmd.image_id,
                                    cmd.image_number,
                                    cmd.placement_id,
                                    "EINVAL:unsupported compression",
                                )
                            });
                        return GraphicsCommandOutcome {
                            reply,
                            cursor_advance: None,
                        };
                    }
                };

                let (pw, ph) = if cmd.pixel_width > 0 && cmd.pixel_height > 0 {
                    (cmd.pixel_width, cmd.pixel_height)
                } else if matches!(
                    cmd.format,
                    KittyImageFormat::Png | KittyImageFormat::Encoded
                ) {
                    sniff_image_dimensions(&final_bytes)
                        .unwrap_or((cmd.pixel_width, cmd.pixel_height))
                } else {
                    (cmd.pixel_width, cmd.pixel_height)
                };

                let assigned_id = if cmd.image_id != 0 {
                    cmd.image_id
                } else {
                    self.alloc_auto_id()
                };
                let rev = self.alloc_revision();
                let stored = self.insert_image_bounded(
                    assigned_id,
                    KittyImage {
                        id: assigned_id,
                        image_number: cmd.image_number,
                        format: cmd.format,
                        pixel_width: pw,
                        pixel_height: ph,
                        data: Arc::new(final_bytes),
                        revision: rev,
                        frames: Vec::new(),
                        root_gap_ms: 0,
                        animation_state: KittyAnimationState::Stopped,
                        current_frame: 0,
                        loop_limit: 0,
                        loops_completed: 0,
                        elapsed_ms: 0,
                    },
                );

                let mut cursor_advance = None;
                if cmd.action == 'T' && stored {
                    self.push_or_replace_placement(KittyImagePlacement {
                        image_id: assigned_id,
                        placement_id: cmd.placement_id,
                        row: cursor_row,
                        col: cursor_col,
                        columns: cmd.columns,
                        rows: cmd.rows,
                        z_index: cmd.z_index,
                        src_x: cmd.src_x,
                        src_y: cmd.src_y,
                        src_w: cmd.src_w,
                        src_h: cmd.src_h,
                        cell_x_offset: cmd.cell_x_offset,
                        cell_y_offset: cmd.cell_y_offset,
                        is_virtual: cmd.is_virtual,
                        is_alternate_screen,
                        evicted_base,
                    });
                    if !cmd.do_not_move_cursor && !cmd.is_virtual {
                        cursor_advance = compute_placement_cell_span(
                            pw,
                            ph,
                            cmd.src_w,
                            cmd.src_h,
                            cmd.columns,
                            cmd.rows,
                            cell_px,
                        );
                    }
                }
                if cmd.action == 'T' && !stored {
                    // The image was dropped as over-budget; don't answer OK.
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| {
                            format_reply(
                                assigned_id,
                                cmd.image_number,
                                cmd.placement_id,
                                "ERROR:image exceeds the terminal's memory budget",
                            )
                        }),
                        cursor_advance: None,
                    };
                }
                // Per the Kitty Graphics Protocol spec, terminals must not send
                // a response when the client supplied neither `i=` nor `I=`.
                let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet == 0)
                    .then(|| format_reply(assigned_id, cmd.image_number, cmd.placement_id, "OK"));
                GraphicsCommandOutcome {
                    reply,
                    cursor_advance,
                }
            }
            'p' => {
                let Some(target_id) = self.resolve_image_id(cmd) else {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| {
                            format_reply(
                                cmd.image_id,
                                cmd.image_number,
                                cmd.placement_id,
                                "ENOENT:image not found",
                            )
                        }),
                        cursor_advance: None,
                    };
                };
                let Some(img) = self.images.get(&target_id) else {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| {
                            format_reply(
                                target_id,
                                cmd.image_number,
                                cmd.placement_id,
                                "ENOENT:image not found",
                            )
                        }),
                        cursor_advance: None,
                    };
                };
                let (pw, ph) = (img.pixel_width, img.pixel_height);
                self.push_or_replace_placement(KittyImagePlacement {
                    image_id: target_id,
                    placement_id: cmd.placement_id,
                    row: cursor_row,
                    col: cursor_col,
                    columns: cmd.columns,
                    rows: cmd.rows,
                    z_index: cmd.z_index,
                    src_x: cmd.src_x,
                    src_y: cmd.src_y,
                    src_w: cmd.src_w,
                    src_h: cmd.src_h,
                    cell_x_offset: cmd.cell_x_offset,
                    cell_y_offset: cmd.cell_y_offset,
                    is_virtual: cmd.is_virtual,
                    is_alternate_screen,
                    evicted_base,
                });
                let cursor_advance = if !cmd.do_not_move_cursor && !cmd.is_virtual {
                    compute_placement_cell_span(
                        pw,
                        ph,
                        cmd.src_w,
                        cmd.src_h,
                        cmd.columns,
                        cmd.rows,
                        cell_px,
                    )
                } else {
                    None
                };
                let reply = (cmd.quiet == 0)
                    .then(|| format_reply(target_id, cmd.image_number, cmd.placement_id, "OK"));
                GraphicsCommandOutcome {
                    reply,
                    cursor_advance,
                }
            }
            'f' => self.execute_transmit_frame(cmd, decoded_payload),
            'a' => self.execute_animate_control(cmd),
            'c' => self.execute_compose_frame(cmd),
            'd' => {
                self.execute_delete(cmd, cursor_row, cursor_col, is_alternate_screen);
                GraphicsCommandOutcome::default()
            }
            _ => GraphicsCommandOutcome::default(),
        }
    }

    /// `a=f`: Transmit or edit an animation frame on an existing image.
    fn execute_transmit_frame(
        &mut self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
    ) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={};ENOENT:image not found\x1b\\", cmd.image_id)),
                cursor_advance: None,
            };
        };
        if !self.images.contains_key(&target_id) {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        }

        let raw_bytes = match self.load_transmission_payload(cmd, decoded_payload) {
            Ok(b) => b,
            Err(err) => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| format!("\x1b_Gi={target_id};{err}\x1b\\")),
                    cursor_advance: None,
                };
            }
        };
        let final_bytes = match cmd.compression {
            None => raw_bytes,
            Some('z') => match decompress_zlib(&raw_bytes) {
                Ok(b) => b,
                Err(err) => {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| format!("\x1b_Gi={target_id};{err}\x1b\\")),
                        cursor_advance: None,
                    };
                }
            },
            Some(_) => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| {
                        format!("\x1b_Gi={target_id};EINVAL:unsupported compression\x1b\\")
                    }),
                    cursor_advance: None,
                };
            }
        };

        let rev = self.alloc_revision();
        let img = self.images.get_mut(&target_id).unwrap();
        let canvas_w = img.pixel_width.max(cmd.pixel_width).min(MAX_ANIMATION_DIM);
        let canvas_h = img
            .pixel_height
            .max(cmd.pixel_height)
            .min(MAX_ANIMATION_DIM);
        if canvas_w == 0 || canvas_h == 0 {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};EINVAL:zero frame dimensions\x1b\\")),
                cursor_advance: None,
            };
        }

        let frame_w = if cmd.pixel_width > 0 {
            cmd.pixel_width.min(MAX_ANIMATION_DIM)
        } else {
            canvas_w
        };
        let frame_h = if cmd.pixel_height > 0 {
            cmd.pixel_height.min(MAX_ANIMATION_DIM)
        } else {
            canvas_h
        };
        let src_rgba = match raw_to_rgba(cmd.format, &final_bytes, frame_w, frame_h) {
            Some(px) => px,
            None => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2)
                        .then(|| format!("\x1b_Gi={target_id};EINVAL:invalid frame data\x1b\\")),
                    cursor_advance: None,
                };
            }
        };

        // Background color (`Y` holds 32-bit RGBA color on `a=f` per Kitty spec), base frame (`c=`),
        // edit target (`r=`), composition mode (`X=0` alpha blend, `X=1` overwrite).
        let base_frame_num = cmd.columns.unwrap_or(0);
        let edit_frame_num = cmd.rows.unwrap_or(0);
        let overwrite = cmd.cell_x_offset == 1;
        let bg_rgba = cmd.cell_y_offset.to_be_bytes();

        let mut dst_buf = if edit_frame_num > 0 {
            img.frame_rgba_copy(edit_frame_num)
                .map(|(_, _, b)| b)
                .unwrap_or_else(|| filled_rgba(canvas_w, canvas_h, bg_rgba))
        } else if base_frame_num > 0 {
            img.frame_rgba_copy(base_frame_num)
                .map(|(_, _, b)| b)
                .unwrap_or_else(|| filled_rgba(canvas_w, canvas_h, bg_rgba))
        } else {
            filled_rgba(canvas_w, canvas_h, bg_rgba)
        };
        if dst_buf.len() != canvas_w * canvas_h * 4 {
            dst_buf = filled_rgba(canvas_w, canvas_h, bg_rgba);
        }

        composite_rgba_rect(
            &mut dst_buf,
            canvas_w,
            canvas_h,
            &src_rgba,
            frame_w,
            frame_h,
            cmd.src_x as usize,
            cmd.src_y as usize,
            overwrite,
        );

        let frame_num_out: u32;
        if edit_frame_num == 1 {
            img.format = KittyImageFormat::Rgba32;
            img.pixel_width = canvas_w;
            img.pixel_height = canvas_h;
            img.data = Arc::new(dst_buf);
            if cmd.z_index != 0 {
                img.root_gap_ms = cmd.z_index;
            }
            frame_num_out = 1;
        } else if edit_frame_num >= 2 && edit_frame_num - 2 < img.frames.len() {
            let f = &mut img.frames[edit_frame_num - 2];
            f.width = canvas_w;
            f.height = canvas_h;
            f.data = Arc::new(dst_buf);
            if cmd.z_index != 0 {
                f.gap_ms = cmd.z_index;
            }
            frame_num_out = f.frame_number;
        } else {
            if img.frames.len() >= MAX_ANIMATION_FRAMES {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| {
                        format!("\x1b_Gi={target_id};ENOSPC:animation frame limit reached\x1b\\")
                    }),
                    cursor_advance: None,
                };
            }
            frame_num_out = (img.frames.len() + 2) as u32;
            img.frames.push(KittyAnimationFrame {
                frame_number: frame_num_out,
                width: canvas_w,
                height: canvas_h,
                data: Arc::new(dst_buf),
                gap_ms: cmd.z_index,
            });
        }
        img.revision = rev;

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0)
                .then(|| format!("\x1b_Gi={target_id},r={frame_num_out};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    /// `a=a`: Animation playback control (`s=1|2|3`, `v=loops`, `r=frame,z=gap`, `c=current_frame`).
    fn execute_animate_control(&mut self, cmd: &KittyGraphicsCommand) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome::default();
        };
        let rev = self.alloc_revision();
        let Some(img) = self.images.get_mut(&target_id) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        };

        // Update frame gap (`r=frame, z=gap_ms`).
        if let Some(frame_num) = cmd.rows
            && cmd.z_index != 0
        {
            if frame_num == 1 {
                img.root_gap_ms = cmd.z_index;
            } else if frame_num >= 2
                && let Some(f) = img.frames.get_mut(frame_num - 2)
            {
                f.gap_ms = cmd.z_index;
            }
        }

        // Loop count (`v=`).
        if cmd.pixel_height > 0 {
            img.loop_limit = cmd.pixel_height as u32;
        }

        // Jump to specific 1-based current frame (`c=`).
        if let Some(cur_1based) = cmd.columns {
            let idx = cur_1based.saturating_sub(1).min(img.frames.len());
            img.current_frame = idx;
            img.elapsed_ms = 0;
            img.revision = rev;
        }

        // Animation state (`s=1` stop, `s=2` loading, `s=3` run).
        match cmd.pixel_width {
            1 => {
                img.animation_state = KittyAnimationState::Stopped;
                img.current_frame = 0;
                img.loops_completed = 0;
                img.elapsed_ms = 0;
                img.revision = rev;
            }
            2 => {
                img.animation_state = KittyAnimationState::Loading;
                img.elapsed_ms = 0;
            }
            3 => {
                img.animation_state = KittyAnimationState::Running;
                img.loops_completed = 0;
                img.elapsed_ms = 0;
            }
            _ => {}
        }

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0 && (cmd.image_id != 0 || cmd.image_number != 0))
                .then(|| format!("\x1b_Gi={target_id};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    /// `a=c`: Compose a rectangle `(x, y, w, h)` from source frame `r=` onto destination frame `c=`
    /// at `(X, Y)` with alpha-blend (`C=0`) or overwrite (`C=1`).
    fn execute_compose_frame(&mut self, cmd: &KittyGraphicsCommand) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome::default();
        };
        let src_frame = cmd.rows.unwrap_or(1);
        let dst_frame = cmd.columns.unwrap_or(1);
        let overwrite = cmd.do_not_move_cursor;
        let rev = self.alloc_revision();

        let Some(img) = self.images.get_mut(&target_id) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        };

        let Some((sw, sh, src_rgba)) = img.frame_rgba_copy(src_frame) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:source frame not found\x1b\\")),
                cursor_advance: None,
            };
        };
        let Some((dw, dh, mut dst_rgba)) = img.frame_rgba_copy(dst_frame) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:dest frame not found\x1b\\")),
                cursor_advance: None,
            };
        };

        let sx = (cmd.src_x as usize).min(sw);
        let sy = (cmd.src_y as usize).min(sh);
        let rw = if cmd.src_w > 0 {
            (cmd.src_w as usize).min(sw - sx)
        } else {
            sw - sx
        };
        let rh = if cmd.src_h > 0 {
            (cmd.src_h as usize).min(sh - sy)
        } else {
            sh - sy
        };
        let dx = cmd.cell_x_offset as usize;
        let dy = cmd.cell_y_offset as usize;

        if rw > 0 && rh > 0 {
            let mut crop = Vec::with_capacity(rw * rh * 4);
            for row in sy..(sy + rh) {
                let start = (row * sw + sx) * 4;
                crop.extend_from_slice(&src_rgba[start..start + rw * 4]);
            }
            composite_rgba_rect(&mut dst_rgba, dw, dh, &crop, rw, rh, dx, dy, overwrite);
            if dst_frame <= 1 {
                img.format = KittyImageFormat::Rgba32;
                img.pixel_width = dw;
                img.pixel_height = dh;
                img.data = Arc::new(dst_rgba);
            } else if let Some(f) = img.frames.get_mut(dst_frame - 2) {
                f.data = Arc::new(dst_rgba);
            }
            img.revision = rev;
        }

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0 && (cmd.image_id != 0 || cmd.image_number != 0))
                .then(|| format!("\x1b_Gi={target_id};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    /// Push a placement, replacing a same-id placement, and dropping the
    /// oldest placement past [`MAX_PLACEMENTS`].
    fn push_or_replace_placement(&mut self, pl: KittyImagePlacement) {
        if pl.placement_id != 0 {
            self.placements
                .retain(|p| !(p.image_id == pl.image_id && p.placement_id == pl.placement_id));
        }
        if self.placements.len() >= MAX_PLACEMENTS {
            self.placements.remove(0);
        }
        self.placements.push(pl);
    }

    fn execute_delete(
        &mut self,
        cmd: &KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
    ) {
        let target = cmd.delete_target.unwrap_or('a');
        let free_data = target.is_ascii_uppercase();
        let kind = target.to_ascii_lowercase();
        let mut removed_ids: Vec<u32> = Vec::new();

        match kind {
            'a' => {
                self.placements.retain(|p| {
                    if p.is_alternate_screen == is_alternate_screen {
                        removed_ids.push(p.image_id);
                        false
                    } else {
                        true
                    }
                });
                if free_data && self.placements.is_empty() {
                    self.images.clear();
                    return;
                }
            }
            'i' => {
                self.placements.retain(|p| {
                    let matches = p.image_id == cmd.image_id
                        && (cmd.placement_id == 0 || p.placement_id == cmd.placement_id);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
                if free_data && cmd.placement_id == 0 {
                    self.images.remove(&cmd.image_id);
                    return;
                }
            }
            'n' => {
                let matching_ids: Vec<u32> = self
                    .images
                    .values()
                    .filter(|img| img.image_number == cmd.image_number)
                    .map(|img| img.id)
                    .collect();
                self.placements.retain(|p| {
                    let matches = matching_ids.contains(&p.image_id)
                        && (cmd.placement_id == 0 || p.placement_id == cmd.placement_id);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'c' => {
                self.placements.retain(|p| {
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && placement_intersects_cell(p, cursor_row, cursor_col);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'p' | 'q' => {
                let target_col = (cmd.src_x as usize).saturating_sub(1);
                let target_row = (cmd.src_y as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let z_ok = kind != 'q' || p.z_index == cmd.z_index;
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && z_ok
                        && placement_intersects_cell(p, target_row, target_col);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'x' => {
                let target_col = (cmd.src_x as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let c_span = p.columns.unwrap_or(1).max(1);
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && target_col >= p.col
                        && target_col < p.col.saturating_add(c_span);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'y' => {
                let target_row = (cmd.src_y as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let r_span = p.rows.unwrap_or(1).max(1);
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && target_row >= p.row
                        && target_row < p.row.saturating_add(r_span);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'z' => {
                self.placements.retain(|p| {
                    let matches =
                        p.is_alternate_screen == is_alternate_screen && p.z_index == cmd.z_index;
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'r' => {
                let lo = cmd.src_x;
                let hi = cmd.src_y;
                if lo > 0 && lo <= hi {
                    self.placements.retain(|p| {
                        let matches = p.image_id >= lo && p.image_id <= hi;
                        if matches {
                            removed_ids.push(p.image_id);
                        }
                        !matches
                    });
                    if free_data {
                        self.images.retain(|&id, _| {
                            !(id >= lo && id <= hi)
                                || self.placements.iter().any(|p| p.image_id == id)
                        });
                        return;
                    }
                }
            }
            'f' => {
                if let Some(target_id) = self.resolve_image_id(cmd) {
                    let rev = self.alloc_revision();
                    if let Some(img) = self.images.get_mut(&target_id) {
                        img.frames.clear();
                        img.current_frame = 0;
                        img.animation_state = KittyAnimationState::Stopped;
                        img.loops_completed = 0;
                        img.elapsed_ms = 0;
                        img.revision = rev;
                    }
                }
                return;
            }
            _ => {
                self.placements.clear();
            }
        }

        if free_data {
            for id in removed_ids {
                if !self.placements.iter().any(|p| p.image_id == id) {
                    self.images.remove(&id);
                }
            }
        }
    }

    fn load_transmission_payload(
        &self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
    ) -> Result<Vec<u8>, &'static str> {
        match cmd.transmission {
            KittyTransmissionMedium::Direct => {
                if decoded_payload.len() > MAX_IMAGE_PAYLOAD_BYTES {
                    return Err("EFBIG:payload too large");
                }
                Ok(decoded_payload)
            }
            KittyTransmissionMedium::File => {
                if !self.allow_local_transfers {
                    return Err("EACCES:file transfer disabled");
                }
                let path = parse_safe_path(&decoded_payload)?;
                // `t=f` may only read files in the temp area with the protocol's
                // marker name — the same policy as `t=t` — never an arbitrary
                // absolute path chosen by terminal output.
                if !is_allowed_kitty_temp_file(&path) {
                    return Err("EACCES:path outside allowed temp directory");
                }
                read_regular_file_bounded(&path, cmd.data_offset, cmd.data_size)
            }
            KittyTransmissionMedium::TempFile => {
                if !self.allow_local_transfers {
                    return Err("EACCES:file transfer disabled");
                }
                let path = parse_safe_path(&decoded_payload)?;
                if !is_allowed_kitty_temp_file(&path) {
                    return Err("EACCES:path outside allowed temp directory");
                }
                let data = read_regular_file_bounded(&path, cmd.data_offset, cmd.data_size);
                if data.is_ok() {
                    let _ = std::fs::remove_file(&path);
                }
                data
            }
            KittyTransmissionMedium::SharedMemory => {
                if !self.allow_local_transfers {
                    return Err("EACCES:shared memory transfer disabled");
                }
                read_shared_memory_bounded(&decoded_payload, cmd.data_offset, cmd.data_size)
            }
        }
    }
}

fn placement_intersects_cell(p: &KittyImagePlacement, row: usize, col: usize) -> bool {
    let r_span = p.rows.unwrap_or(1).max(1);
    let c_span = p.columns.unwrap_or(1).max(1);
    row >= p.row
        && row < p.row.saturating_add(r_span)
        && col >= p.col
        && col < p.col.saturating_add(c_span)
}

fn compute_placement_cell_span(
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

fn decompress_zlib(data: &[u8]) -> Result<Vec<u8>, &'static str> {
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

fn parse_safe_path(bytes: &[u8]) -> Result<PathBuf, &'static str> {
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

fn is_allowed_kitty_temp_file(path: &Path) -> bool {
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

fn read_regular_file_bounded(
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
fn read_shared_memory_bounded(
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
fn read_shared_memory_bounded(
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

fn filled_rgba(w: usize, h: usize, rgba: [u8; 4]) -> Vec<u8> {
    let total = w.saturating_mul(h);
    let mut buf = Vec::with_capacity(total.saturating_mul(4));
    for _ in 0..total {
        buf.extend_from_slice(&rgba);
    }
    buf
}

fn raw_to_rgba(format: KittyImageFormat, data: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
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
fn composite_rgba_rect(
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed an APC command string (base64 body already in place).
    fn feed(store: &mut KittyGraphicsStore, apc: &str, row: usize) {
        let payload = format!("G{apc}");
        if let Some(cmd) = KittyGraphicsCommand::parse(payload.as_bytes()) {
            store.process_on_screen(cmd, row, 0, false, 0);
        }
    }

    #[test]
    fn unbounded_chunked_upload_hits_the_pending_cap() {
        let mut store = KittyGraphicsStore::new();
        // 16 MiB base64 per APC string is the parser cap; two full chunks sit
        // exactly at the 32 MiB reassembly budget, a third must trip it.
        let chunk = "A".repeat(16 << 20);
        feed(&mut store, &format!("f=24,s=1,v=1,m=1;{chunk}"), 0);
        assert!(store.pending_command.is_some());
        feed(&mut store, &format!("m=1;{chunk}"), 0);
        assert_eq!(store.pending_base64.len(), MAX_PENDING_BASE64_CHARS);
        feed(&mut store, &format!("m=1;{chunk}"), 0);
        assert!(store.pending_command.is_none());
        assert!(store.pending_base64.is_empty());
        // A later chunk starts a fresh, bounded transfer rather than resuming.
        feed(&mut store, &format!("m=1;{chunk}"), 0);
        assert!(store.pending_command.is_some());
        assert!(store.pending_base64.len() <= MAX_PENDING_BASE64_CHARS);
    }

    #[test]
    fn image_store_evicts_oldest_when_over_budget() {
        let mut store = KittyGraphicsStore::new();
        // Each upload is 1 KiB decoded; the count cap (64) fires first.
        for i in 0..80u32 {
            let body = base64::encode(&vec![0u8; 1024]);
            feed(
                &mut store,
                &format!("f=24,s=1,v=1,i={},q=2;{body}", i + 1),
                0,
            );
        }
        assert_eq!(store.images.len(), MAX_IMAGES);
        // The oldest ids (1..=16) were evicted; the newest remain.
        assert!(!store.images.contains_key(&1));
        assert!(store.images.contains_key(&80));
        // Byte budget in isolation: 40 × 7 MiB = 280 MiB trips the 256 MiB
        // cap while staying under the 64-count cap, so the byte check (not
        // the count check) is what the assertions below exercise.
        for i in 0..40u32 {
            let body = base64::encode(&vec![0u8; 7 << 20]);
            feed(
                &mut store,
                &format!("f=24,s=1,v=1,i={},q=2;{body}", 100 + i),
                0,
            );
        }
        let total: usize = store.images.values().map(|i| i.data.len()).sum();
        assert!(total <= MAX_TOTAL_IMAGE_BYTES);
        assert!(store.images.len() < MAX_IMAGES); // count cap never bound here
        assert!(!store.images.contains_key(&100)); // oldest of this run gone
        assert!(store.images.contains_key(&139)); // newest stays
    }

    #[test]
    fn placements_are_capped_and_evicted_oldest_first() {
        let mut store = KittyGraphicsStore::new();
        let body = base64::encode(&[0u8; 16]);
        // Upload the image once (`a=t`), then place it repeatedly (`a=p`):
        // without an explicit action the default is transmit-only, which
        // creates no placement.
        feed(&mut store, &format!("a=t,f=24,s=1,v=1,i=1,q=2;{body}"), 0);
        for i in 0..(MAX_PLACEMENTS + 10) {
            feed(&mut store, &format!("a=p,i=1,p={},q=2", i + 1), i);
        }
        assert_eq!(store.placements.len(), MAX_PLACEMENTS);
        // Oldest placements were dropped, so the first pushed placement id is gone.
        assert!(!store.placements.iter().any(|p| p.placement_id == 1));
        assert!(
            store
                .placements
                .iter()
                .any(|p| p.placement_id == MAX_PLACEMENTS as u32 + 10)
        );
    }
}
