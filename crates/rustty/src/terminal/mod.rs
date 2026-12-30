//! Core pure-Rust VT500 / xterm / Ghostty-compatible terminal emulator engine.

mod csi;
mod osc;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::cell::{Cell, CellFlags, CowTable, GraphemeTable, Hyperlink, HyperlinkTable};
use crate::config::{ClipboardPolicy, TerminalConfiguration, TerminalTheme};
use crate::event::{
    AttentionRequest, ClipboardLocation, PointerShape, ProgressState, RichClipboardRequest,
    ShellEnv,
};
use crate::grid::{
    Charset, CharsetState, GridRow, LineSize, PromptKind, PromptMark, SavedCursor, ScreenBuffer,
};
use crate::hash::FxHashMap;
use crate::input::{InputEncoder, KittyKeyboardFlags, KittyKeyboardStack};
use crate::iterm2_graphics::Iterm2GraphicsState;
use crate::kitty_graphics::KittyGraphicsStore;
use crate::modes::TerminalModes;
use crate::notification::{DesktopNotification, NotificationStore};
use crate::parser::{CsiParams, VtActionHandler, VtParser};
use crate::selection::GridPoint;
use crate::sixel::SixelPalette;
use crate::snapshot::TerminalSnapshot;
use crate::style::{CellStyle, ColorPalette, StyleTable, TerminalColor};
use crate::text_sizing::{MAX_OSC66_TEXT_BYTES, Osc66Params, ScaledTextRun, ScaledTextTable};
use crate::unicode_width::{
    cell_width_with_ambiguous, is_vs15_narrowable, is_vs16_upgradable, should_join_grapheme_cluster,
};
use crate::url_detector::{SearchMatch, UrlDetector};

/// Maximum UTF-8 byte length of a single cell's grapheme cluster (guards against combining-mark bombs).
const MAX_GRAPHEME_BYTES: usize = 64;
/// Maximum title stack depth for XTWINOPS `22`/`23`.
const MAX_TITLE_STACK: usize = 32;
/// Maximum pointer shape stack depth for Kitty `OSC 22`.
pub(crate) const MAX_POINTER_STACK: usize = 32;
/// Maximum palette stack depth for `XTPUSHCOLORS` / `XTPOPCOLORS` (`CSI # P/Q`).
pub(crate) const MAX_COLOR_STACK: usize = 16;

/// Canonical `xterm-rustty` terminfo source describing Rustty's full modern capabilities
/// (24-bit TrueColor, styled/colored underlines, overline, Synchronized Output, OSC 52,
/// Kitty Keyboard Protocol, and DECSCUSR). Can be compiled via `tic -x`.
pub const XTERM_RUSTTY_TERMINFO: &str = "\
xterm-rustty|Rustty modern terminal emulator,
\tuse=xterm-256color,
\tRGB, Tc, Sync, fullkbd, U8#1,
\tSmulx=\\E[4:%p1%dm,
\tSetulc=\\E[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm,
\tSmol=\\E[53m, Rmol=\\E[55m,
\tSmxx=\\E[9m, Rmxx=\\E[29m,
\tMs=\\E]52;%p1%s;%p2%s\\007,
\tSs=\\E[%p1%d q, Se=\\E[2 q,
\tCs=\\E]12;%p1%s\\007, Cr=\\E]112\\007,
\tsetrgbf=\\E[38:2::%p1%d:%p2%d:%p3%dm,
\tsetrgbb=\\E[48:2::%p1%d:%p2%d:%p3%dm,
";
/// Initial entry watermark before automatic table compaction runs.
const INITIAL_GC_THRESHOLD: usize = 4096;

type BytesCallback = Box<dyn FnMut(Vec<u8>) + Send>;
type StringCallback = Box<dyn FnMut(String) + Send>;
type UnitCallback = Box<dyn FnMut() + Send>;
type PromptCallback = Box<dyn FnMut(PromptMark, usize) + Send>;
type ClipboardCallback = Box<dyn FnMut(String, Option<String>) + Send>;
type ProgressCallback = Box<dyn FnMut(ProgressState) + Send>;
type ShellActionCallback = Box<dyn FnMut(String, Vec<String>) + Send>;
type ShellEnvCallback = Box<dyn FnMut(ShellEnv) + Send>;
type NotificationCallback = Box<dyn FnMut(DesktopNotification) + Send>;
type PointerShapeCallback = Box<dyn FnMut(PointerShape) + Send>;
type RichClipboardCallback = Box<dyn FnMut(RichClipboardRequest) + Send>;
type UserVarCallback = Box<dyn FnMut(String, String) + Send>;
type AttentionCallback = Box<dyn FnMut(AttentionRequest) + Send>;

/// Event callbacks emitted by [`Terminal`] during VT stream processing.
#[derive(Default)]
pub struct TerminalCallbacks {
    /// Bytes the terminal must write back to the PTY (DA1, DA2, CPR, XTVERSION, Kitty replies).
    pub on_response_bytes: Option<BytesCallback>,
    pub on_title_change: Option<StringCallback>,
    pub on_working_directory_change: Option<StringCallback>,
    pub on_command_change: Option<StringCallback>,
    pub on_progress_change: Option<ProgressCallback>,
    pub on_bell: Option<UnitCallback>,
    pub on_prompt_event: Option<PromptCallback>,
    /// OSC 52 clipboard operation: `(selection, data: None = query, Some = set)`.
    pub on_clipboard_request: Option<ClipboardCallback>,
    /// OSC 51 shell-to-host action: `(verb, args)`.
    pub on_shell_action: Option<ShellActionCallback>,
    /// OSC 633;P project/toolchain environment change.
    pub on_shell_env_change: Option<ShellEnvCallback>,
    /// OSC 99 desktop notification ready to display.
    pub on_notification: Option<NotificationCallback>,
    /// OSC 99 request to dismiss a notification by `id`.
    pub on_notification_close: Option<StringCallback>,
    /// OSC 22 mouse pointer cursor shape changed.
    pub on_pointer_shape_change: Option<PointerShapeCallback>,
    /// OSC 5522 rich MIME clipboard write/read request.
    pub on_rich_clipboard_request: Option<RichClipboardCallback>,
    /// OSC 1337 SetUserVar change (`(name, decoded_value)`).
    pub on_user_var_change: Option<UserVarCallback>,
    /// OSC 1337 RequestAttention notification.
    pub on_attention_request: Option<AttentionCallback>,
}

/// Active multi-chunk `OSC 5522` write transfer accumulator.
#[derive(Debug, Default)]
pub(crate) struct Osc5522WriteState {
    pub location: ClipboardLocation,
    pub id: Option<String>,
    pub mime: String,
    pub data: Vec<u8>,
}

/// Snapshot state held while Mode 2026 (Synchronized Output) is active so the
/// live viewport stays tear-free without blocking or freezing user scrollback.
struct FrozenSyncState {
    live_snapshot: TerminalSnapshot,
    display_offset: usize,
    scrollback_cleared: bool,
    started_at: Instant,
}

/// Core pure-Rust VT500 / xterm / Ghostty-compatible terminal emulator engine.
///
/// Designed for maximum throughput (contiguous ASCII fast-path, 12-byte packed `Cell`,
/// interned `StyleTable`, O(1) ring-buffer scrollback) and modern protocol support
/// (TrueColor, colon SGR subparams, curly underlines, Kitty Keyboard & Graphics protocols,
/// Mode 2026 Synchronized Output, OSC 7 CWD, OSC 8 hyperlinks, OSC 52 clipboard, OSC 133).
pub struct Terminal {
    pub primary_screen: ScreenBuffer,
    pub alternate_screen: ScreenBuffer,
    pub modes: TerminalModes,
    pub styles: CowTable<StyleTable>,
    pub palette: ColorPalette,
    theme: TerminalTheme,
    pub clipboard_policy: ClipboardPolicy,
    /// When `true`, Unicode `East_Asian_Width=Ambiguous` scalars occupy 2 cells instead of 1.
    pub ambiguous_width_is_wide: bool,
    pub graphemes: CowTable<GraphemeTable>,
    pub hyperlinks: CowTable<HyperlinkTable>,
    pub scaled_runs: CowTable<ScaledTextTable>,
    pub graphics: CowTable<KittyGraphicsStore>,
    pub(crate) iterm2_graphics: Iterm2GraphicsState,
    pub(crate) sixel_palette: SixelPalette,
    pub notifications: NotificationStore,

    pub primary_kitty_keyboard: KittyKeyboardStack,
    pub alternate_kitty_keyboard: KittyKeyboardStack,

    pub title: String,
    pub icon_title: String,
    pub(crate) title_stack: Vec<String>,
    pub(crate) icon_title_stack: Vec<String>,
    pub(crate) pointer_shape_stack: Vec<PointerShape>,
    pub(crate) saved_private_modes: FxHashMap<usize, bool>,
    pub(crate) color_palette_stack: Vec<ColorPalette>,
    pub(crate) charsets: CharsetState,
    pub(crate) grapheme_gc_threshold: usize,
    pub(crate) hyperlink_gc_threshold: usize,
    pub(crate) scaled_gc_threshold: usize,
    pub(crate) style_gc_threshold: usize,
    pub working_directory: Option<String>,
    pub working_directory_host: Option<String>,
    pub last_command: Option<String>,
    pub shell_env: ShellEnv,
    /// Custom user variables reported via iTerm2 `OSC 1337;SetUserVar=<name>=<base64>`.
    pub user_vars: BTreeMap<String, String>,
    /// Most recent `OSC 133;A` application ID (`aid=`) and click-event policy (`cl=`).
    pub last_prompt_aid: Option<String>,
    pub last_prompt_click_mode: Option<String>,
    pub(crate) osc5522_write: Option<Osc5522WriteState>,
    pub progress: ProgressState,
    pub(crate) last_exit_code: Option<i32>,
    pub callbacks: TerminalCallbacks,
    /// Optional host-reported dark/light appearance (`DECSET 2031` / `CSI ? 996 n`).
    color_scheme_dark: Option<bool>,
    pixel_width: usize,
    pixel_height: usize,
    display_offset: usize,

    pub(crate) tab_stops: Vec<bool>,
    pub(crate) last_printed_char: Option<char>,
    parser: Option<VtParser>,
    generation: u64,
    output_generation: u64,

    /// Cached state captured when Mode 2026 (Synchronized Output) begins.
    frozen_sync: Option<FrozenSyncState>,
    /// Maximum duration Mode 2026 may freeze the viewport before auto-unfreezing (`Duration::ZERO` = unlimited).
    pub sync_output_timeout: Duration,
}

impl Terminal {
    pub fn with_configuration(
        configuration: TerminalConfiguration,
        callbacks: TerminalCallbacks,
    ) -> Self {
        let c = configuration.cols.max(1);
        let r = configuration.rows.max(1);
        let palette = configuration.theme.palette.clone();
        let mut primary_screen = ScreenBuffer::new(c, r, configuration.max_scrollback, false);
        let mut alternate_screen = ScreenBuffer::new(c, r, 0, true);
        primary_screen.cursor.shape = configuration.cursor_shape;
        alternate_screen.cursor.shape = configuration.cursor_shape;

        let mut graphics = KittyGraphicsStore::new();
        graphics.allow_local_transfers = configuration.allow_file_graphics_transfer;

        Self {
            primary_screen,
            alternate_screen,
            modes: TerminalModes::default(),
            styles: CowTable::new(StyleTable::new()),
            palette,
            theme: configuration.theme,
            clipboard_policy: configuration.clipboard_policy,
            ambiguous_width_is_wide: configuration.ambiguous_width_is_wide,
            graphemes: CowTable::new(GraphemeTable::new()),
            hyperlinks: CowTable::new(HyperlinkTable::new()),
            scaled_runs: CowTable::new(ScaledTextTable::new()),
            graphics: CowTable::new(graphics),
            iterm2_graphics: Iterm2GraphicsState::new(),
            sixel_palette: SixelPalette::new(),
            notifications: NotificationStore::new(),
            primary_kitty_keyboard: KittyKeyboardStack::new(),
            alternate_kitty_keyboard: KittyKeyboardStack::new(),
            title: String::new(),
            icon_title: String::new(),
            title_stack: Vec::new(),
            icon_title_stack: Vec::new(),
            pointer_shape_stack: Vec::new(),
            saved_private_modes: FxHashMap::default(),
            color_palette_stack: Vec::new(),
            charsets: CharsetState::default(),
            grapheme_gc_threshold: INITIAL_GC_THRESHOLD,
            hyperlink_gc_threshold: INITIAL_GC_THRESHOLD,
            scaled_gc_threshold: INITIAL_GC_THRESHOLD,
            style_gc_threshold: INITIAL_GC_THRESHOLD * 2,
            working_directory: None,
            working_directory_host: None,
            last_command: None,
            shell_env: ShellEnv::default(),
            user_vars: BTreeMap::new(),
            last_prompt_aid: None,
            last_prompt_click_mode: None,
            osc5522_write: None,
            progress: ProgressState::Hidden,
            last_exit_code: None,
            callbacks,
            color_scheme_dark: None,
            pixel_width: 0,
            pixel_height: 0,
            display_offset: 0,
            tab_stops: Self::default_tab_stops(c),
            last_printed_char: None,
            parser: Some(VtParser::new()),
            generation: 0,
            output_generation: 0,
            frozen_sync: None,
            sync_output_timeout: configuration.sync_output_timeout,
        }
    }

    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        // Inherits the `WriteOnly` clipboard policy: terminal output can write the
        // clipboard but never read it. Hosts that want read access must set
        // `ClipboardPolicy::Allow` explicitly in a `TerminalConfiguration`.
        Self::with_configuration(
            TerminalConfiguration {
                cols,
                rows,
                max_scrollback,
                ..TerminalConfiguration::default()
            },
            TerminalCallbacks::default(),
        )
    }

    #[inline(always)]
    pub fn cols(&self) -> usize {
        self.primary_screen.cols()
    }

    #[inline(always)]
    pub fn rows(&self) -> usize {
        self.primary_screen.rows()
    }

    #[inline(always)]
    pub fn pixel_width(&self) -> usize {
        self.pixel_width
    }

    #[inline(always)]
    pub fn pixel_height(&self) -> usize {
        self.pixel_height
    }

    #[inline(always)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Monotonic counter incremented only when bytes are fed via [`Self::feed`]
    /// (PTY output), never by local UI operations like scrolling, resizing, or
    /// theme updates.
    #[inline(always)]
    pub fn output_generation(&self) -> u64 {
        self.output_generation
    }

    /// Fast 64-bit FNV-1a fingerprint of the active screen's visible cell text
    /// and scrollback line count, intentionally ignoring styles, colors, and
    /// cursor state so style-only cursor blinks or identical screen redraws
    /// produce an unchanged hash.
    pub fn visible_text_hash(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf29ce484222325;
        const FNV_PRIME: u64 = 0x00000100000001b3;
        #[inline(always)]
        fn mix_u64(mut h: u64, v: u64) -> u64 {
            for b in v.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
            h
        }
        #[inline(always)]
        fn mix_u32(mut h: u64, v: u32) -> u64 {
            for b in v.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
            h
        }

        let scr = self.active_screen();
        let mut h = FNV_OFFSET;
        h ^= u64::from(self.modes.alternate_screen);
        h = h.wrapping_mul(FNV_PRIME);
        let total_scrollback = scr
            .scrollback
            .total_evicted()
            .saturating_add(scr.scrollback.len());
        h = mix_u64(h, total_scrollback as u64);
        h = mix_u64(h, scr.rows() as u64);
        h = mix_u64(h, scr.cols() as u64);
        for row in &scr.lines {
            h ^= u64::from(row.line_size as u8);
            h = h.wrapping_mul(FNV_PRIME);
            for cell in &row.cells {
                if cell.is_wide_spacer() || cell.is_scaled_spacer() {
                    continue;
                }
                if cell.is_scaled_lead() {
                    h ^= 0xfd;
                    h = h.wrapping_mul(FNV_PRIME);
                    if let Some(run) = self.scaled_runs.get(cell.codepoint) {
                        for &b in run.text.as_bytes() {
                            h ^= u64::from(b);
                            h = h.wrapping_mul(FNV_PRIME);
                        }
                        h = mix_u32(
                            h,
                            u32::from(run.scale)
                                | (u32::from(run.span_cols) << 8)
                                | (u32::from(run.span_rows) << 20),
                        );
                    }
                    h ^= 0xfc;
                    h = h.wrapping_mul(FNV_PRIME);
                } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                    h ^= 0xff;
                    h = h.wrapping_mul(FNV_PRIME);
                    for &b in self.graphemes.get(cell.codepoint).as_bytes() {
                        h ^= u64::from(b);
                        h = h.wrapping_mul(FNV_PRIME);
                    }
                    h ^= 0xfe;
                    h = h.wrapping_mul(FNV_PRIME);
                } else {
                    h = mix_u32(h, cell.codepoint);
                }
            }
        }
        h
    }

    #[inline(always)]
    pub fn display_offset(&self) -> usize {
        if self.modes.alternate_screen {
            0
        } else {
            self.display_offset
                .min(self.primary_screen.scrollback.len())
        }
    }

    /// Scrolls the viewport display offset by `delta` lines (positive = older scrollback).
    pub fn scroll_display(&mut self, delta: i32) {
        if self.modes.alternate_screen || delta == 0 {
            return;
        }
        let s1 = self.primary_screen.scrollback.len();
        if let Some(ref mut frozen) = self.frozen_sync {
            let avail_s0 = if frozen.scrollback_cleared {
                0
            } else {
                let evicted_delta = self
                    .primary_screen
                    .scrollback
                    .total_evicted()
                    .saturating_sub(frozen.live_snapshot.scrollback_evicted);
                frozen
                    .live_snapshot
                    .scrollback_count
                    .saturating_sub(evicted_delta)
            };
            let next_frozen = (frozen.display_offset as isize + delta as isize)
                .clamp(0, avail_s0 as isize) as usize;
            frozen.display_offset = next_frozen;
            self.display_offset = if next_frozen == 0 {
                0
            } else {
                s1.saturating_sub(avail_s0)
                    .saturating_add(next_frozen)
                    .min(s1)
            };
        } else {
            let next = (self.display_offset as isize + delta as isize).clamp(0, s1 as isize);
            self.display_offset = next as usize;
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Resets the viewport scroll offset back to the live bottom (`0`).
    pub fn scroll_to_bottom(&mut self) {
        let mut changed = false;
        if self.display_offset != 0 {
            self.display_offset = 0;
            changed = true;
        }
        if let Some(ref mut frozen) = self.frozen_sync
            && frozen.display_offset != 0
        {
            frozen.display_offset = 0;
            changed = true;
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Sets the viewport scroll offset directly (clamped to `0..=scrollback.len()`).
    pub fn set_display_offset(&mut self, offset: usize) {
        if self.modes.alternate_screen {
            return;
        }
        let clamped = offset.min(self.primary_screen.scrollback.len());
        let mut changed = self.display_offset != clamped;
        self.display_offset = clamped;
        if let Some(ref mut frozen) = self.frozen_sync {
            let avail_s0 = if frozen.scrollback_cleared {
                0
            } else {
                let evicted_delta = self
                    .primary_screen
                    .scrollback
                    .total_evicted()
                    .saturating_sub(frozen.live_snapshot.scrollback_evicted);
                frozen
                    .live_snapshot
                    .scrollback_count
                    .saturating_sub(evicted_delta)
            };
            let clamped_frozen = offset.min(avail_s0);
            if frozen.display_offset != clamped_frozen {
                frozen.display_offset = clamped_frozen;
                changed = true;
            }
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Keeps a scrolled-up viewport anchored on the same scrollback lines when
    /// new rows scroll off the top of the primary screen. Live bottom (`0`)
    /// stays pinned to the bottom to follow streaming output.
    #[inline(always)]
    pub(crate) fn anchor_display_offset_after_scroll(&mut self, pushed: usize) {
        if !self.modes.alternate_screen && self.display_offset > 0 && pushed > 0 {
            self.display_offset = self
                .display_offset
                .saturating_add(pushed)
                .min(self.primary_screen.scrollback.len());
        }
    }

    /// Resets scrollback offset state when primary scrollback is cleared (`CSI 3 J`).
    pub(crate) fn on_primary_scrollback_cleared(&mut self) {
        self.display_offset = 0;
        if let Some(ref mut frozen) = self.frozen_sync {
            frozen.display_offset = 0;
            frozen.scrollback_cleared = true;
            frozen.live_snapshot.scrollback_count = 0;
        }
    }

    /// Scrolls the primary viewport so `abs_line` is visible (centered when possible).
    pub fn scroll_to_absolute_line(&mut self, abs_line: usize) {
        if self.modes.alternate_screen {
            return;
        }
        let sb_len = self.primary_screen.scrollback.len();
        let half = self.primary_screen.rows() / 2;
        let desired_top = abs_line.saturating_sub(half);
        let offset = sb_len.saturating_sub(desired_top);
        self.set_display_offset(offset);
    }

    /// Returns the most recent exit code reported via `OSC 133;D;<code>`.
    pub fn last_exit_code(&self) -> Option<i32> {
        self.last_exit_code
    }

    /// Returns the most recent shell command line reported via `OSC 633;E` or `OSC 133;C;cmdline=...`.
    pub fn last_command(&self) -> Option<&str> {
        self.last_command.as_deref()
    }

    pub fn theme(&self) -> &TerminalTheme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        self.palette = theme.palette.clone();
        self.theme = theme;
        self.generation = self.generation.wrapping_add(1);
    }

    #[inline(always)]
    pub fn active_kitty_keyboard(&self) -> KittyKeyboardFlags {
        if self.modes.alternate_screen {
            self.alternate_kitty_keyboard.current()
        } else {
            self.primary_kitty_keyboard.current()
        }
    }

    #[inline(always)]
    pub(crate) fn active_kitty_keyboard_mut(&mut self) -> &mut KittyKeyboardStack {
        if self.modes.alternate_screen {
            &mut self.alternate_kitty_keyboard
        } else {
            &mut self.primary_kitty_keyboard
        }
    }

    #[inline(always)]
    pub fn active_screen(&self) -> &ScreenBuffer {
        if self.modes.alternate_screen {
            &self.alternate_screen
        } else {
            &self.primary_screen
        }
    }

    #[inline(always)]
    pub fn active_screen_mut(&mut self) -> &mut ScreenBuffer {
        if self.modes.alternate_screen {
            &mut self.alternate_screen
        } else {
            &mut self.primary_screen
        }
    }

    // --- Feeding Raw VT/UTF-8 Bytes -----------------------------------------

    pub fn feed(&mut self, bytes: &[u8]) {
        let mut parser = self.parser.take().unwrap_or_default();
        parser.feed(bytes, self);
        self.parser = Some(parser);
        if self.modes.alternate_screen {
            self.display_offset = 0;
        } else {
            let max_off = self.primary_screen.scrollback.len();
            if self.display_offset > max_off {
                self.display_offset = max_off;
            }
        }
        self.generation = self.generation.wrapping_add(1);
        self.output_generation = self.output_generation.wrapping_add(1);
    }

    pub fn feed_str(&mut self, s: &str) {
        self.feed(s.as_bytes());
    }

    // --- Snapshotting & Resizing --------------------------------------------

    /// Current active mouse pointer shape requested via Kitty `OSC 22`.
    #[inline(always)]
    pub fn pointer_shape(&self) -> PointerShape {
        self.pointer_shape_stack
            .last()
            .copied()
            .unwrap_or(PointerShape::Default)
    }

    /// Expires Mode 2026 Synchronized Output if it has remained active for at least
    /// `self.sync_output_timeout` as of `now`, preventing stalled/crashed apps from freezing
    /// the display indefinitely. Returns `true` if sync output was forcibly ended.
    pub fn expire_sync_output_if_timed_out(&mut self, now: Instant) -> bool {
        if !self.modes.synchronized_output || self.sync_output_timeout.is_zero() {
            return false;
        }
        let timed_out = self.frozen_sync.as_ref().is_some_and(|f| {
            now.saturating_duration_since(f.started_at) >= self.sync_output_timeout
        });
        if timed_out {
            self.modes.synchronized_output = false;
            self.frozen_sync = None;
            self.active_screen_mut().mark_all_dirty();
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Produces an immutable [`TerminalSnapshot`]. When Mode 2026 (Synchronized Output) is active
    /// and `respecting_sync_output` is `true`, serves the tear-free frozen live screen while still
    /// honoring user scrollback offsets immediately (auto-unfreezing if `sync_output_timeout` has
    /// elapsed).
    pub fn snapshot(&self, respecting_sync_output: bool) -> TerminalSnapshot {
        if respecting_sync_output
            && self.modes.synchronized_output
            && let Some(ref frozen) = self.frozen_sync
            && (self.sync_output_timeout.is_zero()
                || frozen.started_at.elapsed() < self.sync_output_timeout)
        {
            if frozen.live_snapshot.is_alternate_screen
                || frozen.display_offset == 0
                || frozen.scrollback_cleared
            {
                return frozen.live_snapshot.clone();
            }
            let e1 = self.primary_screen.scrollback.total_evicted();
            let evicted_delta = e1.saturating_sub(frozen.live_snapshot.scrollback_evicted);
            let avail_s0 = frozen
                .live_snapshot
                .scrollback_count
                .saturating_sub(evicted_delta);
            let off = frozen.display_offset.min(avail_s0);
            if off == 0 {
                return frozen.live_snapshot.clone();
            }
            let start = avail_s0.saturating_sub(off);
            let rows = frozen.live_snapshot.rows;
            let cols = frozen.live_snapshot.cols;
            let mut lines = Vec::with_capacity(rows);
            for i in 0..rows {
                let pos = start + i;
                if pos < avail_s0 {
                    if let Some(row) = self.primary_screen.scrollback.get(pos) {
                        lines.push(row.to_grid_row());
                    } else {
                        lines.push(GridRow::new(cols, Cell::EMPTY));
                    }
                } else if let Some(row) = frozen.live_snapshot.lines.get(pos - avail_s0) {
                    lines.push(row.clone());
                } else {
                    lines.push(GridRow::new(cols, Cell::EMPTY));
                }
            }
            let mut snap = frozen.live_snapshot.clone();
            snap.lines = lines;
            snap.scrollback_count = avail_s0;
            snap.scrollback_evicted = e1;
            snap.display_offset = off;
            snap.generation = self.generation;
            return snap;
        }
        self.build_live_snapshot()
    }

    /// Produces an immutable [`TerminalSnapshot`] with current dirty-row damage flags and
    /// atomically clears those flags on the active screen (unless the snapshot was served from
    /// a Mode 2026 synchronized-output frozen frame).
    pub fn take_snapshot(&mut self, respecting_sync_output: bool) -> TerminalSnapshot {
        self.expire_sync_output_if_timed_out(Instant::now());
        let is_frozen =
            respecting_sync_output && self.modes.synchronized_output && self.frozen_sync.is_some();
        let snap = self.snapshot(respecting_sync_output);
        if !is_frozen {
            self.active_screen_mut().clear_dirty_flags();
        }
        snap
    }

    pub(crate) fn build_live_snapshot(&self) -> TerminalSnapshot {
        self.snapshot_at_offset(self.display_offset())
    }

    /// Produces an immutable [`TerminalSnapshot`] at an arbitrary scrollback
    /// `display_offset` (0 = live bottom) without mutating this terminal's own
    /// scroll position. Used by multiplexer hosts to serve per-client scrollback.
    pub fn snapshot_at_offset(&self, display_offset: usize) -> TerminalSnapshot {
        let scr = self.active_screen();
        let sb_len = scr.scrollback.len();
        let off = display_offset.min(sb_len);
        let lines = if off == 0 {
            scr.lines.clone()
        } else {
            let start = sb_len.saturating_sub(off);
            let mut out = Vec::with_capacity(scr.rows());
            for i in 0..scr.rows() {
                if let Some(row) = scr.row_at_absolute_line(start + i) {
                    out.push(row.to_grid_row());
                } else {
                    out.push(GridRow::new(scr.cols(), Cell::EMPTY));
                }
            }
            out
        };

        TerminalSnapshot {
            cols: scr.cols(),
            rows: scr.rows(),
            lines,
            scrollback_count: sb_len,
            scrollback_evicted: scr.scrollback.total_evicted(),
            display_offset: off,
            cursor: scr.cursor,
            styles: self.styles.share(),
            palette: self.palette.clone(),
            theme: self.theme.clone(),
            graphemes: self.graphemes.share(),
            hyperlinks: self.hyperlinks.share(),
            scaled_runs: self.scaled_runs.share(),
            graphics: self.graphics.share(),
            modes: self.modes,
            kitty_keyboard_flags: self.active_kitty_keyboard(),
            title: self.title.clone(),
            working_directory: self.working_directory.clone(),
            pointer_shape: self.pointer_shape(),
            is_alternate_screen: self.modes.alternate_screen,
            generation: self.generation,
        }
    }

    pub(crate) fn set_synchronized_output(&mut self, enabled: bool) {
        if enabled && !self.modes.synchronized_output {
            self.frozen_sync = Some(FrozenSyncState {
                live_snapshot: self.snapshot_at_offset(0),
                display_offset: self.display_offset(),
                scrollback_cleared: false,
                started_at: Instant::now(),
            });
        } else if !enabled {
            self.frozen_sync = None;
        }
        self.modes.synchronized_output = enabled;
    }

    /// Resizes both screens (with soft-wrap reflow on the primary screen) and emits Mode 2048
    /// in-band resize notification if requested by the running application.
    pub fn resize(
        &mut self,
        new_cols: usize,
        new_rows: usize,
        pixel_width: usize,
        pixel_height: usize,
    ) {
        let c = new_cols.max(1);
        let r = new_rows.max(1);
        if pixel_width > 0 {
            self.pixel_width = pixel_width;
        }
        if pixel_height > 0 {
            self.pixel_height = pixel_height;
        }
        self.primary_screen.resize(c, r);
        self.alternate_screen.resize(c, r);
        self.display_offset = self
            .display_offset
            .min(self.primary_screen.scrollback.len());
        if self.modes.synchronized_output {
            let started_at = self
                .frozen_sync
                .as_ref()
                .map_or_else(Instant::now, |f| f.started_at);
            self.frozen_sync = Some(FrozenSyncState {
                live_snapshot: self.snapshot_at_offset(0),
                display_offset: self.display_offset(),
                scrollback_cleared: false,
                started_at,
            });
        }
        self.tab_stops = Self::default_tab_stops(c);
        self.generation = self.generation.wrapping_add(1);

        if self.modes.in_band_resize {
            let bytes = InputEncoder::encode_in_band_resize(
                r,
                c,
                self.pixel_height,
                self.pixel_width,
                &self.modes,
            );
            self.emit_response_bytes(bytes);
        }
    }

    /// Hard terminal reset (`RIS` / `ESC c`).
    pub fn hard_reset(&mut self) {
        let c = self.primary_screen.cols();
        let r = self.primary_screen.rows();
        let cap = self.primary_screen.scrollback.capacity();
        self.primary_screen = ScreenBuffer::new(c, r, cap, false);
        self.alternate_screen = ScreenBuffer::new(c, r, 0, true);
        self.modes = TerminalModes::default();
        self.styles = CowTable::new(StyleTable::new());
        self.palette = self.theme.palette.clone();
        self.graphemes = CowTable::new(GraphemeTable::new());
        self.hyperlinks = CowTable::new(HyperlinkTable::new());
        self.scaled_runs = CowTable::new(ScaledTextTable::new());
        self.graphics.clear();
        self.iterm2_graphics.clear();
        self.sixel_palette = SixelPalette::new();
        self.notifications.clear();
        self.primary_kitty_keyboard.reset();
        self.alternate_kitty_keyboard.reset();
        self.title_stack.clear();
        self.icon_title_stack.clear();
        self.pointer_shape_stack.clear();
        self.saved_private_modes.clear();
        self.color_palette_stack.clear();
        self.charsets = CharsetState::default();
        self.grapheme_gc_threshold = INITIAL_GC_THRESHOLD;
        self.hyperlink_gc_threshold = INITIAL_GC_THRESHOLD;
        self.scaled_gc_threshold = INITIAL_GC_THRESHOLD;
        self.style_gc_threshold = INITIAL_GC_THRESHOLD * 2;
        self.tab_stops = Self::default_tab_stops(c);
        self.last_printed_char = None;
        self.frozen_sync = None;
        self.display_offset = 0;
        self.last_exit_code = None;
        self.user_vars.clear();
        self.last_prompt_aid = None;
        self.last_prompt_click_mode = None;
        self.osc5522_write = None;
        self.progress = ProgressState::Hidden;
        if let Some(ref mut p) = self.parser {
            p.reset();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    // --- Search & Inspection Helpers ----------------------------------------

    /// Returns the viewport row indices currently marked dirty on the active screen.
    pub fn dirty_rows(&self) -> Vec<usize> {
        let scr = self.active_screen();
        if scr.full_dirty || self.display_offset > 0 {
            return (0..scr.rows()).collect();
        }
        scr.dirty_row_indices()
    }

    /// Returns the viewport row indices currently marked dirty and clears all dirty flags.
    pub fn take_dirty_rows(&mut self) -> Vec<usize> {
        let rows = self.dirty_rows();
        self.active_screen_mut().clear_dirty_flags();
        rows
    }

    /// Clears all dirty-row damage flags on the active screen.
    pub fn clear_dirty_rows(&mut self) {
        self.active_screen_mut().clear_dirty_flags();
    }

    /// Searches scrollback + viewport rows for `query` (case-insensitive by default).
    pub fn search(&self, query: &str, case_sensitive: bool) -> Vec<GridPoint> {
        self.search_matches(query, case_sensitive)
            .into_iter()
            .map(|m| m.point())
            .collect()
    }

    /// Builds a logical wrapped line starting at `start_line`, returning `(text, positions, next_line)`
    /// where each entry in `positions` corresponds 1-to-1 with a `char` in `text` as `(abs_line, start_col, width)`.
    fn collect_logical_line(
        &self,
        start_line: usize,
        max_rows: usize,
    ) -> (String, Vec<(usize, usize, usize)>, usize) {
        let scr = self.active_screen();
        let total = scr.total_lines();
        let mut text = String::new();
        let mut positions: Vec<(usize, usize, usize)> = Vec::new();
        let mut line = start_line;
        let mut rows_taken = 0usize;

        while line < total && rows_taken < max_rows {
            let Some(row) = scr.row_at_absolute_line(line) else {
                break;
            };
            let (row_text, char_cols) = row.plain_text_with_cols(&self.graphemes);
            for (ch, col) in row_text.chars().zip(char_cols) {
                let w = 1 + usize::from(row.cells.get(col).is_some_and(|cell| cell.is_wide()));
                text.push(ch);
                positions.push((line, col, w));
            }
            let wrapped = row.is_wrapped;
            line += 1;
            rows_taken += 1;
            if !wrapped {
                break;
            }
        }
        (text, positions, line)
    }

    /// Converts a `[char_start..char_end)` match over `positions` into one [`SearchMatch`] per
    /// physical row covered by the match.
    fn push_span_matches(
        positions: &[(usize, usize, usize)],
        char_start: usize,
        char_end: usize,
        out: &mut Vec<SearchMatch>,
    ) {
        if char_start >= char_end || char_end > positions.len() {
            return;
        }
        let mut idx = char_start;
        while idx < char_end {
            let (line, start_col, first_w) = positions[idx];
            let mut end_col = start_col + first_w - 1;
            idx += 1;
            while idx < char_end && positions[idx].0 == line {
                let (_, col, w) = positions[idx];
                end_col = end_col.max(col + w - 1);
                idx += 1;
            }
            out.push(SearchMatch {
                line,
                start_col,
                length: end_col.saturating_sub(start_col) + 1,
            });
        }
    }

    /// Searches scrollback + viewport logical lines (joining soft-wrapped rows) for `query`,
    /// returning full [`SearchMatch`] spans (one span per physical row for wrapped matches).
    pub fn search_matches(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };
        let needle_chars = needle.chars().count();
        let ascii_finder = needle
            .is_ascii()
            .then(|| memchr::memmem::Finder::new(needle.as_bytes()));
        let mut scratch_ascii: Vec<u8> = Vec::with_capacity(256);
        let scr = self.active_screen();
        let total = scr.total_lines();
        let mut hits = Vec::new();

        let mut line_idx = 0;
        while line_idx < total {
            // Zero-allocation SIMD pre-filter for unwrapped single-row ASCII lines: skip rows
            // whose raw cell codepoints cannot contain `needle` before allocating String/Vecs.
            if let Some(ref finder) = ascii_finder
                && let Some(row) = scr.row_at_absolute_line(line_idx)
                && !row.is_wrapped
            {
                scratch_ascii.clear();
                let mut pure_single_scalar = true;
                let trimmed = row.trimmed_len();
                for &cell in &row.cells[..trimmed] {
                    if cell.flags.contains(CellFlags::HAS_GRAPHEME)
                        || cell.is_scaled_lead()
                        || cell.is_scaled_spacer()
                    {
                        pure_single_scalar = false;
                        break;
                    }
                    if cell.is_wide_spacer() {
                        continue;
                    }
                    let cp = cell.codepoint;
                    let b = if cp == 0 {
                        b' '
                    } else if cp < 0x80 {
                        let raw = cp as u8;
                        if case_sensitive {
                            raw
                        } else {
                            raw.to_ascii_lowercase()
                        }
                    } else {
                        // Sentinel non-matching high byte preserves ASCII needle boundaries.
                        0xFF
                    };
                    scratch_ascii.push(b);
                }
                if pure_single_scalar && finder.find(&scratch_ascii).is_none() {
                    line_idx += 1;
                    continue;
                }
            }

            let (text, positions, next_line) = self.collect_logical_line(line_idx, 64);
            line_idx = next_line.max(line_idx + 1);
            if text.is_empty() {
                continue;
            }
            let (haystack, map_pos): (String, Vec<(usize, usize, usize)>) = if case_sensitive {
                (text, positions)
            } else {
                let mut lowered = String::with_capacity(text.len());
                let mut mapped = Vec::with_capacity(positions.len());
                for (ch, pos) in text.chars().zip(positions) {
                    for lc in ch.to_lowercase() {
                        lowered.push(lc);
                        mapped.push(pos);
                    }
                }
                (lowered, mapped)
            };
            let mut byte_start = 0;
            while let Some(rel) = haystack[byte_start..].find(&needle) {
                let abs_byte = byte_start + rel;
                let char_start = haystack[..abs_byte].chars().count();
                let char_end = char_start + needle_chars;
                Self::push_span_matches(&map_pos, char_start, char_end, &mut hits);
                byte_start = abs_byte + needle.len();
            }
        }
        hits
    }

    /// Searches scrollback + viewport logical lines (joining soft-wrapped rows) with a linear-time
    /// regular expression (`pattern`), returning [`SearchMatch`] spans.
    pub fn search_regex(
        &self,
        pattern: &str,
        case_sensitive: bool,
    ) -> Result<Vec<SearchMatch>, String> {
        if pattern.is_empty() {
            return Ok(Vec::new());
        }
        // Validate pattern once up front even on an empty terminal.
        let _ = crate::url_detector::regex_char_spans("", pattern, case_sensitive)?;
        let total = self.active_screen().total_lines();
        let mut hits = Vec::new();
        let mut line_idx = 0;
        while line_idx < total {
            let (text, positions, next_line) = self.collect_logical_line(line_idx, 64);
            line_idx = next_line.max(line_idx + 1);
            if text.is_empty() {
                continue;
            }
            for (sc, ec) in crate::url_detector::regex_char_spans(&text, pattern, case_sensitive)? {
                Self::push_span_matches(&positions, sc, ec, &mut hits);
            }
        }
        Ok(hits)
    }

    pub fn row_plain_text(&self, row: &GridRow) -> String {
        row.plain_text(None, &self.graphemes, true)
    }

    pub fn clear_scrollback(&mut self) {
        self.primary_screen.scrollback.clear();
        self.on_primary_scrollback_cleared();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn visible_text(&self) -> String {
        let scr = self.active_screen();
        let mut rows_out = Vec::with_capacity(scr.rows());
        for row in scr.lines.iter().take(scr.rows()) {
            rows_out.push(self.row_plain_text(row));
        }
        rows_out.join("\n")
    }

    pub fn text_in_line_range(&self, range: std::ops::Range<usize>) -> String {
        let scr = self.active_screen();
        let lo = range.start;
        let hi = range.end.min(scr.total_lines());
        if lo >= hi {
            return String::new();
        }
        let mut out = String::new();
        for idx in lo..hi {
            let Some(row) = scr.row_at_absolute_line(idx) else {
                continue;
            };
            out.push_str(&row.plain_text(None, &self.graphemes, true));
            if idx + 1 < hi && !row.is_wrapped {
                out.push('\n');
            }
        }
        out
    }

    pub fn full_text(&self) -> String {
        self.text_in_line_range(0..self.active_screen().total_lines())
    }

    pub fn hyperlink_at(&self, point: GridPoint) -> Option<&Hyperlink> {
        let row = self.active_screen().row_at_absolute_line(point.line)?;
        let cell = row.cells.get(point.col)?;
        if cell.hyperlink_id == 0 {
            return None;
        }
        self.hyperlinks.get(cell.hyperlink_id)
    }

    /// Returns either the explicit OSC 8 hyperlink or an auto-detected plain-text URL at `point`.
    pub fn url_at(&self, point: GridPoint) -> Option<(String, usize, usize)> {
        if let Some(link) = self.hyperlink_at(point) {
            let row = self.active_screen().row_at_absolute_line(point.line)?;
            let target_id = row.cells[point.col].hyperlink_id;
            let mut start = point.col;
            while start > 0 && row.cells[start - 1].hyperlink_id == target_id {
                start -= 1;
            }
            let mut end = point.col;
            while end + 1 < row.cells.len() && row.cells[end + 1].hyperlink_id == target_id {
                end += 1;
            }
            return Some((link.uri.clone(), start, end));
        }
        let scr = self.active_screen();
        scr.row_at_absolute_line(point.line)?;
        // Walk back to the start of the soft-wrapped logical line (bounded at 16 rows).
        let mut start_line = point.line;
        let mut back = 0usize;
        while start_line > 0 && back < 16 {
            let Some(prev) = scr.row_at_absolute_line(start_line - 1) else {
                break;
            };
            if !prev.is_wrapped {
                break;
            }
            start_line -= 1;
            back += 1;
        }
        let (text, positions, _) = self.collect_logical_line(start_line, 32);
        if positions.is_empty() {
            return None;
        }
        // Map `(point.line, point.col)` back to the char index in the logical line.
        let char_idx = positions.iter().position(|&(ln, col, w)| {
            ln == point.line && point.col >= col && point.col < col + w
        })?;
        UrlDetector::detect_url_char_spans(&text)
            .into_iter()
            .find(|&(_, sc, ec)| char_idx >= sc && char_idx <= ec)
            .and_then(|(url, sc, ec)| {
                let mut start_col = usize::MAX;
                let mut end_col = 0usize;
                for &(ln, col, w) in &positions[sc..=ec] {
                    if ln == point.line {
                        start_col = start_col.min(col);
                        end_col = end_col.max(col + w - 1);
                    }
                }
                (start_col <= end_col).then_some((url, start_col, end_col))
            })
    }

    /// Returns the output text of the most recently executed (or completed) OSC 133 command.
    pub fn last_command_output(&self) -> Option<String> {
        let scr = self.active_screen();
        let prompts = self.prompt_line_indices();
        if prompts.is_empty() {
            return None;
        }
        // Pick the latest prompt that has executed a command (preferring a finished command
        // when the shell has already drawn the next empty prompt at `prompts.last()`).
        let (prompt_idx, end_line) = if prompts.len() >= 2 {
            let last_p = *prompts.last().unwrap();
            let last_has_cmd = scr
                .row_at_absolute_line(last_p)
                .is_some_and(|r| r.command_executed);
            if last_has_cmd {
                (last_p, scr.total_lines())
            } else {
                (prompts[prompts.len() - 2], last_p)
            }
        } else {
            (prompts[0], scr.total_lines())
        };
        // Find where command output begins: the line after `OSC 133;C` if it fired on the
        // prompt row, or the `133;C` row itself if it fired on a subsequent row, else `prompt + 1`.
        let mut start_line = prompt_idx + 1;
        for line in prompt_idx..end_line {
            if let Some(row) = scr.row_at_absolute_line(line)
                && row.command_executed
            {
                start_line = if line == prompt_idx { line + 1 } else { line };
                break;
            }
        }
        if start_line >= end_line {
            return Some(String::new());
        }
        let raw = self.text_in_line_range(start_line..end_line);
        let trimmed = raw.trim_end_matches('\n').to_string();
        Some(trimmed)
    }

    /// Returns absolute line numbers of all primary OSC 133 semantic prompt starts
    /// (`k=i`, skipping continuation/secondary/right prompt rows).
    pub fn prompt_line_indices(&self) -> Vec<usize> {
        let scr = self.active_screen();
        let mut result = Vec::new();
        for i in 0..scr.total_lines() {
            if let Some(row) = scr.row_at_absolute_line(i)
                && row.prompt_mark == Some(PromptMark::PromptStart)
                && row.prompt_kind == PromptKind::Initial
            {
                result.push(i);
            }
        }
        result
    }

    /// Returns the column where editable shell input begins on `abs_line` (`OSC 133;B`).
    pub fn command_start_col_at(&self, abs_line: usize) -> Option<usize> {
        self.active_screen()
            .row_at_absolute_line(abs_line)
            .and_then(|r| r.command_start_col)
    }

    /// Extracts the clean shell command text typed on `abs_line` (skipping any prompt
    /// chrome before `OSC 133;B` and following soft-wrapped continuation rows).
    pub fn command_text_at_row(&self, abs_line: usize) -> Option<String> {
        let scr = self.active_screen();
        let row = scr.row_at_absolute_line(abs_line)?;
        let start_col = row.command_start_col?;
        let mut out = String::new();
        if start_col < row.logical_cols {
            let trimmed = row.trimmed_len();
            if trimmed > start_col {
                out.push_str(&row.plain_text(
                    Some(start_col..=(trimmed - 1)),
                    &self.graphemes,
                    !row.is_wrapped,
                ));
            }
        }
        let mut cur = abs_line;
        while scr.row_at_absolute_line(cur).is_some_and(|r| r.is_wrapped) {
            cur += 1;
            let Some(next) = scr.row_at_absolute_line(cur) else {
                break;
            };
            out.push_str(&next.plain_text(None, &self.graphemes, !next.is_wrapped));
        }
        Some(out.trim_end().to_string())
    }

    /// Computes the horizontal column delta needed to move the shell cursor to
    /// `(viewport_row, viewport_col)` when clicking on the active prompt's editable
    /// input region (`OSC 133;B`). Returns `None` outside the primary screen, while
    /// scrolled into scrollback, on non-cursor rows, or when clicking prompt chrome.
    pub fn prompt_input_column_delta(
        &self,
        viewport_row: usize,
        viewport_col: usize,
    ) -> Option<isize> {
        if self.modes.alternate_screen || self.display_offset != 0 {
            return None;
        }
        let scr = &self.primary_screen;
        if viewport_row != scr.cursor.row || viewport_row >= scr.lines.len() {
            return None;
        }
        let row = &scr.lines[viewport_row];
        let start_col = row.command_start_col?;
        if row.command_executed || viewport_col < start_col {
            return None;
        }
        let cmd_end = row.trimmed_len().max(start_col).max(scr.cursor.col);
        let target_col = viewport_col.min(cmd_end);
        Some(target_col as isize - scr.cursor.col as isize)
    }

    // --- Internal Helpers Shared with CSI/OSC --------------------------------

    pub(crate) fn line_feed(&mut self) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        scr.cursor.pending_wrap = false;
        let pushed = if scr.cursor.row == scr.scroll_bottom {
            scr.scroll_up(1, fill)
        } else {
            if scr.cursor.row + 1 < scr.rows() {
                scr.cursor.row += 1;
            }
            0
        };
        self.anchor_display_offset_after_scroll(pushed);
    }

    pub(crate) fn reverse_index(&mut self) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        scr.cursor.pending_wrap = false;
        if scr.cursor.row == scr.scroll_top {
            scr.scroll_down(1, fill);
        } else if scr.cursor.row > 0 {
            scr.cursor.row -= 1;
        }
    }

    /// Current estimated cell pixel dimensions `(cell_w, cell_h)` derived from viewport pixel
    /// metrics, falling back to `(8, 16)` when pixel geometry has not yet been reported.
    pub(crate) fn cell_pixel_size(&self) -> (usize, usize) {
        let cell_w = if self.pixel_width > 0 {
            (self.pixel_width / self.cols().max(1)).max(1)
        } else {
            8
        };
        let cell_h = if self.pixel_height > 0 {
            (self.pixel_height / self.rows().max(1)).max(1)
        } else {
            16
        };
        (cell_w, cell_h)
    }

    /// Advances the cursor past a placed inline image occupying `(cols_span, rows_span)` cells.
    pub(crate) fn advance_cursor_for_image(&mut self, cols_span: usize, rows_span: usize) {
        let max_lines = self.rows().saturating_mul(2).max(1);
        let extra_rows = rows_span.saturating_sub(1).min(max_lines);
        for _ in 0..extra_rows {
            self.line_feed();
        }
        let scr = self.active_screen_mut();
        let max_col = scr.cols().saturating_sub(1);
        let next_col = scr.cursor.col.saturating_add(cols_span);
        if next_col > max_col {
            scr.cursor.col = max_col;
            scr.cursor.pending_wrap = true;
        } else {
            scr.cursor.col = next_col;
            scr.cursor.pending_wrap = false;
        }
    }

    /// Advances active Kitty graphics animations by `delta_ms` milliseconds.
    /// Returns `true` if any image changed frame (and bumps `generation`).
    pub fn tick_animations(&mut self, delta_ms: u64) -> bool {
        if self.graphics.tick_animations(delta_ms) {
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Returns the delay in milliseconds until the next active Kitty animation frame, if any.
    pub fn next_animation_delay_ms(&self) -> Option<u64> {
        self.graphics.next_animation_delay_ms()
    }

    /// Returns whether the terminal's current color scheme is dark (`true`) or light (`false`),
    /// preferring an explicit host-reported scheme and falling back to background luminance.
    pub fn is_dark_color_scheme(&self) -> bool {
        if let Some(dark) = self.color_scheme_dark {
            return dark;
        }
        let bg = self
            .palette
            .bg_override
            .unwrap_or(self.palette.default_background);
        let luma =
            (299u32 * u32::from(bg.r) + 587u32 * u32::from(bg.g) + 114u32 * u32::from(bg.b)) / 1000;
        luma < 128
    }

    /// Updates the host-reported dark/light color scheme and emits a `DECSET 2031`
    /// notification (`CSI ? 997 ; 1/2 n`) when Mode 2031 is enabled.
    pub fn set_color_scheme(&mut self, is_dark: bool) {
        let changed = self.color_scheme_dark != Some(is_dark);
        self.color_scheme_dark = Some(is_dark);
        if changed && self.modes.color_scheme_updates {
            let bytes = InputEncoder::encode_color_scheme(is_dark, &self.modes);
            if !bytes.is_empty() {
                self.emit_response_bytes(bytes);
            }
        }
    }

    /// Reports that the user clicked/activated an `OSC 99` notification, emitting the
    /// protocol reply back to the PTY if the notification requested `a=report`.
    pub fn report_notification_activated(&mut self, id: &str, button_index: Option<usize>) {
        if let Some(reply) = self.notifications.on_activated(id, button_index) {
            self.emit_response(&reply);
        }
    }

    /// Reports that an `OSC 99` notification was closed/dismissed, emitting the protocol
    /// close reply back to the PTY if the notification requested `c=1`.
    pub fn report_notification_closed(&mut self, id: &str) {
        if let Some(reply) = self.notifications.on_closed(id) {
            self.emit_response(&reply);
        }
    }

    /// Compacts `styles`, `graphemes`, `hyperlinks`, and `scaled_runs` by sweeping all live cells
    /// across primary viewport, scrollback, alternate viewport, and cursors, freeing orphaned
    /// entries so long-running sessions stay bounded in memory.
    pub fn compact_tables(&mut self) {
        let mut new_styles = StyleTable::new();
        let mut new_graphemes = GraphemeTable::new();
        let mut new_hyperlinks = HyperlinkTable::new();
        let mut new_scaled = ScaledTextTable::new();
        let mut grapheme_map: FxHashMap<u32, u32> = FxHashMap::default();
        let mut scaled_map: FxHashMap<u32, u32> = FxHashMap::default();

        #[allow(clippy::too_many_arguments)]
        let remap_cell = |cell: &mut Cell,
                          old_styles: &StyleTable,
                          old_graphemes: &GraphemeTable,
                          old_hyperlinks: &HyperlinkTable,
                          old_scaled: &ScaledTextTable,
                          new_styles: &mut StyleTable,
                          new_graphemes: &mut GraphemeTable,
                          new_hyperlinks: &mut HyperlinkTable,
                          new_scaled: &mut ScaledTextTable,
                          grapheme_map: &mut FxHashMap<u32, u32>,
                          scaled_map: &mut FxHashMap<u32, u32>| {
            if cell.style_id == 0
                && cell.hyperlink_id == 0
                && !cell.flags.contains(CellFlags::HAS_GRAPHEME)
                && !cell.is_scaled_lead()
            {
                return;
            }
            if cell.style_id != 0 {
                let s = old_styles.get(cell.style_id);
                cell.style_id = new_styles.intern(s);
            }
            if cell.is_scaled_lead() {
                let old_id = cell.codepoint;
                if let Some(&mapped) = scaled_map.get(&old_id) {
                    cell.codepoint = mapped;
                } else if let Some(run) = old_scaled.get(old_id) {
                    let new_id = new_scaled.store(run.clone());
                    scaled_map.insert(old_id, new_id);
                    cell.codepoint = new_id;
                } else {
                    cell.codepoint = 0;
                    cell.flags.remove(CellFlags::SCALED_LEAD);
                }
            } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                let old_id = cell.codepoint;
                let new_id = *grapheme_map.entry(old_id).or_insert_with(|| {
                    let cluster = old_graphemes.get(old_id).to_string();
                    new_graphemes.store(cluster)
                });
                cell.codepoint = new_id;
            }
            if cell.hyperlink_id != 0 {
                if let Some(link) = old_hyperlinks.get(cell.hyperlink_id) {
                    cell.hyperlink_id = new_hyperlinks.intern(link.clone());
                } else {
                    cell.hyperlink_id = 0;
                    cell.flags.remove(CellFlags::HAS_HYPERLINK);
                }
            }
        };

        #[allow(clippy::too_many_arguments)]
        let remap_screen = |scr: &mut ScreenBuffer,
                            old_styles: &StyleTable,
                            old_graphemes: &GraphemeTable,
                            old_hyperlinks: &HyperlinkTable,
                            old_scaled: &ScaledTextTable,
                            new_styles: &mut StyleTable,
                            new_graphemes: &mut GraphemeTable,
                            new_hyperlinks: &mut HyperlinkTable,
                            new_scaled: &mut ScaledTextTable,
                            grapheme_map: &mut FxHashMap<u32, u32>,
                            scaled_map: &mut FxHashMap<u32, u32>| {
            scr.scrollback.for_each_cells_mut(|cells| {
                for cell in cells {
                    remap_cell(
                        cell,
                        old_styles,
                        old_graphemes,
                        old_hyperlinks,
                        old_scaled,
                        new_styles,
                        new_graphemes,
                        new_hyperlinks,
                        new_scaled,
                        grapheme_map,
                        scaled_map,
                    );
                }
            });
            for row in &mut scr.lines {
                for cell in &mut row.cells {
                    remap_cell(
                        cell,
                        old_styles,
                        old_graphemes,
                        old_hyperlinks,
                        old_scaled,
                        new_styles,
                        new_graphemes,
                        new_hyperlinks,
                        new_scaled,
                        grapheme_map,
                        scaled_map,
                    );
                }
            }
            scr.cursor.style_id = new_styles.intern(scr.cursor.style);
            if scr.cursor.hyperlink_id != 0 {
                if let Some(link) = old_hyperlinks.get(scr.cursor.hyperlink_id) {
                    scr.cursor.hyperlink_id = new_hyperlinks.intern(link.clone());
                } else {
                    scr.cursor.hyperlink_id = 0;
                }
            }
        };

        remap_screen(
            &mut self.primary_screen,
            &self.styles,
            &self.graphemes,
            &self.hyperlinks,
            &self.scaled_runs,
            &mut new_styles,
            &mut new_graphemes,
            &mut new_hyperlinks,
            &mut new_scaled,
            &mut grapheme_map,
            &mut scaled_map,
        );
        remap_screen(
            &mut self.alternate_screen,
            &self.styles,
            &self.graphemes,
            &self.hyperlinks,
            &self.scaled_runs,
            &mut new_styles,
            &mut new_graphemes,
            &mut new_hyperlinks,
            &mut new_scaled,
            &mut grapheme_map,
            &mut scaled_map,
        );

        self.styles = CowTable::new(new_styles);
        self.graphemes = CowTable::new(new_graphemes);
        self.hyperlinks = CowTable::new(new_hyperlinks);
        self.scaled_runs = CowTable::new(new_scaled);
        self.grapheme_gc_threshold = (self.graphemes.len() * 2).max(INITIAL_GC_THRESHOLD);
        self.hyperlink_gc_threshold =
            (self.hyperlinks.len() * 2).clamp(INITIAL_GC_THRESHOLD, 60_000);
        self.scaled_gc_threshold = (self.scaled_runs.len() * 2).max(INITIAL_GC_THRESHOLD);
        self.style_gc_threshold = (self.styles.len() * 2).max(INITIAL_GC_THRESHOLD * 2);
    }

    #[inline(always)]
    pub(crate) fn maybe_compact_tables(&mut self) {
        if self.graphemes.len() >= self.grapheme_gc_threshold
            || self.hyperlinks.len() >= self.hyperlink_gc_threshold
            || self.scaled_runs.len() >= self.scaled_gc_threshold
            || self.styles.len() >= self.style_gc_threshold
        {
            self.compact_tables();
        }
    }

    /// Sets the DEC VT100 line-size attribute (`DECSWL`/`DECDWL`/`DECDHL`) on the cursor row.
    pub(crate) fn set_current_line_size(&mut self, line_size: LineSize) {
        let scr = self.active_screen_mut();
        let row_idx = scr.cursor.row;
        scr.lines[row_idx].line_size = line_size;
        scr.lines[row_idx].dirty = true;
        if line_size.is_double_width() {
            let eff = scr.lines[row_idx].effective_cols();
            if eff < scr.cols() {
                Self::clear_wide_pair_if_split(scr, row_idx, eff);
                scr.lines[row_idx].cells[eff..].fill(Cell::EMPTY);
                if eff > 0 && scr.lines[row_idx].cells[eff - 1].is_wide() {
                    scr.lines[row_idx].cells[eff - 1] = Cell::EMPTY;
                }
            }
            scr.cursor.col = scr.cursor.col.min(eff.saturating_sub(1));
            scr.cursor.pending_wrap = false;
        }
    }

    /// Writes a Kitty `OSC 66` scaled text block across `span_rows × span_cols` grid cells.
    pub(crate) fn write_osc66_scaled_text(&mut self, params: Osc66Params, raw_text: &str) {
        let mut clean = String::with_capacity(raw_text.len().min(MAX_OSC66_TEXT_BYTES));
        for ch in raw_text.chars() {
            if ch.is_control() {
                continue;
            }
            if clean.len() + ch.len_utf8() > MAX_OSC66_TEXT_BYTES {
                break;
            }
            clean.push(ch);
        }
        if clean.is_empty() {
            return;
        }

        let single_width = if params.width > 0 {
            usize::from(params.width)
        } else {
            let ambig = self.ambiguous_width_is_wide;
            clean
                .chars()
                .map(|ch| cell_width_with_ambiguous(ch, ambig))
                .fold(0usize, usize::saturating_add)
                .max(1)
        };
        let scale = usize::from(params.scale.max(1));
        let auto_wrap = self.modes.auto_wrap;
        let lr_mode = self.modes.left_right_margin_mode;
        let style_id = self.active_screen().cursor.style_id;
        let fill = self.blank_cell(style_id);

        let mut pushed = 0usize;
        let (start_row, start_col, span_cols, span_rows) = {
            let scr = self.active_screen_mut();
            let (left_edge, right_edge) = scr.horizontal_bounds(lr_mode);
            let row_right =
                right_edge.min(scr.lines[scr.cursor.row].effective_cols().saturating_sub(1));
            let row_left = left_edge.min(row_right);
            let max_line_cols = row_right.saturating_sub(row_left) + 1;
            let req_cols = single_width.saturating_mul(scale).max(1).min(max_line_cols);
            let req_rows = scale.min(scr.rows().max(1));

            if scr.cursor.pending_wrap
                || (auto_wrap && scr.cursor.col.saturating_add(req_cols) > row_right + 1)
            {
                if auto_wrap {
                    pushed = pushed.saturating_add(Self::advance_wrapped_line(scr, row_left, fill));
                } else {
                    scr.cursor.col = row_right
                        .saturating_sub(req_cols.saturating_sub(1))
                        .max(row_left);
                    scr.cursor.pending_wrap = false;
                }
            }

            let cur_row = scr.cursor.row;
            if cur_row + req_rows > scr.rows() {
                let needed = (cur_row + req_rows) - scr.rows();
                pushed = pushed.saturating_add(scr.scroll_up(needed, fill));
                scr.cursor.row = scr.cursor.row.saturating_sub(needed);
            }

            let s_row = scr.cursor.row;
            let s_right = right_edge.min(scr.lines[s_row].effective_cols().saturating_sub(1));
            let s_col = scr.cursor.col.min(s_right);
            let avail_cols = s_right.saturating_sub(s_col) + 1;
            let avail_rows = scr.rows().saturating_sub(s_row);
            (
                s_row,
                s_col,
                req_cols.min(avail_cols).max(1),
                req_rows.min(avail_rows).max(1),
            )
        };

        let run_id = self.scaled_runs.store(ScaledTextRun {
            text: clean,
            scale: params.scale.max(1),
            span_cols: span_cols as u16,
            span_rows: span_rows as u16,
            frac_num: params.frac_num,
            frac_den: params.frac_den,
            v_align: params.v_align,
            h_align: params.h_align,
        });

        let scr = self.active_screen_mut();
        let (_, right_edge) = scr.horizontal_bounds(lr_mode);
        let row_right = right_edge.min(scr.lines[start_row].effective_cols().saturating_sub(1));
        let link_id = scr.cursor.hyperlink_id;
        let mut base_flags = CellFlags::EMPTY;
        if link_id != 0 {
            base_flags.insert(CellFlags::HAS_HYPERLINK);
        }
        if scr.cursor.protected {
            base_flags.insert(CellFlags::PROTECTED);
        }

        for r in start_row..(start_row + span_rows) {
            for c in start_col..(start_col + span_cols) {
                Self::clear_wide_pair_if_split(scr, r, c);
                if r == start_row && c == start_col {
                    scr.lines[r].cells[c] = Cell::new(
                        run_id,
                        style_id,
                        base_flags.union(CellFlags::SCALED_LEAD),
                        link_id,
                    );
                } else {
                    scr.lines[r].cells[c] = Cell::new(
                        0,
                        style_id,
                        base_flags.union(CellFlags::SCALED_SPACER),
                        link_id,
                    );
                }
            }
            scr.lines[r].dirty = true;
        }

        let next_col = start_col.saturating_add(span_cols);
        if next_col > row_right {
            scr.cursor.col = row_right;
            scr.cursor.pending_wrap = true;
        } else {
            scr.cursor.col = next_col;
            scr.cursor.pending_wrap = false;
        }

        self.anchor_display_offset_after_scroll(pushed);
        self.maybe_compact_tables();
    }

    pub(crate) fn save_cursor(&mut self) {
        let origin = self.modes.origin_mode;
        let wrap = self.modes.auto_wrap;
        let charsets = self.charsets;
        let scr = self.active_screen_mut();
        scr.saved_cursor = Some(SavedCursor {
            row: scr.cursor.row,
            col: scr.cursor.col,
            style: scr.cursor.style,
            pending_wrap: scr.cursor.pending_wrap,
            origin_mode: origin,
            auto_wrap: wrap,
            charsets,
        });
    }

    /// Looks up `style` read-only before mutating `CowTable<StyleTable>`, avoiding
    /// copy-on-write cloning whenever an already-interned style is reused while a snapshot is live.
    #[inline(always)]
    pub(crate) fn intern_style(&mut self, style: CellStyle) -> u32 {
        if let Some(existing) = self.styles.lookup(style) {
            return existing;
        }
        self.styles.intern(style)
    }

    /// Looks up `link` read-only before mutating `CowTable<HyperlinkTable>`, avoiding
    /// copy-on-write cloning when an already-interned hyperlink is reused while a snapshot is live.
    #[inline(always)]
    pub(crate) fn intern_hyperlink(&mut self, link: Hyperlink) -> u16 {
        if let Some(existing) = self.hyperlinks.lookup(&link) {
            return existing;
        }
        self.hyperlinks.intern(link)
    }

    pub(crate) fn restore_cursor(&mut self) {
        let saved = match self.active_screen().saved_cursor {
            Some(s) => s,
            None => return,
        };
        let style_id = self.intern_style(saved.style);
        let scr = self.active_screen_mut();
        scr.cursor.row = saved.row.min(scr.rows() - 1);
        scr.cursor.col = saved.col.min(scr.cols() - 1);
        scr.cursor.style = saved.style;
        scr.cursor.style_id = style_id;
        scr.cursor.pending_wrap = saved.pending_wrap;
        self.modes.origin_mode = saved.origin_mode;
        self.modes.auto_wrap = saved.auto_wrap;
        self.charsets = saved.charsets;
    }

    /// Background Color Erase (BCE): blank cells inherit non-default background color.
    #[inline(always)]
    pub(crate) fn blank_cell(&mut self, style_id: u32) -> Cell {
        if style_id == 0 {
            return Cell::EMPTY;
        }
        let s = self.styles.get(style_id);
        if s.background == TerminalColor::Default {
            return Cell::EMPTY;
        }
        let bg_only = CellStyle {
            background: s.background,
            ..CellStyle::DEFAULT
        };
        if s == bg_only {
            return Cell::new(0, style_id, CellFlags::EMPTY, 0);
        }
        let bg_id = self.intern_style(bg_only);
        Cell::new(0, bg_id, CellFlags::EMPTY, 0)
    }

    pub(crate) fn clear_wide_pair_if_split(scr: &mut ScreenBuffer, row: usize, col: usize) {
        let cols = scr.cols();
        let cell = scr.lines[row].cells[col];
        if cell.is_wide() && col + 1 < cols && scr.lines[row].cells[col + 1].is_wide_spacer() {
            scr.lines[row].cells[col + 1] = Cell::EMPTY;
        } else if cell.is_wide_spacer() && col > 0 && scr.lines[row].cells[col - 1].is_wide() {
            scr.lines[row].cells[col - 1] = Cell::EMPTY;
        }
    }

    pub(crate) fn insert_blank_cells(
        scr: &mut ScreenBuffer,
        row: usize,
        col: usize,
        count: usize,
        right_edge: usize,
        fill: Cell,
    ) {
        if col > right_edge {
            return;
        }
        let n = count.min(right_edge - col + 1);
        if n == 0 {
            return;
        }
        // If `col` lands on the trailing spacer of a wide glyph, clear both halves so we
        // don't leave an orphan WIDE at `col - 1` or shift a detached WIDE_SPACER right.
        if scr.lines[row].cells[col].is_wide_spacer() {
            if col > 0 && scr.lines[row].cells[col - 1].is_wide() {
                scr.lines[row].cells[col - 1] = Cell::EMPTY;
            }
            scr.lines[row].cells[col] = Cell::EMPTY;
        }
        // If a wide glyph straddled `right_edge .. right_edge + 1`, clear its trailing spacer
        // outside the margin before shifting cells within `col..=right_edge`.
        if right_edge + 1 < scr.cols() && scr.lines[row].cells[right_edge + 1].is_wide_spacer() {
            scr.lines[row].cells[right_edge + 1] = Cell::EMPTY;
        }
        for c in ((col + n)..=right_edge).rev() {
            scr.lines[row].cells[c] = scr.lines[row].cells[c - n];
        }
        scr.lines[row].cells[col..(col + n)].fill(fill);
        // A wide lead cell shifted onto `right_edge` loses its trailing spacer past the margin.
        if scr.lines[row].cells[right_edge].is_wide() {
            scr.lines[row].cells[right_edge] = fill;
        }
        scr.lines[row].dirty = true;
    }

    #[inline(always)]
    fn advance_wrapped_line(scr: &mut ScreenBuffer, left_edge: usize, fill: Cell) -> usize {
        scr.lines[scr.cursor.row].is_wrapped = true;
        scr.lines[scr.cursor.row].dirty = true;
        scr.cursor.col = left_edge;
        scr.cursor.pending_wrap = false;
        if scr.cursor.row == scr.scroll_bottom {
            scr.scroll_up(1, fill)
        } else {
            if scr.cursor.row + 1 < scr.rows() {
                scr.cursor.row += 1;
            }
            0
        }
    }

    fn prev_cell_col(&self) -> Option<(usize, usize)> {
        let scr = self.active_screen();
        let row = scr.cursor.row;
        let mut target_col = if scr.cursor.pending_wrap {
            scr.cursor.col
        } else {
            scr.cursor.col.checked_sub(1)?
        };
        if target_col >= scr.cols() {
            return None;
        }
        if scr.lines[row].cells[target_col].is_wide_spacer() && target_col > 0 {
            target_col -= 1;
        }
        Some((row, target_col))
    }

    fn attach_combining_char(&mut self, ch: char) {
        let Some((row, target_col)) = self.prev_cell_col() else {
            return;
        };
        let grapheme_mode = self.modes.grapheme_cluster_mode;
        let lr_mode = self.modes.left_right_margin_mode;
        let scr = if self.modes.alternate_screen {
            &mut self.alternate_screen
        } else {
            &mut self.primary_screen
        };
        let (_, right_edge) = scr.horizontal_bounds(lr_mode);
        let right_edge = right_edge.min(scr.lines[row].effective_cols().saturating_sub(1));
        let mut cell = scr.lines[row].cells[target_col];
        if cell.is_empty() || cell.is_scaled_lead() || cell.is_scaled_spacer() {
            return;
        }
        let base_first_char = if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            let existing = self.graphemes.get(cell.codepoint);
            if existing.len() + ch.len_utf8() > MAX_GRAPHEME_BYTES {
                return;
            }
            let first = existing.chars().next();
            self.graphemes.append(ch, cell.codepoint);
            first
        } else if let Some(base_ch) = char::from_u32(cell.codepoint) {
            let mut cluster = String::with_capacity(base_ch.len_utf8() + ch.len_utf8());
            cluster.push(base_ch);
            cluster.push(ch);
            cell.codepoint = self.graphemes.store(cluster);
            cell.flags.insert(CellFlags::HAS_GRAPHEME);
            scr.lines[row].cells[target_col] = cell;
            Some(base_ch)
        } else {
            None
        };

        // Mode 2027: Variation Selector-16 (`U+FE0F`) promotes single-width emoji-capable
        // symbols (e.g. `⚠`, `❤`, `☀`, `🖥`) to 2 columns when space permits; Variation
        // Selector-15 (`U+FE0E`) narrows default-emoji 2-column symbols back to 1 column.
        if grapheme_mode
            && ch == '\u{FE0F}'
            && !cell.is_wide()
            && target_col < right_edge
            && base_first_char.is_some_and(is_vs16_upgradable)
        {
            Self::clear_wide_pair_if_split(scr, row, target_col + 1);
            let mut lead = scr.lines[row].cells[target_col];
            lead.flags.insert(CellFlags::WIDE);
            scr.lines[row].cells[target_col] = lead;
            let spacer_flags = lead
                .flags
                .difference(CellFlags::WIDE)
                .difference(CellFlags::HAS_GRAPHEME)
                .union(CellFlags::WIDE_SPACER);
            scr.lines[row].cells[target_col + 1] =
                Cell::new(0, lead.style_id, spacer_flags, lead.hyperlink_id);
            if scr.cursor.col == target_col + 1 && !scr.cursor.pending_wrap {
                if target_col + 1 >= right_edge {
                    scr.cursor.col = right_edge;
                    scr.cursor.pending_wrap = true;
                } else {
                    scr.cursor.col = target_col + 2;
                }
            }
        } else if grapheme_mode
            && ch == '\u{FE0E}'
            && cell.is_wide()
            && base_first_char.is_some_and(is_vs15_narrowable)
        {
            let fill = Cell::new(0, scr.cursor.style_id, CellFlags::EMPTY, 0);
            let mut lead = scr.lines[row].cells[target_col];
            lead.flags.remove(CellFlags::WIDE);
            scr.lines[row].cells[target_col] = lead;
            if target_col + 1 < scr.lines[row].cells.len()
                && scr.lines[row].cells[target_col + 1].is_wide_spacer()
            {
                scr.lines[row].cells[target_col + 1] = fill;
            }
            if scr.cursor.pending_wrap && target_col + 1 == right_edge {
                scr.cursor.pending_wrap = false;
                scr.cursor.col = target_col + 1;
            } else if scr.cursor.col == target_col + 2 {
                scr.cursor.col = target_col + 1;
            }
        }

        scr.lines[row].dirty = true;
        self.maybe_compact_tables();
    }

    pub(crate) fn emit_response(&mut self, s: &str) {
        if let Some(ref mut cb) = self.callbacks.on_response_bytes {
            cb(s.as_bytes().to_vec());
        }
    }

    pub(crate) fn emit_response_bytes(&mut self, bytes: Vec<u8>) {
        if !bytes.is_empty()
            && let Some(ref mut cb) = self.callbacks.on_response_bytes
        {
            cb(bytes);
        }
    }

    pub(crate) fn default_tab_stops(cols: usize) -> Vec<bool> {
        let mut stops = vec![false; cols.max(1)];
        let mut c = 8;
        while c < stops.len() {
            stops[c] = true;
            c += 8;
        }
        stops
    }
}

impl VtActionHandler for Terminal {
    /// Ultra-fast batch writer for contiguous ASCII bytes (`0x20..=0x7E`) in ground state.
    fn print_ascii(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.charsets.is_plain_ascii() {
            for &b in bytes {
                self.print_char(b as char);
            }
            return;
        }
        let auto_wrap = self.modes.auto_wrap;
        let insert_mode = self.modes.insert_mode;
        let lr_mode = self.modes.left_right_margin_mode;
        let style_id = self.active_screen().cursor.style_id;
        let needs_fill = insert_mode
            || (auto_wrap && {
                let scr = self.active_screen();
                let (_, right_edge) = scr.horizontal_bounds(lr_mode);
                let row_right =
                    right_edge.min(scr.lines[scr.cursor.row].effective_cols().saturating_sub(1));
                scr.cursor.pending_wrap
                    || scr.cursor.col.min(row_right).saturating_add(bytes.len()) > row_right + 1
            });
        let fill = if needs_fill {
            self.blank_cell(style_id)
        } else {
            Cell::EMPTY
        };

        let scr = self.active_screen_mut();
        let (left_edge, right_edge) = scr.horizontal_bounds(lr_mode);
        let link_id = scr.cursor.hyperlink_id;
        let mut base_flags = CellFlags::EMPTY;
        if link_id != 0 {
            base_flags.insert(CellFlags::HAS_HYPERLINK);
        }
        if scr.cursor.protected {
            base_flags.insert(CellFlags::PROTECTED);
        }

        let count = bytes.len();
        let mut i = 0;
        let mut pushed = 0usize;
        while i < count {
            if scr.cursor.pending_wrap {
                if auto_wrap {
                    pushed =
                        pushed.saturating_add(Self::advance_wrapped_line(scr, left_edge, fill));
                } else {
                    let row_right = right_edge
                        .min(scr.lines[scr.cursor.row].effective_cols().saturating_sub(1));
                    scr.cursor.col = row_right;
                    scr.cursor.pending_wrap = false;
                }
            }

            let row = scr.cursor.row;
            let row_right = right_edge.min(scr.lines[row].effective_cols().saturating_sub(1));
            let mut col = scr.cursor.col.min(row_right);
            scr.lines[row].dirty = true;

            if !insert_mode {
                let avail = row_right.saturating_sub(col) + 1;
                let batch = avail.min(count - i);
                let last_col = col + batch - 1;

                Self::clear_wide_pair_if_split(scr, row, col);
                if last_col != col {
                    Self::clear_wide_pair_if_split(scr, row, last_col);
                }

                let dst = &mut scr.lines[row].cells[col..col + batch];
                let src = &bytes[i..i + batch];
                for (cell, &b) in dst.iter_mut().zip(src.iter()) {
                    *cell = Cell::new(b as u32, style_id, base_flags, link_id);
                }
                i += batch;
                col += batch;
                if col > row_right {
                    scr.cursor.col = row_right;
                    scr.cursor.pending_wrap = true;
                } else {
                    scr.cursor.col = col;
                }
            } else {
                let b = bytes[i];
                i += 1;
                Self::insert_blank_cells(scr, row, col, 1, row_right, fill);
                scr.lines[row].cells[col] = Cell::new(b as u32, style_id, base_flags, link_id);
                if col >= row_right {
                    scr.cursor.col = row_right;
                    scr.cursor.pending_wrap = true;
                } else {
                    scr.cursor.col = col + 1;
                }
            }
        }
        self.last_printed_char = Some(bytes[count - 1] as char);
        self.anchor_display_offset_after_scroll(pushed);
    }

    fn print_char(&mut self, ch: char) {
        let ch = if ch.is_ascii() && !self.charsets.is_plain_ascii() {
            self.charsets.map_char(ch)
        } else {
            ch
        };
        let width = cell_width_with_ambiguous(ch, self.ambiguous_width_is_wide);
        if width == 0 {
            self.attach_combining_char(ch);
            return;
        }

        // Mode 2027 UAX #29 grapheme cluster continuation (ZWJ GB11, Regional Indicator pairs
        // GB12/GB13, Indic conjuncts GB9c, and Hangul Jamo composition GB6).
        if self.modes.grapheme_cluster_mode
            && let Some((prev_row, prev_col)) = self.prev_cell_col()
        {
            let prev_cell = self.active_screen().lines[prev_row].cells[prev_col];
            if !prev_cell.is_empty() && !prev_cell.is_scaled_lead() && !prev_cell.is_scaled_spacer()
            {
                if prev_cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                    let cluster = self.graphemes.get(prev_cell.codepoint);
                    if cluster.len() + ch.len_utf8() <= MAX_GRAPHEME_BYTES
                        && should_join_grapheme_cluster(cluster, ch)
                    {
                        self.graphemes.append(ch, prev_cell.codepoint);
                        self.active_screen_mut().lines[prev_row].dirty = true;
                        return;
                    }
                } else if let Some(first) = char::from_u32(prev_cell.codepoint) {
                    let mut buf = [0u8; 4];
                    let first_str = first.encode_utf8(&mut buf);
                    if should_join_grapheme_cluster(first_str, ch) {
                        let mut joined = String::with_capacity(first_str.len() + ch.len_utf8());
                        joined.push(first);
                        joined.push(ch);
                        let id = self.graphemes.store(joined);
                        let scr = self.active_screen_mut();
                        scr.lines[prev_row].cells[prev_col].codepoint = id;
                        scr.lines[prev_row].cells[prev_col]
                            .flags
                            .insert(CellFlags::HAS_GRAPHEME);
                        scr.lines[prev_row].dirty = true;
                        self.maybe_compact_tables();
                        return;
                    }
                }
            }
        }

        let auto_wrap = self.modes.auto_wrap;
        let insert_mode = self.modes.insert_mode;
        let lr_mode = self.modes.left_right_margin_mode;
        let style_id = self.active_screen().cursor.style_id;
        let needs_fill = insert_mode
            || (auto_wrap && {
                let scr = self.active_screen();
                let (_, right_edge) = scr.horizontal_bounds(lr_mode);
                let cur_row_right =
                    right_edge.min(scr.lines[scr.cursor.row].effective_cols().saturating_sub(1));
                scr.cursor.pending_wrap || (width == 2 && scr.cursor.col >= cur_row_right)
            });
        let fill = if needs_fill {
            self.blank_cell(style_id)
        } else {
            Cell::EMPTY
        };

        let scr = self.active_screen_mut();
        let (left_edge, right_edge) = scr.horizontal_bounds(lr_mode);
        let link_id = scr.cursor.hyperlink_id;
        let mut flags = CellFlags::EMPTY;
        if link_id != 0 {
            flags.insert(CellFlags::HAS_HYPERLINK);
        }
        if scr.cursor.protected {
            flags.insert(CellFlags::PROTECTED);
        }

        let mut pushed = 0usize;
        let cur_row_right =
            right_edge.min(scr.lines[scr.cursor.row].effective_cols().saturating_sub(1));
        if scr.cursor.pending_wrap || (width == 2 && scr.cursor.col >= cur_row_right && auto_wrap) {
            if auto_wrap {
                if width == 2 && scr.cursor.col >= cur_row_right && !scr.cursor.pending_wrap {
                    Self::clear_wide_pair_if_split(scr, scr.cursor.row, cur_row_right);
                    scr.lines[scr.cursor.row].cells[cur_row_right] = fill;
                }
                pushed = Self::advance_wrapped_line(scr, left_edge, fill);
            } else {
                scr.cursor.col = cur_row_right
                    .saturating_sub(width - 1)
                    .max(left_edge.min(cur_row_right));
                scr.cursor.pending_wrap = false;
            }
        }

        let row = scr.cursor.row;
        let row_right = right_edge.min(scr.lines[row].effective_cols().saturating_sub(1));
        let col = scr.cursor.col.min(row_right);
        if insert_mode {
            Self::insert_blank_cells(scr, row, col, width, row_right, fill);
        }
        Self::clear_wide_pair_if_split(scr, row, col);

        if width == 2 && col < row_right {
            Self::clear_wide_pair_if_split(scr, row, col + 1);
            scr.lines[row].cells[col] =
                Cell::new(ch as u32, style_id, flags.union(CellFlags::WIDE), link_id);
            scr.lines[row].cells[col + 1] =
                Cell::new(0, style_id, flags.union(CellFlags::WIDE_SPACER), link_id);
        } else {
            scr.lines[row].cells[col] = Cell::new(ch as u32, style_id, flags, link_id);
        }
        scr.lines[row].dirty = true;

        if col + width > row_right {
            scr.cursor.col = row_right;
            scr.cursor.pending_wrap = true;
        } else {
            scr.cursor.col = col + width;
        }
        self.last_printed_char = Some(ch);
        self.anchor_display_offset_after_scroll(pushed);
    }

    fn execute_control(&mut self, byte: u8) {
        match byte {
            0x07 => {
                // BEL
                if let Some(ref mut cb) = self.callbacks.on_bell {
                    cb();
                }
            }
            0x08 => {
                // BS (with optional xterm Mode 45 reverse wraparound)
                let lr = self.modes.left_right_margin_mode;
                let rev_wrap = self.modes.reverse_wraparound && self.modes.auto_wrap;
                let scr = self.active_screen_mut();
                let left = if lr { scr.scroll_left } else { 0 };
                let right = if lr { scr.scroll_right } else { scr.cols() - 1 };
                if scr.cursor.pending_wrap {
                    scr.cursor.pending_wrap = false;
                } else if scr.cursor.col > left {
                    scr.cursor.col -= 1;
                } else if rev_wrap && scr.cursor.row > scr.scroll_top {
                    let prev_row = scr.cursor.row - 1;
                    if scr.lines[prev_row].is_wrapped {
                        scr.cursor.row = prev_row;
                        scr.cursor.col =
                            right.min(scr.lines[prev_row].effective_cols().saturating_sub(1));
                    }
                }
            }
            0x09 => {
                // HT
                let lr = self.modes.left_right_margin_mode;
                let tab_stops = &self.tab_stops;
                let scr = if self.modes.alternate_screen {
                    &mut self.alternate_screen
                } else {
                    &mut self.primary_screen
                };
                let right = if lr { scr.scroll_right } else { scr.cols() - 1 };
                scr.cursor.pending_wrap = false;
                let mut col = scr.cursor.col + 1;
                while col < right && col < tab_stops.len() && !tab_stops[col] {
                    col += 1;
                }
                scr.cursor.col = col.min(right);
            }
            0x0A..=0x0C => {
                // LF, VT, FF
                self.line_feed();
                if self.modes.line_feed_new_line_mode {
                    let lr = self.modes.left_right_margin_mode;
                    let scr = self.active_screen_mut();
                    scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                }
            }
            0x0D => {
                // CR
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
            }
            0x0E => {
                // SO (Shift Out -> invoke G1 into GL)
                self.charsets.active = 1;
            }
            0x0F => {
                // SI (Shift In -> invoke G0 into GL)
                self.charsets.active = 0;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], final_byte: u8) {
        if intermediates.is_empty() {
            match final_byte {
                0x37 => self.save_cursor(),    // '7' DECSC
                0x38 => self.restore_cursor(), // '8' DECRC
                0x44 => self.line_feed(),      // 'D' IND
                0x45 => {
                    // 'E' NEL
                    let lr = self.modes.left_right_margin_mode;
                    let scr = self.active_screen_mut();
                    scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                    self.line_feed();
                }
                0x48 => {
                    // 'H' HTS
                    let col = self.active_screen().cursor.col;
                    if let Some(stop) = self.tab_stops.get_mut(col) {
                        *stop = true;
                    }
                }
                0x4D => self.reverse_index(),                  // 'M' RI
                0x4E => self.charsets.single_shift = Some(2),  // 'N' SS2
                0x4F => self.charsets.single_shift = Some(3),  // 'O' SS3
                0x63 => self.hard_reset(),                     // 'c' RIS
                0x6E => self.charsets.active = 2,              // 'n' LS2
                0x6F => self.charsets.active = 3,              // 'o' LS3
                0x3D => self.modes.application_keypad = true,  // '=' DECKPAM
                0x3E => self.modes.application_keypad = false, // '>' DECKPNM
                _ => {}
            }
        } else if intermediates.len() == 1 && matches!(intermediates[0], b'(' | b')' | b'*' | b'+')
        {
            let bank = match intermediates[0] {
                b'(' => 0,
                b')' => 1,
                b'*' => 2,
                _ => 3,
            };
            let charset = match final_byte {
                b'0' => Charset::DecSpecialGraphics,
                b'A' => Charset::Uk,
                _ => Charset::Ascii,
            };
            self.charsets.g[bank] = charset;
        } else if intermediates == *b"#" {
            match final_byte {
                b'3' => self.set_current_line_size(LineSize::DoubleHeightTop),
                b'4' => self.set_current_line_size(LineSize::DoubleHeightBottom),
                b'5' => self.set_current_line_size(LineSize::Single),
                b'6' => self.set_current_line_size(LineSize::DoubleWidth),
                b'8' => {
                    // ESC # 8 (DECALN screen alignment test)
                    let scr = self.active_screen_mut();
                    let cell_e = Cell::new(b'E' as u32, 0, CellFlags::EMPTY, 0);
                    let cols = scr.cols();
                    for row in &mut scr.lines {
                        *row = GridRow::new(cols, cell_e);
                    }
                    scr.cursor.row = 0;
                    scr.cursor.col = 0;
                    scr.cursor.pending_wrap = false;
                    scr.reset_margins();
                    scr.full_dirty = true;
                }
                _ => {}
            }
        }
    }

    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8) {
        self.handle_csi(params, intermediates, final_byte);
    }

    fn osc_dispatch(&mut self, payload: &[u8]) {
        self.handle_osc(payload);
    }

    fn dcs_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        final_byte: u8,
        payload: &[u8],
    ) {
        self.handle_dcs(params, intermediates, final_byte, payload);
    }

    fn apc_dispatch(&mut self, payload: &[u8]) {
        self.handle_apc(payload);
    }
}
