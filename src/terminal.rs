//! Embedded terminal emulator backend, built on [`rustty`].
//!
//! `rustty` gives us a modern, pure-Rust VT500 / xterm / Ghostty-inspired core —
//! cross-platform PTY management, streaming VT parser, 12-byte packed cell grid,
//! scrollback with soft-wrap reflow, Kitty Keyboard & Graphics protocols, Mode 2026
//! synchronized output, and OSC 7 / 8 / 52 / 133 support — with no renderer of its
//! own. This module owns one [`Terminal`] per running shell: it spawns the PTY via
//! [`rustty::TerminalSession`], forwards redraw / title / child-exit events over a
//! channel to the editor, and builds a plain-data [`TermSnapshot`] for
//! `TerminalElement` in `src/element/terminal.rs`.

use std::collections::HashMap;
use std::path::PathBuf;

use futures::channel::mpsc::UnboundedSender;
pub use rustty::Side;
use rustty::{
    CellFlags, CursorShape, SelectionMode, ShellCommand, StyleFlags, TerminalConfiguration,
    TerminalEvent, TerminalObservation, TerminalRgb, TerminalSession, UnderlineStyle,
};

/// How many lines of scrollback each terminal keeps.
const SCROLLING_HISTORY: usize = 10_000;

/// Grid dimensions (columns × visible lines).
#[derive(Clone, Copy)]
pub struct TermSize {
    pub columns: usize,
    pub screen_lines: usize,
}

/// The terminal events the editor reacts to.
#[derive(Debug, Clone)]
pub enum TermEvent {
    /// New grid content — the editor should re-render.
    Wakeup,
    /// The program set the window title (e.g. shell `\e]0;…\a`).
    Title(String),
    /// The child process exited; the terminal is now dead.
    Exit,
}

/// One running terminal: the backing [`TerminalSession`], observer token, and
/// current cell-grid dimensions.
pub struct Terminal {
    pub id: u64,
    /// Name of the editor buffer this terminal is displayed in.
    pub buffer_name: String,
    /// The latest window/shell title, shown in the mode line.
    pub title: String,
    /// Set once the child process has exited.
    pub exited: bool,
    session: TerminalSession,
    _observation: TerminalObservation,
    size: TermSize,
}

impl Terminal {
    /// Spawn a shell in a new PTY and start streaming its output.
    ///
    /// `columns`/`screen_lines` are the initial cell grid; `cell_width`/
    /// `cell_height` are the pixel size of one cell (so programs that query the
    /// pixel viewport get sane numbers). `program` of `None` uses the user's
    /// login shell.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        buffer_name: String,
        columns: usize,
        screen_lines: usize,
        cell_width: u16,
        cell_height: u16,
        program: Option<(String, Vec<String>)>,
        working_directory: Option<PathBuf>,
        extra_env: &crate::process::EnvOverrides,
        tx: UnboundedSender<(u64, TermEvent)>,
    ) -> std::io::Result<Self> {
        let columns = columns.max(1);
        let screen_lines = screen_lines.max(1);

        let mut env = HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        extra_env.apply_to_map(&mut env);

        let command = match program {
            Some((prog, args)) => ShellCommand::command(prog, args, working_directory, env),
            None => ShellCommand::default_shell(true, working_directory, env, false),
        };

        let config = TerminalConfiguration {
            cols: columns,
            rows: screen_lines,
            max_scrollback: SCROLLING_HISTORY,
            term: "xterm-256color".to_string(),
            term_program: "Macros".to_string(),
            term_program_version: env!("CARGO_PKG_VERSION").to_string(),
            ..TerminalConfiguration::default()
        };

        let session = TerminalSession::new(config);
        let observation = session.add_observer(move |event| {
            let mapped = match event {
                TerminalEvent::DidUpdate { .. } => TermEvent::Wakeup,
                TerminalEvent::TitleChanged(t) => TermEvent::Title(t),
                TerminalEvent::ProcessExited { .. } => TermEvent::Exit,
                _ => return,
            };
            let _ = tx.unbounded_send((id, mapped));
        });

        session
            .start(&command, cell_width.max(1), cell_height.max(1))
            .map_err(std::io::Error::from)?;

        Ok(Self {
            id,
            buffer_name,
            title: String::new(),
            exited: false,
            session,
            _observation: observation,
            size: TermSize {
                columns,
                screen_lines,
            },
        })
    }

    /// Send raw bytes to the PTY (already-encoded key input).
    pub fn input(&self, bytes: Vec<u8>) {
        self.session.send_bytes(bytes);
    }

    /// Encode a [`rustty::KeyEvent`] respecting this terminal's live modes
    /// (`DECCKM` application cursor keys and Kitty Keyboard Protocol flags).
    pub fn encode_key(&self, event: &rustty::KeyEvent) -> Vec<u8> {
        self.session.encode_key(event)
    }

    /// Send pasted text to the PTY, wrapping in bracketed paste markers when
    /// Mode 2004 is enabled by the running program.
    pub fn paste(&self, text: &str) {
        self.session.send_paste(text);
    }

    /// Scroll the display by `delta` lines (positive = toward older scrollback).
    pub fn scroll(&self, delta: i32) {
        self.session.scroll(delta);
    }

    /// Reset the view to the bottom (live) region — called on input so typing
    /// snaps back from scrollback, matching every real terminal.
    pub fn scroll_to_bottom(&self) {
        self.session.scroll_to_bottom();
    }

    /// Resize the grid to `columns × screen_lines`, no-op if unchanged. Resizes
    /// both the in-memory grid (with soft-wrap reflow) and the PTY.
    pub fn resize(
        &mut self,
        columns: usize,
        screen_lines: usize,
        cell_width: u16,
        cell_height: u16,
    ) {
        let columns = columns.max(1);
        let screen_lines = screen_lines.max(1);
        if columns == self.size.columns && screen_lines == self.size.screen_lines {
            return;
        }
        self.size = TermSize {
            columns,
            screen_lines,
        };
        let px_w = columns.saturating_mul(cell_width.max(1) as usize);
        let px_h = screen_lines.saturating_mul(cell_height.max(1) as usize);
        self.session.resize(columns, screen_lines, px_w, px_h);
    }

    // --- Mouse selection (grid-based, via rustty's `TerminalSelection`) ---

    /// Begin a text selection at viewport cell `(row, col)`. `side` picks the
    /// half of the cell (so the anchor sits between cells naturally).
    pub fn selection_start(&self, row: usize, col: usize, side: Side) {
        self.session.selection_start(row, col, side);
    }

    /// Extend the in-progress selection to viewport cell `(row, col)`.
    pub fn selection_update(&self, row: usize, col: usize, side: Side) {
        self.session.selection_update(row, col, side);
    }

    pub fn selection_clear(&self) {
        self.session.selection_clear();
    }

    /// The current selection's text, or `None` when there's no (non-empty)
    /// selection.
    pub fn selection_text(&self) -> Option<String> {
        self.session.selection_text()
    }

    /// Build a plain-data snapshot of the visible grid for rendering. `default_fg`
    /// / `default_bg` are the editor theme's terminal colors (`0xRRGGBB`), used
    /// for cells that reference the default foreground/background; `ansi` is the
    /// theme's 16 system colors (see [`DEFAULT_ANSI16`]).
    pub fn snapshot(&self, default_fg: u32, default_bg: u32, ansi: &[u32; 16]) -> TermSnapshot {
        let dfg = TerminalRgb::from_hex(default_fg);
        let dbg = TerminalRgb::from_hex(default_bg);
        let sys = ansi.map(TerminalRgb::from_hex);

        self.session.with_terminal(|term, sel| {
            let snap = term.snapshot(true);
            let rows = snap.rows;
            let cols = snap.cols;

            let mut cells = Vec::new();
            for (r, row) in snap.lines.iter().enumerate().take(rows) {
                for (c, &cell) in row.cells.iter().enumerate().take(cols) {
                    if cell.is_wide_spacer() {
                        continue;
                    }
                    let style = snap.styles.get(cell.style_id);
                    let mut fg_rgb = snap.palette.resolve_with_host_theme(
                        style.foreground,
                        true,
                        &sys,
                        dfg,
                        dbg,
                    );
                    let mut bg_rgb = snap.palette.resolve_with_host_theme(
                        style.background,
                        false,
                        &sys,
                        dfg,
                        dbg,
                    );
                    if style.flags.contains(StyleFlags::INVERSE) {
                        std::mem::swap(&mut fg_rgb, &mut bg_rgb);
                    }
                    if style.flags.contains(StyleFlags::FAINT) {
                        fg_rgb = fg_rgb.dim();
                    }
                    let paint_bg = bg_rgb != dbg;
                    let underline = style.underline_style != UnderlineStyle::None;

                    let ch = if cell.is_empty() || style.flags.contains(StyleFlags::INVISIBLE) {
                        ' '
                    } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                        snap.graphemes
                            .get(cell.codepoint)
                            .chars()
                            .next()
                            .unwrap_or(' ')
                    } else {
                        char::from_u32(cell.codepoint).unwrap_or(' ')
                    };

                    if ch == ' ' && !paint_bg && !underline {
                        continue;
                    }
                    cells.push(TermCell {
                        col: c,
                        row: r,
                        ch,
                        fg: fg_rgb.to_hex(),
                        bg: paint_bg.then(|| bg_rgb.to_hex()),
                        bold: style.flags.contains(StyleFlags::BOLD),
                        italic: style.flags.contains(StyleFlags::ITALIC),
                        underline,
                        wide: cell.is_wide(),
                    });
                }
            }

            let cursor = if !snap.cursor.visible {
                None
            } else {
                let crow = snap.cursor.row + snap.display_offset;
                let ccol = snap.cursor.col;
                if crow < rows && ccol < cols {
                    Some(TermCursor {
                        col: ccol,
                        row: crow,
                        block: !matches!(snap.cursor.shape, CursorShape::Bar),
                    })
                } else {
                    None
                }
            };

            let viewport_top = snap.scrollback_count.saturating_sub(snap.display_offset) as i32;
            let selection = sel.and_then(|s| {
                let (start, end) = s.resolved_range(cols)?;
                Some(TermSelection {
                    start_row: start.line as i32 - viewport_top,
                    start_col: start.col,
                    end_row: end.line as i32 - viewport_top,
                    end_col: end.col,
                    is_block: s.mode == SelectionMode::Block,
                })
            });

            TermSnapshot {
                cols,
                rows,
                cells,
                cursor,
                selection,
            }
        })
    }
}

/// A plain-data render snapshot of the visible terminal grid — decoupled from
/// the backend so `element/terminal.rs` stays backend-agnostic.
pub struct TermSnapshot {
    pub cols: usize,
    pub rows: usize,
    /// Only the cells worth drawing (non-blank glyph, non-default background, or
    /// underline). Everything else is the terminal background.
    pub cells: Vec<TermCell>,
    pub cursor: Option<TermCursor>,
    /// The active mouse selection, if any (viewport rows; may extend off-screen).
    pub selection: Option<TermSelection>,
}

/// A selection region in viewport coordinates. Rows are `i32` because the
/// selection may start above or end below the visible area when scrolled.
pub struct TermSelection {
    pub start_row: i32,
    pub start_col: usize,
    pub end_row: i32,
    pub end_col: usize,
    pub is_block: bool,
}

/// One drawable terminal cell at grid position `(col, row)`.
pub struct TermCell {
    pub col: usize,
    pub row: usize,
    pub ch: char,
    /// Foreground color, `0xRRGGBB`.
    pub fg: u32,
    /// Background color, `0xRRGGBB`; `None` means the default terminal background.
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// A double-width (CJK/emoji) glyph: it owns this column *and* the next,
    /// whose spacer cell is omitted from the snapshot.
    pub wide: bool,
}

pub struct TermCursor {
    pub col: usize,
    pub row: usize,
    /// Block cursor (vs. a thin beam).
    pub block: bool,
}

/// The 16 system colors used when a theme sets no `terminal-color-N` face —
/// VS Code's terminal palette, legible on both dark and light backgrounds.
pub const DEFAULT_ANSI16: [u32; 16] = [
    0x000000, // 0 black
    0xcd3131, // 1 red
    0x0dbc79, // 2 green
    0xe5e510, // 3 yellow
    0x2472c8, // 4 blue
    0xbc3fbc, // 5 magenta
    0x11a8cd, // 6 cyan
    0xe5e5e5, // 7 white
    0x666666, // 8 bright black
    0xf14c4c, // 9 bright red
    0x23d18b, // 10 bright green
    0xf5f543, // 11 bright yellow
    0x3b8eea, // 12 bright blue
    0xd670d6, // 13 bright magenta
    0x29b8db, // 14 bright cyan
    0xffffff, // 15 bright white
];

#[cfg(test)]
mod tests {
    use rustty::{ColorPalette, TerminalColor};

    use super::*;

    /// The xterm palette ramps are correct at a few known points.
    #[test]
    fn ansi256_palette_points() {
        let pal = ColorPalette::default_256_palette();
        assert_eq!(pal[16], TerminalRgb::new(0, 0, 0));
        assert_eq!(pal[231], TerminalRgb::new(255, 255, 255));
        assert_eq!(pal[232], TerminalRgb::new(8, 8, 8));
        assert_eq!(
            pal[255],
            TerminalRgb::new(8 + 23 * 10, 8 + 23 * 10, 8 + 23 * 10)
        );
    }

    /// System colors 0–15 come from the theme palette, an OSC 4 override still
    /// wins, and 16+ use the xterm cube.
    #[test]
    fn theme_palette_resolves_system_colors() {
        let mut sys = [TerminalRgb::new(0, 0, 0); 16];
        sys[1] = TerminalRgb::new(0xf1, 0x4c, 0x4c);
        let mut palette = ColorPalette::default();
        let (fg, bg) = (TerminalRgb::new(1, 2, 3), TerminalRgb::new(4, 5, 6));
        let r = |c, pal: &ColorPalette| pal.resolve_with_host_theme(c, true, &sys, fg, bg);
        assert_eq!(r(TerminalColor::Palette(1), &palette), sys[1]);
        assert_eq!(r(TerminalColor::Palette(1), &palette).dim(), sys[1].dim());
        assert_eq!(
            r(TerminalColor::Palette(196), &palette),
            TerminalRgb::new(255, 0, 0)
        );
        palette.set_override(1, TerminalRgb::new(9, 9, 9));
        assert_eq!(
            r(TerminalColor::Palette(1), &palette),
            TerminalRgb::new(9, 9, 9)
        );
    }

    /// End-to-end: spawn a real shell, run a command, and confirm its output
    /// reaches the grid snapshot — exercises PTY + parser + grid + snapshot.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn shell_output_lands_in_grid() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            1,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "printf ZXCV".to_string()],
            )),
            None,
            &Default::default(),
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut found = String::new();
        while std::time::Instant::now() < deadline {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16);
            found = snap.cells.iter().map(|c| c.ch).collect();
            if found.contains("ZXCV") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            found.contains("ZXCV"),
            "expected shell output in grid, got {found:?}"
        );
    }

    /// A DA1 query (`\e[c`) gets answered over the PTY — fish 4 stalls 10s at
    /// startup without the reply.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn device_attribute_query_is_answered() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            3,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/bash".to_string(),
                vec![
                    "-c".to_string(),
                    "stty -echo -icanon; printf '\\e[c'; IFS= read -rs -d c -t 3 r && printf DA1OK"
                        .to_string(),
                ],
            )),
            None,
            &Default::default(),
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut found = String::new();
        while std::time::Instant::now() < deadline {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16);
            found = snap.cells.iter().map(|c| c.ch).collect();
            if found.contains("DA1OK") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(found.contains("DA1OK"), "no DA1 reply; grid was {found:?}");
    }

    /// A grid selection extracts the selected text — drives `selection_*`.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn selection_extracts_text() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            2,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "printf ABCD".to_string()],
            )),
            None,
            &Default::default(),
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16);
            let row0: String = snap.cells.iter().map(|c| c.ch).collect();
            if row0.contains("ABCD") || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        term.selection_start(0, 0, Side::Left);
        term.selection_update(0, 3, Side::Right);
        let text = term.selection_text().unwrap_or_default();
        assert!(text.contains("ABCD"), "selection text was {text:?}");

        term.selection_clear();
        assert_eq!(term.selection_text(), None);
    }
}
