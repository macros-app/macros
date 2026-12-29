//! iTerm2 Inline Images Protocol (`OSC 1337 ; File=[args]:<base64> ST` and
//! `MultipartFile` / `FilePart` / `FileEnd` chunked transfers).

use crate::base64;
use crate::kitty_graphics::{KittyGraphicsStore, KittyImageFormat, sniff_image_dimensions};

/// Maximum buffered base64 length for an iTerm2 multipart transfer (24 MiB).
const MAX_ITERM2_BASE64_BYTES: usize = 24 * 1024 * 1024;

/// Dimension specification parsed from `width=` / `height=` in `OSC 1337;File=...`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Iterm2Dimension {
    #[default]
    Auto,
    Cells(usize),
    Pixels(usize),
    Percent(usize),
}

impl Iterm2Dimension {
    fn parse(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("auto") {
            return Self::Auto;
        }
        if let Some(px) = s.strip_suffix("px") {
            return px
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .map_or(Self::Auto, Self::Pixels);
        }
        if let Some(pct) = s.strip_suffix('%') {
            return pct
                .parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .map_or(Self::Auto, Self::Percent);
        }
        s.parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .map_or(Self::Auto, Self::Cells)
    }
}

/// Parsed arguments for an iTerm2 `OSC 1337;File=` or `MultipartFile=` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iterm2FileArgs {
    pub inline: bool,
    pub width: Iterm2Dimension,
    pub height: Iterm2Dimension,
    pub preserve_aspect_ratio: bool,
    pub do_not_move_cursor: bool,
}

impl Default for Iterm2FileArgs {
    fn default() -> Self {
        Self {
            inline: false,
            width: Iterm2Dimension::Auto,
            height: Iterm2Dimension::Auto,
            preserve_aspect_ratio: true,
            do_not_move_cursor: false,
        }
    }
}

impl Iterm2FileArgs {
    fn parse(raw: &str) -> Self {
        let mut args = Self::default();
        for pair in raw.split(';') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k.trim() {
                "inline" => args.inline = v.trim() == "1",
                "width" => args.width = Iterm2Dimension::parse(v),
                "height" => args.height = Iterm2Dimension::parse(v),
                "preserveAspectRatio" => args.preserve_aspect_ratio = v.trim() != "0",
                "doNotMoveCursor" => args.do_not_move_cursor = v.trim() == "1",
                _ => {}
            }
        }
        args
    }
}

/// State machine buffering chunked `OSC 1337;MultipartFile` uploads.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Iterm2GraphicsState {
    pending_args: Option<Iterm2FileArgs>,
    pending_base64: String,
}

impl Iterm2GraphicsState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.pending_args = None;
        self.pending_base64.clear();
    }

    /// Processes an `OSC 1337` body. Returns `Some((cols_span, rows_span))` if an inline image
    /// was placed and the cursor should advance (i.e., `doNotMoveCursor != 1`).
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        body: &str,
        store: &mut KittyGraphicsStore,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
        grid_size: (usize, usize),
        cell_px: (usize, usize),
    ) -> Option<(usize, usize)> {
        if let Some(rest) = body.strip_prefix("File=") {
            self.clear();
            let (args_str, b64) = rest.split_once(':')?;
            let args = Iterm2FileArgs::parse(args_str);
            return finish_inline_image(
                &args,
                b64,
                store,
                cursor_row,
                cursor_col,
                is_alternate_screen,
                evicted_base,
                grid_size,
                cell_px,
            );
        }
        if let Some(rest) = body.strip_prefix("MultipartFile=") {
            self.clear();
            self.pending_args = Some(Iterm2FileArgs::parse(rest));
            return None;
        }
        if let Some(part) = body.strip_prefix("FilePart=") {
            if self.pending_args.is_some()
                && self.pending_base64.len() + part.len() <= MAX_ITERM2_BASE64_BYTES
            {
                self.pending_base64.push_str(part);
            }
            return None;
        }
        if body == "FileEnd" {
            let args = self.pending_args.take()?;
            let b64 = std::mem::take(&mut self.pending_base64);
            return finish_inline_image(
                &args,
                &b64,
                store,
                cursor_row,
                cursor_col,
                is_alternate_screen,
                evicted_base,
                grid_size,
                cell_px,
            );
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_inline_image(
    args: &Iterm2FileArgs,
    b64: &str,
    store: &mut KittyGraphicsStore,
    cursor_row: usize,
    cursor_col: usize,
    is_alternate_screen: bool,
    evicted_base: usize,
    grid_size: (usize, usize),
    cell_px: (usize, usize),
) -> Option<(usize, usize)> {
    if !args.inline || b64.is_empty() {
        return None;
    }
    let bytes = base64::decode(b64.as_bytes())?;
    if bytes.is_empty() {
        return None;
    }
    let (nat_w, nat_h) = sniff_image_dimensions(&bytes).unwrap_or((0, 0));
    let (grid_cols, grid_rows) = (grid_size.0.max(1), grid_size.1.max(1));
    let (cell_w, cell_h) = (cell_px.0.max(1), cell_px.1.max(1));

    let resolved_cols = match args.width {
        Iterm2Dimension::Auto => None,
        Iterm2Dimension::Cells(c) => Some(c),
        Iterm2Dimension::Pixels(p) => Some(p.div_ceil(cell_w).max(1)),
        Iterm2Dimension::Percent(pct) => Some(grid_cols.saturating_mul(pct).div_ceil(100).max(1)),
    };
    let resolved_rows = match args.height {
        Iterm2Dimension::Auto => None,
        Iterm2Dimension::Cells(r) => Some(r),
        Iterm2Dimension::Pixels(p) => Some(p.div_ceil(cell_h).max(1)),
        Iterm2Dimension::Percent(pct) => Some(grid_rows.saturating_mul(pct).div_ceil(100).max(1)),
    };

    let (cols, rows) = match (resolved_cols, resolved_rows) {
        (Some(c), Some(r)) => (Some(c), Some(r)),
        (Some(c), None) => (Some(c), None),
        (None, Some(r)) => (None, Some(r)),
        (None, None) => (None, None),
    };

    store.place_inline_image(
        KittyImageFormat::Encoded,
        bytes,
        nat_w,
        nat_h,
        cursor_row,
        cursor_col,
        cols,
        rows,
        is_alternate_screen,
        evicted_base,
    );

    if args.do_not_move_cursor {
        return None;
    }

    // Compute how many rows/cols the image occupies for cursor advancement.
    let c_span = cols.unwrap_or_else(|| {
        if let Some(r) = rows
            && nat_w > 0
            && nat_h > 0
        {
            let target_h_px = r.saturating_mul(cell_h);
            (target_h_px.saturating_mul(nat_w) / nat_h)
                .div_ceil(cell_w)
                .max(1)
        } else if nat_w > 0 {
            nat_w.div_ceil(cell_w).max(1)
        } else {
            1
        }
    });
    let r_span = rows.unwrap_or_else(|| {
        if let Some(c) = cols
            && nat_w > 0
            && nat_h > 0
        {
            let target_w_px = c.saturating_mul(cell_w);
            (target_w_px.saturating_mul(nat_h) / nat_w)
                .div_ceil(cell_h)
                .max(1)
        } else if nat_h > 0 {
            nat_h.div_ceil(cell_h).max(1)
        } else {
            1
        }
    });
    Some((c_span.max(1), r_span.max(1)))
}
