//! Client-side [`RemoteTerminalState`] snapshot, selection, and GPUI [`TermSnapshot`] adapter.

use super::*;

/// Client-side state for a remote Terminal buffer (rendered by `TerminalElement`
/// without spawning a local PTY!).
#[derive(Debug, Clone)]
pub(crate) struct RemoteTerminalState {
    pub term_id: u64,
    pub buffer_name: String,
    pub host_alias: String,
    pub remote_buf_id: BufferId,
    pub snapshot: WireTermSnapshot,
    pub title: String,
    pub exited: bool,
    pub last_sent_size: Option<(u16, u16)>,
    /// Per-client scrollback offset (0 = live bottom; >0 = lines above bottom).
    pub display_offset: usize,
    /// Most recent `ClientMsg::TermScroll` request id in flight, so stale
    /// scrollback pages are ignored while anchored offset adjustments still accept
    /// the current page.
    pub latest_scroll_req_id: Option<u64>,
    /// Cached viewport rows fetched via `ClientMsg::TermScroll` when scrolled up.
    pub scrolled_lines: Option<Vec<WireTermRow>>,
    /// Cached OSC 133 prompt marks for the scrolled viewport.
    pub scrolled_prompt_marks: Vec<(usize, WireTermPromptMark)>,
    /// Active mouse text selection inside the visible remote viewport.
    pub selection: Option<crate::terminal::TermSelection>,
    /// Selection drag anchor `(row, col, side)` for mouse drag-selection.
    pub selection_anchor: Option<(usize, usize, crate::terminal::Side)>,
}

fn dim_rgb_u32(hex: u32) -> u32 {
    let r = (((hex >> 16) & 0xff) * 2 / 3) & 0xff;
    let g = (((hex >> 8) & 0xff) * 2 / 3) & 0xff;
    let b = ((hex & 0xff) * 2 / 3) & 0xff;
    (r << 16) | (g << 8) | b
}

impl RemoteTerminalState {
    pub(crate) fn new(
        term_id: u64,
        buffer_name: String,
        host_alias: String,
        remote_buf_id: BufferId,
        snapshot: WireTermSnapshot,
    ) -> Self {
        let title = snapshot.title.clone();
        let exited = snapshot.exited;
        Self {
            term_id,
            buffer_name,
            host_alias,
            remote_buf_id,
            snapshot,
            title,
            exited,
            last_sent_size: None,
            display_offset: 0,
            latest_scroll_req_id: None,
            scrolled_lines: None,
            scrolled_prompt_marks: Vec::new(),
            selection: None,
            selection_anchor: None,
        }
    }

    pub(crate) fn active_lines(&self) -> &[WireTermRow] {
        if self.display_offset > 0
            && let Some(lines) = self.scrolled_lines.as_deref()
        {
            return lines;
        }
        &self.snapshot.lines
    }

    pub(crate) fn active_prompt_marks(&self) -> &[(usize, WireTermPromptMark)] {
        if self.display_offset > 0 && self.scrolled_lines.is_some() {
            return &self.scrolled_prompt_marks;
        }
        &self.snapshot.prompt_marks
    }

    pub(crate) fn selection_start(&mut self, row: usize, col: usize, side: crate::terminal::Side) {
        self.selection_anchor = Some((row, col, side));
        self.selection = None;
    }

    pub(crate) fn selection_update(&mut self, row: usize, col: usize, side: crate::terminal::Side) {
        let Some((ar, ac, a_side)) = self.selection_anchor else {
            return;
        };
        if ar == row && ac == col && a_side == side {
            self.selection = None;
            return;
        }
        let cols = (self.snapshot.cols as usize).max(1);
        let (sr, sc, er, ec) = if (ar, ac) <= (row, col) {
            let start_c = if a_side == crate::terminal::Side::Right && ac + 1 < cols {
                ac + 1
            } else {
                ac
            };
            let end_c = if side == crate::terminal::Side::Left {
                col.saturating_sub(1)
            } else {
                col
            };
            (ar, start_c, row, end_c)
        } else {
            let start_c = if side == crate::terminal::Side::Right && col + 1 < cols {
                col + 1
            } else {
                col
            };
            let end_c = if a_side == crate::terminal::Side::Left {
                ac.saturating_sub(1)
            } else {
                ac
            };
            (row, start_c, ar, end_c)
        };
        if sr == er && ec < sc {
            self.selection = None;
            return;
        }
        self.selection = Some(crate::terminal::TermSelection {
            start_row: sr as i32,
            start_col: sc,
            end_row: er as i32,
            end_col: ec,
            is_block: false,
        });
    }

    pub(crate) fn selection_clear(&mut self) {
        self.selection = None;
        self.selection_anchor = None;
    }

    pub(crate) fn selection_text(&self) -> Option<String> {
        let sel = self.selection?;
        let rows = (self.snapshot.rows as usize).max(1);
        let cols = (self.snapshot.cols as usize).max(1);
        if sel.end_row < 0 || sel.start_row >= rows as i32 {
            return None;
        }
        let first = sel.start_row.max(0) as usize;
        let last = (sel.end_row as usize).min(rows - 1);
        let active = self.active_lines();
        let mut grid: Vec<Vec<char>> = vec![vec![' '; cols]; rows];
        for row_data in active {
            if row_data.row >= rows {
                continue;
            }
            let mut c = 0usize;
            for run in &row_data.runs {
                for ch in run.text.chars() {
                    let w = ch.width().unwrap_or(1).max(1);
                    if c < cols {
                        grid[row_data.row][c] = ch;
                    }
                    c += w;
                }
            }
        }
        let mut out_lines = Vec::new();
        for (r, row_chars) in grid.iter().enumerate().take(last + 1).skip(first) {
            let c0 = if sel.start_row == r as i32 {
                sel.start_col.min(cols)
            } else {
                0
            };
            let c1 = if sel.end_row == r as i32 {
                (sel.end_col + 1).min(cols)
            } else {
                cols
            };
            if c0 >= c1 {
                out_lines.push(String::new());
            } else {
                let s: String = row_chars[c0..c1].iter().collect();
                out_lines.push(s.trim_end_matches(' ').to_string());
            }
        }
        let text = out_lines.join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// Convert the cached wire terminal grid into a GPUI-renderable [`crate::terminal::TermSnapshot`],
    /// resolving ANSI 0..=15 palette indices against the client's local theme.
    pub(crate) fn to_term_snapshot(
        &self,
        default_fg: u32,
        default_bg: u32,
        ansi: &[u32; 16],
        bold_is_bright: bool,
        image_cache: &HashMap<PathBuf, CachedImage>,
    ) -> crate::terminal::TermSnapshot {
        let rows = (self.snapshot.rows as usize).max(1);
        let cols = (self.snapshot.cols as usize).max(1);
        let mut cells = Vec::new();
        for row in self.active_lines() {
            let row_idx = row.row;
            if row_idx >= rows {
                continue;
            }
            let mut col = 0usize;
            for run in &row.runs {
                let bold = (run.flags & 1) != 0;
                let italic = (run.flags & 2) != 0;
                let legacy_underline = (run.flags & 4) != 0;
                let dim = (run.flags & 8) != 0;
                let inverse = (run.flags & 16) != 0;
                let strikethrough = (run.flags & 32) != 0;

                let mut fg = if let Some(idx) = run.fg_ansi {
                    let eff = if bold_is_bright && bold && idx < 8 {
                        (idx + 8) as usize
                    } else {
                        (idx as usize).min(15)
                    };
                    ansi[eff]
                } else {
                    run.fg.unwrap_or(default_fg)
                };
                let mut bg_val = if let Some(idx) = run.bg_ansi {
                    ansi[(idx as usize).min(15)]
                } else {
                    run.bg.unwrap_or(default_bg)
                };
                let mut has_bg = run.bg_ansi.is_some() || run.bg.is_some();
                if inverse {
                    std::mem::swap(&mut fg, &mut bg_val);
                    has_bg = bg_val != default_bg;
                }
                if dim {
                    fg = dim_rgb_u32(fg);
                }
                let bg = has_bg.then_some(bg_val).filter(|&c| c != default_bg);
                let underline_style = if run.underline_style != 0 {
                    crate::terminal::TermUnderline::from_u8(run.underline_style)
                        .unwrap_or(crate::terminal::TermUnderline::Single)
                } else if legacy_underline {
                    crate::terminal::TermUnderline::Single
                } else {
                    crate::terminal::TermUnderline::None
                };

                for g in
                    unicode_segmentation::UnicodeSegmentation::graphemes(run.text.as_str(), true)
                {
                    let ch = g.chars().next().unwrap_or(' ');
                    let w = unicode_width::UnicodeWidthStr::width(g).clamp(1, 2);
                    let wide = w == 2;
                    let grapheme = (g.chars().count() > 1).then(|| g.to_string());
                    if ch != ' '
                        || grapheme.is_some()
                        || bg.is_some()
                        || underline_style != crate::terminal::TermUnderline::None
                        || strikethrough
                        || run.has_hyperlink
                    {
                        cells.push(crate::terminal::TermCell {
                            col,
                            row: row_idx,
                            ch,
                            grapheme,
                            fg,
                            bg,
                            bold,
                            italic,
                            underline_style,
                            underline_color: run.underline_color,
                            strikethrough,
                            has_hyperlink: run.has_hyperlink,
                            wide,
                        });
                    }
                    col += w;
                }
            }
        }

        let cursor = if self.display_offset == 0 && self.snapshot.cursor_visible {
            Some(crate::terminal::TermCursor {
                col: self.snapshot.cursor_col as usize,
                row: self.snapshot.cursor_row as usize,
                shape: u8_to_cursor_shape(self.snapshot.cursor_shape),
            })
        } else {
            None
        };

        let mut prompt_marks = vec![None; rows];
        for &(r, mark) in self.active_prompt_marks() {
            if r < rows {
                prompt_marks[r] = Some(match mark {
                    WireTermPromptMark::Prompt => crate::terminal::TermPromptMark::Prompt,
                    WireTermPromptMark::Success => crate::terminal::TermPromptMark::Success,
                    WireTermPromptMark::Failure { code } => {
                        crate::terminal::TermPromptMark::Failure(code)
                    }
                });
            }
        }

        let mut images = Vec::new();
        if self.display_offset == 0 && !self.snapshot.images.is_empty() {
            let blob_dir = multiplexer_cache_dir().join("blobs");
            for pl in &self.snapshot.images {
                let sha = pl.sha256.to_ascii_lowercase();
                let path = blob_dir.join(format!("{sha}.png"));
                if let Some(cached) = image_cache.get(&path) {
                    images.push(crate::terminal::TermImagePlacement {
                        image: cached.data.clone(),
                        row: pl.row,
                        col: pl.col,
                        columns: pl.columns,
                        rows: pl.rows,
                        pixel_width: if pl.pixel_width > 0 {
                            pl.pixel_width
                        } else {
                            cached.width
                        },
                        pixel_height: if pl.pixel_height > 0 {
                            pl.pixel_height
                        } else {
                            cached.height
                        },
                        cell_x_offset: 0,
                        cell_y_offset: 0,
                        z_index: pl.z_index,
                    });
                }
            }
        }

        crate::terminal::TermSnapshot {
            cols,
            rows,
            cells,
            row_line_sizes: vec![crate::terminal::TermLineSize::Single; rows],
            scaled_texts: Vec::new(),
            cursor,
            selection: self.selection,
            prompt_marks,
            images,
            display_offset: self.display_offset,
            scrollback_count: self.snapshot.scrollback_count,
        }
    }
}
