//! Complete CSI sequence dispatcher for [`Terminal`]: cursor motion, editing, erasing, SGR
//! (256-color, 24-bit TrueColor, colon subparams, underline styles, underline color), DECSET/DECRST
//! private modes, Kitty Keyboard Protocol (`CSI ... u`), scroll regions, XTWINOPS, DECSCUSR,
//! DECRQM, DA1/DA2/DSR/CPR, and XTVERSION.

use crate::cell::Cell;
use crate::grid::{CursorShape, CursorState};
use crate::input::KittyKeyboardFlags;
use crate::modes::{MouseEncoding, MouseTrackingMode};
use crate::parser::{CsiParams, VtActionHandler};
use crate::style::{CellStyle, StyleFlags, TerminalColor, UnderlineStyle};
use crate::terminal::Terminal;

impl Terminal {
    pub(crate) fn handle_csi(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8) {
        let prefix = params.private_prefix;

        // Kitty Keyboard Protocol (`CSI > flags u`, `CSI < n u`, `CSI ? u`, `CSI = flags ; mode u`)
        if final_byte == b'u' && intermediates.is_empty() && prefix != 0 {
            self.handle_kitty_keyboard_csi(prefix, params);
            return;
        }

        // DECSET / DECRST (`CSI ? ... h/l`) & DECRQM (`CSI ? mode $ p`)
        if prefix == b'?' {
            if intermediates.is_empty() && (final_byte == b'h' || final_byte == b'l') {
                self.handle_private_modes(params, final_byte == b'h');
                return;
            }
            if intermediates == *b"$" && final_byte == b'p' {
                self.handle_decrqm(params.get(0), true);
                return;
            }
            return;
        }

        // Secondary DA (`CSI > c`) & XTVERSION (`CSI > q`)
        if prefix == b'>' {
            if final_byte == b'c' {
                self.emit_response("\x1b[>1;10;0c");
            } else if final_byte == b'q' {
                let ver = env!("CARGO_PKG_VERSION");
                self.emit_response(&format!("\x1bP>|Rustty {ver}\x1b\\"));
            }
            return;
        }

        // DECSCUSR (`CSI n SP q`): cursor shape
        if intermediates == *b" " && final_byte == b'q' {
            self.handle_cursor_shape(params.param(0, 1));
            return;
        }

        // Soft reset (`DECSTR`: `CSI ! p`)
        if intermediates == *b"!" && final_byte == b'p' {
            self.soft_reset();
            return;
        }

        if prefix != 0 || !intermediates.is_empty() {
            return;
        }

        match final_byte {
            b'@' => {
                // ICH (Insert Characters)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let right = if lr { scr.scroll_right } else { scr.cols() - 1 };
                let (row, col) = (scr.cursor.row, scr.cursor.col);
                Self::insert_blank_cells(scr, row, col, n, right, fill);
            }

            b'A' => {
                // CUU (Cursor Up)
                let n = params.param(0, 1);
                let scr = self.active_screen_mut();
                let top = if scr.cursor.row >= scr.scroll_top {
                    scr.scroll_top
                } else {
                    0
                };
                scr.cursor.row = scr.cursor.row.saturating_sub(n).max(top);
                scr.cursor.pending_wrap = false;
            }

            b'B' | b'e' => {
                // CUD / VPR (Cursor Down)
                let n = params.param(0, 1);
                let scr = self.active_screen_mut();
                let bottom = if scr.cursor.row <= scr.scroll_bottom {
                    scr.scroll_bottom
                } else {
                    scr.rows() - 1
                };
                scr.cursor.row = (scr.cursor.row + n).min(bottom);
                scr.cursor.pending_wrap = false;
            }

            b'C' | b'a' => {
                // CUF / HPR (Cursor Forward)
                let n = params.param(0, 1);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let right = if lr { scr.scroll_right } else { scr.cols() - 1 };
                scr.cursor.col = (scr.cursor.col + n).min(right);
                scr.cursor.pending_wrap = false;
            }

            b'D' => {
                // CUB (Cursor Backward)
                let n = params.param(0, 1);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let left = if lr { scr.scroll_left } else { 0 };
                scr.cursor.col = scr.cursor.col.saturating_sub(n).max(left);
                scr.cursor.pending_wrap = false;
            }

            b'E' => {
                // CNL (Cursor Next Line)
                let n = params.param(0, 1);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                scr.cursor.row = (scr.cursor.row + n).min(scr.scroll_bottom);
                scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
            }

            b'F' => {
                // CPL (Cursor Preceding Line)
                let n = params.param(0, 1);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                scr.cursor.row = scr.cursor.row.saturating_sub(n).max(scr.scroll_top);
                scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
            }

            b'G' | b'`' => {
                // CHA / HPA (Cursor Horizontal Absolute)
                let col = params.param(0, 1) - 1;
                let origin_lr = self.modes.origin_mode && self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let (base_col, max_col) = scr.horizontal_bounds(origin_lr);
                scr.cursor.col = (base_col + col).clamp(base_col, max_col);
                scr.cursor.pending_wrap = false;
            }

            b'H' | b'f' => {
                // CUP / HVP (Cursor Position)
                let row = params.param(0, 1) - 1;
                let col = params.param(1, 1) - 1;
                let origin = self.modes.origin_mode;
                let origin_lr = origin && self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let (base_row, max_row) = scr.vertical_bounds(origin);
                let (base_col, max_col) = scr.horizontal_bounds(origin_lr);
                scr.cursor.row = (base_row + row).clamp(base_row, max_row);
                scr.cursor.col = (base_col + col).clamp(base_col, max_col);
                scr.cursor.pending_wrap = false;
            }

            b'I' => {
                // CHT (Cursor Forward Tabulation)
                let n = params.param(0, 1);
                for _ in 0..n {
                    self.execute_control(0x09);
                }
            }

            b'J' => self.erase_in_display(params.get(0)),
            b'K' => self.erase_in_line(params.get(0)),

            b'L' => {
                // IL (Insert Lines)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                if scr.cursor.row >= scr.scroll_top && scr.cursor.row <= scr.scroll_bottom {
                    let saved_top = scr.scroll_top;
                    scr.scroll_top = scr.cursor.row;
                    scr.scroll_down(n, fill);
                    scr.scroll_top = saved_top;
                    scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                }
            }

            b'M' => {
                // DL (Delete Lines)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                if scr.cursor.row >= scr.scroll_top && scr.cursor.row <= scr.scroll_bottom {
                    let saved_top = scr.scroll_top;
                    let was_alt = scr.is_alternate_screen;
                    scr.is_alternate_screen = true; // DL never pushes into scrollback
                    scr.scroll_top = scr.cursor.row;
                    scr.scroll_up(n, fill);
                    scr.scroll_top = saved_top;
                    scr.is_alternate_screen = was_alt;
                    scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                }
            }

            b'P' => {
                // DCH (Delete Characters)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let row = scr.cursor.row;
                let col = scr.cursor.col;
                let right = if lr { scr.scroll_right } else { scr.cols() - 1 };
                if col <= right {
                    let del = n.min(right - col + 1);
                    // Repair any wide glyphs split by the deletion boundaries.
                    if scr.lines[row].cells[col].is_wide_spacer() {
                        if col > 0 && scr.lines[row].cells[col - 1].is_wide() {
                            scr.lines[row].cells[col - 1] = Cell::EMPTY;
                        }
                        scr.lines[row].cells[col] = Cell::EMPTY;
                    }
                    if col + del <= right && scr.lines[row].cells[col + del].is_wide_spacer() {
                        scr.lines[row].cells[col + del] = Cell::EMPTY;
                    }
                    if right + 1 < scr.cols() && scr.lines[row].cells[right + 1].is_wide_spacer() {
                        scr.lines[row].cells[right + 1] = Cell::EMPTY;
                    }
                    if col + del <= right {
                        for c in col..=(right - del) {
                            scr.lines[row].cells[c] = scr.lines[row].cells[c + del];
                        }
                    }
                    scr.lines[row].cells[(right + 1 - del)..=right].fill(fill);
                    scr.lines[row].dirty = true;
                }
            }

            b'S' => {
                // SU (Scroll Up)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let pushed = self.active_screen_mut().scroll_up(n, fill);
                self.anchor_display_offset_after_scroll(pushed);
            }

            b'T' => {
                // SD (Scroll Down)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                self.active_screen_mut().scroll_down(n, fill);
            }

            b'X' => {
                // ECH (Erase Characters)
                let n = params.param(0, 1);
                let fill = self.blank_cell(self.active_screen().cursor.style_id);
                let scr = self.active_screen_mut();
                let row = scr.cursor.row;
                let start = scr.cursor.col;
                let end = (start + n).saturating_sub(1).min(scr.cols() - 1);
                if start <= end {
                    Self::clear_wide_pair_if_split(scr, row, start);
                    if end != start {
                        Self::clear_wide_pair_if_split(scr, row, end);
                    }
                    scr.lines[row].cells[start..=end].fill(fill);
                    scr.lines[row].dirty = true;
                }
            }

            b'Z' => {
                // CBT (Cursor Backward Tabulation)
                let n = params.param(0, 1);
                let lr = self.modes.left_right_margin_mode;
                let tab_stops = &self.tab_stops;
                let scr = if self.modes.alternate_screen {
                    &mut self.alternate_screen
                } else {
                    &mut self.primary_screen
                };
                let left = if lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
                for _ in 0..n {
                    let mut col = scr.cursor.col.saturating_sub(1);
                    while col > left && col < tab_stops.len() && !tab_stops[col] {
                        col -= 1;
                    }
                    scr.cursor.col = col.max(left);
                }
            }

            b'b' => {
                // REP (Repeat Preceding Graphic Character)
                if let Some(ch) = self.last_printed_char {
                    let n = params.param(0, 1).min(16_384);
                    for _ in 0..n {
                        self.print_char(ch);
                    }
                }
            }

            b'c' => {
                // DA1 (Primary Device Attributes)
                if params.get(0) == 0 {
                    self.emit_response("\x1b[?62;22c");
                }
            }

            b'd' => {
                // VPA (Line Position Absolute)
                let row = params.param(0, 1) - 1;
                let origin = self.modes.origin_mode;
                let scr = self.active_screen_mut();
                let (base_row, max_row) = scr.vertical_bounds(origin);
                scr.cursor.row = (base_row + row).clamp(base_row, max_row);
                scr.cursor.pending_wrap = false;
            }

            b'g' => {
                // TBC (Tab Clear)
                match params.get(0) {
                    0 => {
                        let c = self.active_screen().cursor.col;
                        if let Some(stop) = self.tab_stops.get_mut(c) {
                            *stop = false;
                        }
                    }
                    3 => self.tab_stops.fill(false),
                    _ => {}
                }
            }

            b'h' | b'l' => {
                // SM / RM (ANSI Modes)
                let enabled = final_byte == b'h';
                for i in 0..params.len() {
                    match params.get(i) {
                        4 => self.modes.insert_mode = enabled,
                        20 => self.modes.line_feed_new_line_mode = enabled,
                        _ => {}
                    }
                }
            }

            b'm' => self.handle_sgr(params),

            b'n' => {
                // DSR (Device Status Report)
                match params.get(0) {
                    5 => self.emit_response("\x1b[0n"),
                    6 => {
                        let scr = self.active_screen();
                        let r = if self.modes.origin_mode {
                            scr.cursor.row.saturating_sub(scr.scroll_top)
                        } else {
                            scr.cursor.row
                        } + 1;
                        let c = if self.modes.origin_mode && self.modes.left_right_margin_mode {
                            scr.cursor.col.saturating_sub(scr.scroll_left)
                        } else {
                            scr.cursor.col
                        } + 1;
                        self.emit_response(&format!("\x1b[{r};{c}R"));
                    }
                    _ => {}
                }
            }

            b'r' => {
                // DECSTBM (Set Top and Bottom Margins)
                let origin = self.modes.origin_mode;
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                let top = params.param(0, 1) - 1;
                let bottom = (params.param(1, scr.rows()) - 1).min(scr.rows() - 1);
                if top < bottom {
                    scr.scroll_top = top;
                    scr.scroll_bottom = bottom;
                } else {
                    scr.scroll_top = 0;
                    scr.scroll_bottom = scr.rows() - 1;
                }
                scr.cursor.row = if origin { scr.scroll_top } else { 0 };
                scr.cursor.col = if origin && lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
            }

            b's' => {
                // SCOSC (Save Cursor) or DECSLRM (when DECLRMM is active)
                if self.modes.left_right_margin_mode {
                    let origin = self.modes.origin_mode;
                    let scr = self.active_screen_mut();
                    let left = params.param(0, 1) - 1;
                    let right = (params.param(1, scr.cols()) - 1).min(scr.cols() - 1);
                    if left < right {
                        scr.scroll_left = left;
                        scr.scroll_right = right;
                    } else {
                        scr.scroll_left = 0;
                        scr.scroll_right = scr.cols() - 1;
                    }
                    scr.cursor.row = if origin { scr.scroll_top } else { 0 };
                    scr.cursor.col = if origin { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                } else {
                    self.save_cursor();
                }
            }

            b't' => self.handle_xtwinops(params),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn handle_xtwinops(&mut self, params: &CsiParams) {
        let px_w = if self.pixel_width() > 0 {
            self.pixel_width()
        } else {
            self.cols() * 8
        };
        let px_h = if self.pixel_height() > 0 {
            self.pixel_height()
        } else {
            self.rows() * 16
        };
        match params.get(0) {
            14 => self.emit_response(&format!("\x1b[4;{px_h};{px_w}t")),
            16 => {
                let cell_w = (px_w / self.cols().max(1)).max(1);
                let cell_h = (px_h / self.rows().max(1)).max(1);
                self.emit_response(&format!("\x1b[6;{cell_h};{cell_w}t"));
            }
            18 => self.emit_response(&format!("\x1b[8;{};{}t", self.rows(), self.cols())),
            _ => {}
        }
    }

    // --- Erase Helpers ------------------------------------------------------

    fn erase_in_display(&mut self, mode: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        let rows = scr.rows();
        let cols = scr.cols();
        match mode {
            0 => {
                let r = scr.cursor.row;
                let col = scr.cursor.col;
                Self::clear_wide_pair_if_split(scr, r, col);
                scr.lines[r].cells[col..cols].fill(fill);
                scr.lines[r].is_wrapped = false;
                scr.lines[r].dirty = true;
                for row in &mut scr.lines[(r + 1)..rows] {
                    row.clear(fill);
                }
            }
            1 => {
                let r = scr.cursor.row;
                for row in &mut scr.lines[..r] {
                    row.clear(fill);
                }
                let end = scr.cursor.col.min(cols - 1);
                Self::clear_wide_pair_if_split(scr, r, end);
                scr.lines[r].cells[..=end].fill(fill);
                scr.lines[r].dirty = true;
            }
            2 => {
                for row in &mut scr.lines[..rows] {
                    row.clear(fill);
                }
                scr.full_dirty = true;
            }
            3 => {
                for row in &mut scr.lines[..rows] {
                    row.clear(fill);
                }
                scr.scrollback.clear();
                scr.full_dirty = true;
                if !self.modes.alternate_screen {
                    self.on_primary_scrollback_cleared();
                }
            }
            _ => {}
        }
    }

    fn erase_in_line(&mut self, mode: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        let r = scr.cursor.row;
        let cols = scr.cols();
        match mode {
            0 => {
                let col = scr.cursor.col;
                Self::clear_wide_pair_if_split(scr, r, col);
                scr.lines[r].cells[col..cols].fill(fill);
                scr.lines[r].is_wrapped = false;
            }
            1 => {
                let end = scr.cursor.col.min(cols - 1);
                Self::clear_wide_pair_if_split(scr, r, end);
                scr.lines[r].cells[..=end].fill(fill);
            }
            2 => scr.lines[r].clear(fill),
            _ => return,
        }
        scr.lines[r].dirty = true;
    }

    // --- SGR (ANSI, 256-color, TrueColor, Colon Subparams, Underline Styles) --

    fn handle_sgr(&mut self, params: &CsiParams) {
        if params.is_empty() {
            let scr = self.active_screen_mut();
            scr.cursor.style = CellStyle::DEFAULT;
            scr.cursor.style_id = 0;
            return;
        }

        let mut style = self.active_screen().cursor.style;
        let groups: Vec<&[u16]> = params.iter_groups().collect();
        let mut idx = 0;
        while idx < groups.len() {
            let g = groups[idx];
            let code = g[0];
            match code {
                0 => style = CellStyle::DEFAULT,
                1 => style.flags.insert(StyleFlags::BOLD),
                2 => style.flags.insert(StyleFlags::FAINT),
                3 => style.flags.insert(StyleFlags::ITALIC),
                4 => {
                    if g.len() >= 2 {
                        style.underline_style = UnderlineStyle::from_u8(g[1].min(5) as u8)
                            .unwrap_or(UnderlineStyle::Single);
                    } else {
                        style.underline_style = UnderlineStyle::Single;
                    }
                }
                5 | 6 => style.flags.insert(StyleFlags::BLINK),
                7 => style.flags.insert(StyleFlags::INVERSE),
                8 => style.flags.insert(StyleFlags::INVISIBLE),
                9 => style.flags.insert(StyleFlags::STRIKETHROUGH),
                21 => style.underline_style = UnderlineStyle::Double,
                22 => style
                    .flags
                    .remove(StyleFlags::BOLD.union(StyleFlags::FAINT)),
                23 => style.flags.remove(StyleFlags::ITALIC),
                24 => style.underline_style = UnderlineStyle::None,
                25 => style.flags.remove(StyleFlags::BLINK),
                27 => style.flags.remove(StyleFlags::INVERSE),
                28 => style.flags.remove(StyleFlags::INVISIBLE),
                29 => style.flags.remove(StyleFlags::STRIKETHROUGH),
                30..=37 => style.foreground = TerminalColor::Palette((code - 30) as u8),
                38 => {
                    if let Some((color, consumed)) = parse_extended_color(&groups, idx) {
                        style.foreground = color;
                        idx += consumed;
                    }
                }
                39 => style.foreground = TerminalColor::Default,
                40..=47 => style.background = TerminalColor::Palette((code - 40) as u8),
                48 => {
                    if let Some((color, consumed)) = parse_extended_color(&groups, idx) {
                        style.background = color;
                        idx += consumed;
                    }
                }
                49 => style.background = TerminalColor::Default,
                53 => style.flags.insert(StyleFlags::OVERLINE),
                55 => style.flags.remove(StyleFlags::OVERLINE),
                58 => {
                    if let Some((color, consumed)) = parse_extended_color(&groups, idx) {
                        style.underline_color = color;
                        idx += consumed;
                    }
                }
                59 => style.underline_color = TerminalColor::Default,
                90..=97 => style.foreground = TerminalColor::Palette((code - 90 + 8) as u8),
                100..=107 => style.background = TerminalColor::Palette((code - 100 + 8) as u8),
                _ => {}
            }
            idx += 1;
        }

        let style_id = self.styles.intern(style);
        let scr = self.active_screen_mut();
        scr.cursor.style = style;
        scr.cursor.style_id = style_id;
    }

    // --- DEC Private Modes, Kitty Keyboard Protocol & Cursor Shape ----------

    fn handle_private_modes(&mut self, params: &CsiParams, enabled: bool) {
        for i in 0..params.len() {
            match params.get(i) {
                1 => self.modes.application_cursor_keys = enabled,
                6 => {
                    self.modes.origin_mode = enabled;
                    let lr = self.modes.left_right_margin_mode;
                    let scr = self.active_screen_mut();
                    scr.cursor.row = if enabled { scr.scroll_top } else { 0 };
                    scr.cursor.col = if enabled && lr { scr.scroll_left } else { 0 };
                    scr.cursor.pending_wrap = false;
                }
                7 => self.modes.auto_wrap = enabled,
                9 => {
                    if enabled {
                        self.modes.mouse_tracking = MouseTrackingMode::X10;
                    } else if self.modes.mouse_tracking == MouseTrackingMode::X10 {
                        self.modes.mouse_tracking = MouseTrackingMode::None;
                    }
                }
                12 => {
                    self.modes.cursor_blink = enabled;
                    self.active_screen_mut().cursor.blinking = enabled;
                }
                25 => {
                    self.modes.cursor_visible = enabled;
                    self.active_screen_mut().cursor.visible = enabled;
                }
                47 | 1047 => self.switch_alternate_screen(enabled, false, enabled),
                69 => {
                    self.modes.left_right_margin_mode = enabled;
                    if !enabled {
                        let scr = self.active_screen_mut();
                        scr.scroll_left = 0;
                        scr.scroll_right = scr.cols() - 1;
                    }
                }
                1000 => {
                    if enabled {
                        self.modes.mouse_tracking = MouseTrackingMode::Normal;
                    } else if self.modes.mouse_tracking == MouseTrackingMode::Normal {
                        self.modes.mouse_tracking = MouseTrackingMode::None;
                    }
                }
                1002 => {
                    if enabled {
                        self.modes.mouse_tracking = MouseTrackingMode::ButtonEvent;
                    } else if self.modes.mouse_tracking == MouseTrackingMode::ButtonEvent {
                        self.modes.mouse_tracking = MouseTrackingMode::None;
                    }
                }
                1003 => {
                    if enabled {
                        self.modes.mouse_tracking = MouseTrackingMode::AnyEvent;
                    } else if self.modes.mouse_tracking == MouseTrackingMode::AnyEvent {
                        self.modes.mouse_tracking = MouseTrackingMode::None;
                    }
                }
                1004 => self.modes.focus_events = enabled,
                1006 => {
                    self.modes.mouse_encoding = if enabled {
                        MouseEncoding::Sgr
                    } else {
                        MouseEncoding::X10
                    };
                }
                1048 => {
                    if enabled {
                        self.save_cursor();
                    } else {
                        self.restore_cursor();
                    }
                }
                1049 => self.switch_alternate_screen(enabled, true, enabled),
                2004 => self.modes.bracketed_paste = enabled,
                2026 => self.set_synchronized_output(enabled),
                2027 => self.modes.grapheme_cluster_mode = enabled,
                2048 => self.modes.in_band_resize = enabled,
                _ => {}
            }
        }
    }

    fn switch_alternate_screen(&mut self, enabled: bool, save_restore: bool, clear_alt: bool) {
        if enabled && !self.modes.alternate_screen {
            if save_restore {
                self.save_cursor();
            }
            self.modes.alternate_screen = true;
            if clear_alt {
                for row in &mut self.alternate_screen.lines {
                    row.clear(Cell::EMPTY);
                }
                self.alternate_screen.cursor = CursorState::default();
                self.alternate_screen.reset_margins();
            }
            self.alternate_screen.mark_all_dirty();
        } else if !enabled && self.modes.alternate_screen {
            self.modes.alternate_screen = false;
            if save_restore {
                self.restore_cursor();
            }
            self.primary_screen.mark_all_dirty();
        }
    }

    fn handle_kitty_keyboard_csi(&mut self, prefix: u8, params: &CsiParams) {
        match prefix {
            b'?' => {
                let flags = self.active_kitty_keyboard().bits();
                self.emit_response(&format!("\x1b[?{flags}u"));
            }
            b'>' => {
                let flags = KittyKeyboardFlags::from_bits((params.get(0) & 0xFF) as u8);
                self.active_kitty_keyboard_mut().push(flags);
            }
            b'<' => {
                let n = params.param(0, 1);
                self.active_kitty_keyboard_mut().pop(n);
            }
            b'=' => {
                let flags = KittyKeyboardFlags::from_bits((params.get(0) & 0xFF) as u8);
                let mode = params.param(1, 1);
                self.active_kitty_keyboard_mut().set(flags, mode);
            }
            _ => {}
        }
    }

    fn handle_decrqm(&mut self, mode: usize, is_private: bool) {
        if !is_private {
            return;
        }
        let enabled = match mode {
            1 => Some(self.modes.application_cursor_keys),
            6 => Some(self.modes.origin_mode),
            7 => Some(self.modes.auto_wrap),
            25 => Some(self.modes.cursor_visible),
            69 => Some(self.modes.left_right_margin_mode),
            1004 => Some(self.modes.focus_events),
            1006 => Some(self.modes.mouse_encoding == MouseEncoding::Sgr),
            1049 => Some(self.modes.alternate_screen),
            2004 => Some(self.modes.bracketed_paste),
            2026 => Some(self.modes.synchronized_output),
            2027 => Some(self.modes.grapheme_cluster_mode),
            2048 => Some(self.modes.in_band_resize),
            _ => None,
        };
        let state = match enabled {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        };
        self.emit_response(&format!("\x1b[?{mode};{state}$y"));
    }

    fn handle_cursor_shape(&mut self, code: usize) {
        let scr = self.active_screen_mut();
        match code {
            0 | 1 => {
                scr.cursor.shape = CursorShape::Block;
                scr.cursor.blinking = true;
            }
            2 => {
                scr.cursor.shape = CursorShape::Block;
                scr.cursor.blinking = false;
            }
            3 => {
                scr.cursor.shape = CursorShape::Underline;
                scr.cursor.blinking = true;
            }
            4 => {
                scr.cursor.shape = CursorShape::Underline;
                scr.cursor.blinking = false;
            }
            5 => {
                scr.cursor.shape = CursorShape::Bar;
                scr.cursor.blinking = true;
            }
            6 => {
                scr.cursor.shape = CursorShape::Bar;
                scr.cursor.blinking = false;
            }
            _ => {}
        }
    }

    fn soft_reset(&mut self) {
        self.modes.insert_mode = false;
        self.modes.origin_mode = false;
        self.modes.auto_wrap = true;
        self.modes.cursor_visible = true;
        self.modes.left_right_margin_mode = false;
        let scr = self.active_screen_mut();
        scr.cursor.style = CellStyle::DEFAULT;
        scr.cursor.style_id = 0;
        scr.cursor.visible = true;
        scr.cursor.hyperlink_id = 0;
        scr.reset_margins();
    }
}

/// Parses both colon-delimited (`38:2:cs:R:G:B`, `38:2:R:G:B`, `38:5:idx`) and semicolon-delimited
/// (`38;2;R;G;B`, `38;5;idx`) extended colors.
fn parse_extended_color(groups: &[&[u16]], start_index: usize) -> Option<(TerminalColor, usize)> {
    let g = groups[start_index];
    if g.len() >= 3 {
        if g[1] == 5 {
            return Some((TerminalColor::Palette(g[2].min(255) as u8), 0));
        }
        if g[1] == 2 {
            if g.len() >= 6 {
                return Some((
                    TerminalColor::Rgb(
                        g[3].min(255) as u8,
                        g[4].min(255) as u8,
                        g[5].min(255) as u8,
                    ),
                    0,
                ));
            } else if g.len() >= 5 {
                return Some((
                    TerminalColor::Rgb(
                        g[2].min(255) as u8,
                        g[3].min(255) as u8,
                        g[4].min(255) as u8,
                    ),
                    0,
                ));
            }
        }
        return None;
    }

    if start_index + 1 >= groups.len() {
        return None;
    }
    let kind = groups[start_index + 1][0];
    if kind == 5 && start_index + 2 < groups.len() {
        return Some((
            TerminalColor::Palette(groups[start_index + 2][0].min(255) as u8),
            2,
        ));
    }
    if kind == 2 && start_index + 4 < groups.len() {
        return Some((
            TerminalColor::Rgb(
                groups[start_index + 2][0].min(255) as u8,
                groups[start_index + 3][0].min(255) as u8,
                groups[start_index + 4][0].min(255) as u8,
            ),
            4,
        ));
    }
    None
}
