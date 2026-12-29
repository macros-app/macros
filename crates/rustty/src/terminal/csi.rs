//! Complete CSI sequence dispatcher for [`Terminal`]: cursor motion, editing, erasing, SGR
//! (256-color, 24-bit TrueColor, colon subparams, underline styles, underline color), DECSET/DECRST
//! private modes, Kitty Keyboard Protocol (`CSI ... u`), scroll regions, XTWINOPS, DECSCUSR,
//! DECRQM, DA1/DA2/DSR/CPR, and XTVERSION.

use crate::bidi::BidiDirection;
use crate::cell::{Cell, CellFlags};
use crate::grid::{CharsetState, CursorShape, CursorState};
use crate::input::KittyKeyboardFlags;
use crate::modes::{MouseEncoding, MouseTrackingMode};
use crate::parser::{CsiParams, VtActionHandler};
use crate::sixel::{MAX_SIXEL_HEIGHT, MAX_SIXEL_WIDTH, SIXEL_COLOR_REGISTERS};
use crate::style::{CellStyle, StyleFlags, TerminalColor, UnderlineStyle};
use crate::terminal::{MAX_COLOR_STACK, MAX_TITLE_STACK, Terminal};

impl Terminal {
    pub(crate) fn handle_csi(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8) {
        let prefix = params.private_prefix;

        // Kitty Keyboard Protocol (`CSI > flags u`, `CSI < n u`, `CSI ? u`, `CSI = flags ; mode u`)
        if final_byte == b'u' && intermediates.is_empty() && prefix != 0 {
            self.handle_kitty_keyboard_csi(prefix, params);
            return;
        }

        // DECSET / DECRST (`CSI ? ... h/l`), XTSAVE/XTRESTORE (`CSI ? ... s/r`),
        // DECRQM (`CSI ? mode $ p`), DECSED/DECSEL (`CSI ? Ps J/K`),
        // XTQMODKEYS (`CSI ? 4 m`), and Color Scheme DSR (`CSI ? 996 n`)
        if prefix == b'?' {
            if intermediates.is_empty() {
                match final_byte {
                    b'h' | b'l' => self.handle_private_modes(params, final_byte == b'h'),
                    b's' => self.handle_xtsave_modes(params),
                    b'r' => self.handle_xtrestore_modes(params),
                    b'J' => self.selective_erase_in_display(params.get(0)),
                    b'K' => self.selective_erase_in_line(params.get(0)),
                    b'S' => self.handle_xtsmgraphics(params),
                    b'm' if params.get(0) == 4 => {
                        // XTQMODKEYS (`CSI ? 4 m`): query xterm modifyOtherKeys level
                        let level = self.modes.modify_other_keys;
                        self.emit_response(&format!("\x1b[>4;{level}m"));
                    }
                    b'n' if params.get(0) == 996 => {
                        let code = if self.is_dark_color_scheme() { 1 } else { 2 };
                        self.emit_response(&format!("\x1b[?997;{code}n"));
                    }
                    _ => {}
                }
                return;
            }
            if intermediates == *b"$" && final_byte == b'p' {
                self.handle_decrqm(params.get(0), true);
                return;
            }
            return;
        }

        // Tertiary DA (`CSI = c`): report unit ID `"RUST"` in hex (`52555354`).
        if prefix == b'=' && intermediates.is_empty() && final_byte == b'c' && params.get(0) == 0 {
            self.emit_response("\x1bP!|52555354\x1b\\");
            return;
        }

        // Secondary DA (`CSI > c`), XTVERSION (`CSI > q`), XTMODKEYS (`CSI > 4 ; m`)
        if prefix == b'>' && intermediates.is_empty() {
            if final_byte == b'c' {
                self.emit_response("\x1b[>1;10;0c");
            } else if final_byte == b'q' {
                let ver = env!("CARGO_PKG_VERSION");
                self.emit_response(&format!("\x1bP>|Rustty {ver}\x1b\\"));
            } else if final_byte == b'm' && (params.is_empty() || params.get(0) == 4) {
                let level = if params.len() >= 2 {
                    params.get(1).min(2) as u8
                } else {
                    0
                };
                self.modes.modify_other_keys = level;
            }
            return;
        }

        // ANSI DECRQM (`CSI mode $ p`) & VT420 rectangular area operations (`CSI ... $ r/t/v/x/z/{`)
        if prefix == 0 && intermediates == *b"$" {
            match final_byte {
                b'p' => self.handle_decrqm(params.get(0), false),
                b'r' => self.handle_deccara(params, false),
                b't' => self.handle_deccara(params, true),
                b'v' => self.handle_deccra(params),
                b'x' => self.handle_decfra(params),
                b'z' => self.handle_decera(params, false),
                b'{' => self.handle_decera(params, true),
                _ => {}
            }
            return;
        }

        // DECSCA (`CSI Ps " q`): select character protection attribute
        if prefix == 0 && intermediates == *b"\"" && final_byte == b'q' {
            let protected = params.get(0) == 1;
            self.active_screen_mut().cursor.protected = protected;
            return;
        }

        // DECIC / DECDC (`CSI Pn ' }` / `CSI Pn ' ~`): insert/delete columns
        if prefix == 0 && intermediates == *b"'" {
            match final_byte {
                b'}' => self.handle_decic(params.param(0, 1)),
                b'~' => self.handle_decdc(params.param(0, 1)),
                _ => {}
            }
            return;
        }

        // XTPUSHCOLORS / XTPOPCOLORS / XTREPORTCOLORS (`CSI [Ps] # P / Q / R`)
        if prefix == 0 && intermediates == *b"#" {
            match final_byte {
                b'P' => self.handle_xtpushcolors(params),
                b'Q' => self.handle_xtpopcolors(params),
                b'R' => {
                    let depth = self.color_palette_stack.len();
                    self.emit_response(&format!("\x1b[{depth}#Q"));
                }
                _ => {}
            }
            return;
        }

        // DECSACE (`CSI Ps * x`) & DECRQCRA (`CSI Pid ; Pp ; Pt ; Pl ; Pb ; Pr * y`)
        if prefix == 0 && intermediates == *b"*" {
            match final_byte {
                b'x' => self.modes.rect_attr_extent = params.get(0) == 2,
                b'y' => self.handle_decrqcra(params),
                _ => {}
            }
            return;
        }

        // DECSCUSR (`CSI n SP q`), ECMA-48 SPD (`CSI Ps ; Ps SP S`), SCP (`CSI Ps ; Ps SP k`)
        if prefix == 0 && intermediates == *b" " {
            match final_byte {
                b'q' => self.handle_cursor_shape(params.param(0, 1)),
                b'S' => {
                    // SPD (Select Presentation Directions): 0 = default/auto, 3 = RTL
                    self.modes.bidi_base_direction = match params.get(0) {
                        3 => BidiDirection::Rtl,
                        _ => BidiDirection::Auto,
                    };
                }
                b'k' => {
                    // SCP (Select Character Path): 1 = LTR, 2 = RTL, 0 = Auto
                    self.modes.bidi_base_direction = match params.get(0) {
                        1 => BidiDirection::Ltr,
                        2 => BidiDirection::Rtl,
                        _ => BidiDirection::Auto,
                    };
                }
                _ => {}
            }
            return;
        }

        // Soft reset (`DECSTR`: `CSI ! p`)
        if prefix == 0 && intermediates == *b"!" && final_byte == b'p' {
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
                // DA1 (Primary Device Attributes): VT220 (62) + Sixel (4) + ANSI color (22)
                if params.get(0) == 0 {
                    self.emit_response("\x1b[?62;4;22c");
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
                        8 => self.modes.bidi_implicit_mode = enabled,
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
            22 => {
                // Push icon/window title onto stack (0 = both, 1 = icon, 2 = window)
                let which = params.get(1);
                if which == 0 || which == 1 {
                    if self.icon_title_stack.len() >= MAX_TITLE_STACK {
                        self.icon_title_stack.remove(0);
                    }
                    self.icon_title_stack.push(self.icon_title.clone());
                }
                if which == 0 || which == 2 {
                    if self.title_stack.len() >= MAX_TITLE_STACK {
                        self.title_stack.remove(0);
                    }
                    self.title_stack.push(self.title.clone());
                }
            }
            23 => {
                // Pop icon/window title from stack
                let which = params.get(1);
                if (which == 0 || which == 1)
                    && let Some(prev) = self.icon_title_stack.pop()
                {
                    self.icon_title = prev;
                }
                if (which == 0 || which == 2)
                    && let Some(prev) = self.title_stack.pop()
                {
                    self.title = prev.clone();
                    if let Some(ref mut cb) = self.callbacks.on_title_change {
                        cb(prev);
                    }
                }
            }
            _ => {}
        }
    }

    // --- Selective Erase & Rectangular Operations (VT220 / VT420) -----------

    fn selective_erase_range(row: &mut crate::grid::GridRow, start: usize, end: usize, fill: Cell) {
        let cols = row.cells.len();
        if cols == 0 || start > end || start >= cols {
            return;
        }
        let end = end.min(cols - 1);
        let mut c = start;
        while c <= end {
            let cell = row.cells[c];
            if cell.is_wide() {
                let spacer_prot = c + 1 < cols
                    && row.cells[c + 1].is_wide_spacer()
                    && row.cells[c + 1].flags.contains(CellFlags::PROTECTED);
                if !cell.flags.contains(CellFlags::PROTECTED) && !spacer_prot {
                    row.cells[c] = fill;
                    if c + 1 < cols && row.cells[c + 1].is_wide_spacer() {
                        row.cells[c + 1] = fill;
                    }
                }
                c += 2;
                continue;
            }
            if cell.is_wide_spacer() {
                if c > 0 && row.cells[c - 1].is_wide() {
                    let lead_prot = row.cells[c - 1].flags.contains(CellFlags::PROTECTED);
                    if !cell.flags.contains(CellFlags::PROTECTED) && !lead_prot {
                        row.cells[c - 1] = fill;
                        row.cells[c] = fill;
                    }
                } else if !cell.flags.contains(CellFlags::PROTECTED) {
                    row.cells[c] = fill;
                }
                c += 1;
                continue;
            }
            if !cell.flags.contains(CellFlags::PROTECTED) {
                row.cells[c] = fill;
            }
            c += 1;
        }
        row.dirty = true;
    }

    fn selective_erase_in_display(&mut self, mode: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        let rows = scr.rows();
        let cols = scr.cols();
        match mode {
            0 => {
                let r = scr.cursor.row;
                let col = scr.cursor.col;
                Self::selective_erase_range(&mut scr.lines[r], col, cols - 1, fill);
                for row in &mut scr.lines[(r + 1)..rows] {
                    Self::selective_erase_range(row, 0, cols - 1, fill);
                }
            }
            1 => {
                let r = scr.cursor.row;
                for row in &mut scr.lines[..r] {
                    Self::selective_erase_range(row, 0, cols - 1, fill);
                }
                let end = scr.cursor.col.min(cols - 1);
                Self::selective_erase_range(&mut scr.lines[r], 0, end, fill);
            }
            2 => {
                for row in &mut scr.lines[..rows] {
                    Self::selective_erase_range(row, 0, cols - 1, fill);
                }
                scr.full_dirty = true;
            }
            _ => {}
        }
    }

    fn selective_erase_in_line(&mut self, mode: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        let r = scr.cursor.row;
        let cols = scr.cols();
        match mode {
            0 => Self::selective_erase_range(&mut scr.lines[r], scr.cursor.col, cols - 1, fill),
            1 => {
                let end = scr.cursor.col.min(cols - 1);
                Self::selective_erase_range(&mut scr.lines[r], 0, end, fill);
            }
            2 => Self::selective_erase_range(&mut scr.lines[r], 0, cols - 1, fill),
            _ => {}
        }
    }

    fn handle_decic(&mut self, count: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let lr = self.modes.left_right_margin_mode;
        let scr = self.active_screen_mut();
        let (left, right) = scr.horizontal_bounds(lr);
        let (top, bottom) = (scr.scroll_top, scr.scroll_bottom);
        let (row, col) = (scr.cursor.row, scr.cursor.col);
        if row < top || row > bottom || col < left || col > right {
            return;
        }
        for r in top..=bottom {
            Self::insert_blank_cells(scr, r, col, count, right, fill);
        }
        scr.full_dirty = true;
    }

    fn handle_decdc(&mut self, count: usize) {
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let lr = self.modes.left_right_margin_mode;
        let scr = self.active_screen_mut();
        let (left, right) = scr.horizontal_bounds(lr);
        let (top, bottom) = (scr.scroll_top, scr.scroll_bottom);
        let (cur_row, col) = (scr.cursor.row, scr.cursor.col);
        if cur_row < top || cur_row > bottom || col < left || col > right {
            return;
        }
        let del = count.min(right - col + 1);
        for r in top..=bottom {
            if scr.lines[r].cells[col].is_wide_spacer() {
                if col > 0 && scr.lines[r].cells[col - 1].is_wide() {
                    scr.lines[r].cells[col - 1] = Cell::EMPTY;
                }
                scr.lines[r].cells[col] = Cell::EMPTY;
            }
            if col + del <= right && scr.lines[r].cells[col + del].is_wide_spacer() {
                scr.lines[r].cells[col + del] = Cell::EMPTY;
            }
            if right + 1 < scr.cols() && scr.lines[r].cells[right + 1].is_wide_spacer() {
                scr.lines[r].cells[right + 1] = Cell::EMPTY;
            }
            if col + del <= right {
                for c in col..=(right - del) {
                    scr.lines[r].cells[c] = scr.lines[r].cells[c + del];
                }
            }
            scr.lines[r].cells[(right + 1 - del)..=right].fill(fill);
            scr.lines[r].dirty = true;
        }
        scr.full_dirty = true;
    }

    fn resolve_rect(
        &self,
        top_p: usize,
        left_p: usize,
        bot_p: usize,
        right_p: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        let scr = self.active_screen();
        let (base_row, max_row) = scr.vertical_bounds(self.modes.origin_mode);
        let (base_col, max_col) =
            scr.horizontal_bounds(self.modes.origin_mode && self.modes.left_right_margin_mode);
        let top = base_row + top_p.saturating_sub(1);
        let left = base_col + left_p.saturating_sub(1);
        let bottom = if bot_p == 0 {
            max_row
        } else {
            (base_row + bot_p - 1).min(max_row)
        };
        let right = if right_p == 0 {
            max_col
        } else {
            (base_col + right_p - 1).min(max_col)
        };
        if top > bottom || left > right || top > max_row || left > max_col {
            return None;
        }
        Some((top, left, bottom, right))
    }

    fn handle_decfra(&mut self, params: &CsiParams) {
        let ch_code = params.get(0) as u32;
        if !((0x20..=0x7E).contains(&ch_code) || (0xA0..=0xFF).contains(&ch_code)) {
            return;
        }
        let Some((top, left, bottom, right)) = self.resolve_rect(
            params.param(1, 1),
            params.param(2, 1),
            params.get(3),
            params.get(4),
        ) else {
            return;
        };
        let scr = self.active_screen_mut();
        let style_id = scr.cursor.style_id;
        let mut flags = CellFlags::EMPTY;
        if scr.cursor.protected {
            flags.insert(CellFlags::PROTECTED);
        }
        let cell = Cell::new(ch_code, style_id, flags, 0);
        for r in top..=bottom {
            Self::clear_wide_pair_if_split(scr, r, left);
            if right != left {
                Self::clear_wide_pair_if_split(scr, r, right);
            }
            scr.lines[r].cells[left..=right].fill(cell);
            scr.lines[r].dirty = true;
        }
    }

    fn handle_decera(&mut self, params: &CsiParams, selective: bool) {
        let Some((top, left, bottom, right)) = self.resolve_rect(
            params.param(0, 1),
            params.param(1, 1),
            params.get(2),
            params.get(3),
        ) else {
            return;
        };
        let fill = self.blank_cell(self.active_screen().cursor.style_id);
        let scr = self.active_screen_mut();
        for r in top..=bottom {
            if selective {
                Self::selective_erase_range(&mut scr.lines[r], left, right, fill);
            } else {
                Self::clear_wide_pair_if_split(scr, r, left);
                if right != left {
                    Self::clear_wide_pair_if_split(scr, r, right);
                }
                scr.lines[r].cells[left..=right].fill(fill);
                scr.lines[r].dirty = true;
            }
        }
    }

    fn handle_deccra(&mut self, params: &CsiParams) {
        let Some((st, sl, sb, sr)) = self.resolve_rect(
            params.param(0, 1),
            params.param(1, 1),
            params.get(2),
            params.get(3),
        ) else {
            return;
        };
        // param(4) = source page (1), param(5) = dst top, param(6) = dst left, param(7) = dst page (1)
        let (base_row, max_row) = self.active_screen().vertical_bounds(self.modes.origin_mode);
        let (base_col, max_col) = self
            .active_screen()
            .horizontal_bounds(self.modes.origin_mode && self.modes.left_right_margin_mode);
        let dt = base_row + params.param(5, 1) - 1;
        let dl = base_col + params.param(6, 1) - 1;
        if dt > max_row || dl > max_col {
            return;
        }
        let copy_rows = (sb - st + 1).min(max_row - dt + 1);
        let copy_cols = (sr - sl + 1).min(max_col - dl + 1);
        if copy_rows == 0 || copy_cols == 0 {
            return;
        }

        let scr = self.active_screen_mut();
        let mut snapshot = Vec::with_capacity(copy_rows * copy_cols);
        for row in &scr.lines[st..(st + copy_rows)] {
            snapshot.extend_from_slice(&row.cells[sl..(sl + copy_cols)]);
        }
        for dr in 0..copy_rows {
            let dst_r = dt + dr;
            let dst_l = dl;
            let dst_right = dl + copy_cols - 1;
            Self::clear_wide_pair_if_split(scr, dst_r, dst_l);
            if dst_right != dst_l {
                Self::clear_wide_pair_if_split(scr, dst_r, dst_right);
            }
            let src_slice = &snapshot[dr * copy_cols..(dr + 1) * copy_cols];
            scr.lines[dst_r].cells[dst_l..=dst_right].copy_from_slice(src_slice);
            scr.lines[dst_r].repair_wide_edges(dst_l, dst_right, Cell::EMPTY);
            scr.lines[dst_r].dirty = true;
        }
    }

    fn handle_deccara(&mut self, params: &CsiParams, reverse: bool) {
        let Some((top, left, bottom, right)) = self.resolve_rect(
            params.param(0, 1),
            params.param(1, 1),
            params.get(2),
            params.get(3),
        ) else {
            return;
        };
        let rect_mode = self.modes.rect_attr_extent;
        let cols = self.active_screen().cols();
        let attr_count = params.len().saturating_sub(4);

        let apply_attrs = |mut style: CellStyle| -> CellStyle {
            let count = attr_count.max(1);
            for k in 0..count {
                let code = if attr_count == 0 {
                    0
                } else {
                    params.get(4 + k)
                };
                if reverse {
                    match code {
                        0 => {
                            style.flags.toggle(
                                StyleFlags::BOLD
                                    .union(StyleFlags::BLINK)
                                    .union(StyleFlags::INVERSE),
                            );
                            style.underline_style = if style.underline_style == UnderlineStyle::None
                            {
                                UnderlineStyle::Single
                            } else {
                                UnderlineStyle::None
                            };
                        }
                        1 => style.flags.toggle(StyleFlags::BOLD),
                        4 => {
                            style.underline_style = if style.underline_style == UnderlineStyle::None
                            {
                                UnderlineStyle::Single
                            } else {
                                UnderlineStyle::None
                            };
                        }
                        5 => style.flags.toggle(StyleFlags::BLINK),
                        7 => style.flags.toggle(StyleFlags::INVERSE),
                        _ => {}
                    }
                } else {
                    match code {
                        0 => {
                            style.flags.remove(
                                StyleFlags::BOLD
                                    .union(StyleFlags::BLINK)
                                    .union(StyleFlags::INVERSE),
                            );
                            style.underline_style = UnderlineStyle::None;
                        }
                        1 => style.flags.insert(StyleFlags::BOLD),
                        4 => style.underline_style = UnderlineStyle::Single,
                        5 => style.flags.insert(StyleFlags::BLINK),
                        7 => style.flags.insert(StyleFlags::INVERSE),
                        22 => style.flags.remove(StyleFlags::BOLD),
                        24 => style.underline_style = UnderlineStyle::None,
                        25 => style.flags.remove(StyleFlags::BLINK),
                        27 => style.flags.remove(StyleFlags::INVERSE),
                        _ => {}
                    }
                }
            }
            style
        };

        for r in top..=bottom {
            let (c_start, c_end) = if rect_mode {
                (left, right)
            } else {
                let s = if r == top { left } else { 0 };
                let e = if r == bottom {
                    right
                } else {
                    cols.saturating_sub(1)
                };
                (s, e)
            };
            if c_start > c_end {
                continue;
            }
            for c in c_start..=c_end {
                let old_id = self.active_screen().lines[r].cells[c].style_id;
                let next_style = apply_attrs(self.styles.get(old_id));
                let next_id = self.intern_style(next_style);
                self.active_screen_mut().lines[r].cells[c].style_id = next_id;
            }
            self.active_screen_mut().lines[r].dirty = true;
        }
        self.maybe_compact_tables();
    }

    fn handle_decrqcra(&mut self, params: &CsiParams) {
        let pid = params.get(0);
        // params[1] = page
        let Some((top, left, bottom, right)) = self.resolve_rect(
            params.param(2, 1),
            params.param(3, 1),
            params.get(4),
            params.get(5),
        ) else {
            self.emit_response(&format!("\x1bP{pid}!~0000\x1b\\"));
            return;
        };
        let scr = self.active_screen();
        let mut checksum: u16 = 0;
        for row in &scr.lines[top..=bottom] {
            for &cell in &row.cells[left..=right] {
                if cell.is_wide_spacer() {
                    continue;
                }
                if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                    for ch in self.graphemes.get(cell.codepoint).chars() {
                        checksum = checksum.wrapping_add((ch as u32 & 0xFFFF) as u16);
                    }
                } else {
                    let v = if cell.codepoint == 0 {
                        b' ' as u16
                    } else {
                        (cell.codepoint & 0xFFFF) as u16
                    };
                    checksum = checksum.wrapping_add(v);
                }
            }
        }
        self.emit_response(&format!("\x1bP{pid}!~{checksum:04X}\x1b\\"));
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
        let mut groups_buf: [&[u16]; CsiParams::MAX_PARAMS] = [&[]; CsiParams::MAX_PARAMS];
        let mut group_count = 0usize;
        for g in params.iter_groups() {
            groups_buf[group_count] = g;
            group_count += 1;
        }
        let groups = &groups_buf[..group_count];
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
                    if let Some((color, consumed)) = parse_extended_color(groups, idx) {
                        style.foreground = color;
                        idx += consumed;
                    }
                }
                39 => style.foreground = TerminalColor::Default,
                40..=47 => style.background = TerminalColor::Palette((code - 40) as u8),
                48 => {
                    if let Some((color, consumed)) = parse_extended_color(groups, idx) {
                        style.background = color;
                        idx += consumed;
                    }
                }
                49 => style.background = TerminalColor::Default,
                53 => style.flags.insert(StyleFlags::OVERLINE),
                55 => style.flags.remove(StyleFlags::OVERLINE),
                58 => {
                    if let Some((color, consumed)) = parse_extended_color(groups, idx) {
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

        let style_id = self.intern_style(style);
        let scr = self.active_screen_mut();
        scr.cursor.style = style;
        scr.cursor.style_id = style_id;
        self.maybe_compact_tables();
    }

    // --- DEC Private Modes, Kitty Keyboard Protocol & Cursor Shape ----------

    fn apply_private_mode(&mut self, mode: usize, enabled: bool) {
        match mode {
            1 => self.modes.application_cursor_keys = enabled,
            5 => {
                if self.modes.reverse_video != enabled {
                    self.modes.reverse_video = enabled;
                    self.active_screen_mut().mark_all_dirty();
                }
            }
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
            45 => self.modes.reverse_wraparound = enabled,
            47 | 1047 => self.switch_alternate_screen(enabled, false, enabled),
            69 => {
                self.modes.left_right_margin_mode = enabled;
                if !enabled {
                    let scr = self.active_screen_mut();
                    scr.scroll_left = 0;
                    scr.scroll_right = scr.cols() - 1;
                }
            }
            80 => self.modes.sixel_scrolling = !enabled,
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
            1007 => self.modes.alternate_scroll = enabled,
            1016 => self.modes.sgr_pixel_mouse = enabled,
            1070 => self.modes.sixel_private_color_registers = enabled,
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
            2031 => self.modes.color_scheme_updates = enabled,
            2048 => self.modes.in_band_resize = enabled,
            2501 => self.modes.bidi_auto_direction = enabled,
            8452 => self.modes.sixel_cursor_to_right = enabled,
            9001 => self.modes.win32_input_mode = enabled,
            _ => {}
        }
    }

    fn query_private_mode(&self, mode: usize) -> Option<bool> {
        match mode {
            1 => Some(self.modes.application_cursor_keys),
            5 => Some(self.modes.reverse_video),
            6 => Some(self.modes.origin_mode),
            7 => Some(self.modes.auto_wrap),
            9 => Some(self.modes.mouse_tracking == MouseTrackingMode::X10),
            12 => Some(self.modes.cursor_blink),
            25 => Some(self.modes.cursor_visible),
            45 => Some(self.modes.reverse_wraparound),
            47 | 1047 | 1049 => Some(self.modes.alternate_screen),
            69 => Some(self.modes.left_right_margin_mode),
            80 => Some(!self.modes.sixel_scrolling),
            1000 => Some(self.modes.mouse_tracking == MouseTrackingMode::Normal),
            1002 => Some(self.modes.mouse_tracking == MouseTrackingMode::ButtonEvent),
            1003 => Some(self.modes.mouse_tracking == MouseTrackingMode::AnyEvent),
            1004 => Some(self.modes.focus_events),
            1006 => Some(self.modes.mouse_encoding == MouseEncoding::Sgr),
            1007 => Some(self.modes.alternate_scroll),
            1016 => Some(self.modes.sgr_pixel_mouse),
            1070 => Some(self.modes.sixel_private_color_registers),
            2004 => Some(self.modes.bracketed_paste),
            2026 => Some(self.modes.synchronized_output),
            2027 => Some(self.modes.grapheme_cluster_mode),
            2031 => Some(self.modes.color_scheme_updates),
            2048 => Some(self.modes.in_band_resize),
            2501 => Some(self.modes.bidi_auto_direction),
            8452 => Some(self.modes.sixel_cursor_to_right),
            9001 => Some(self.modes.win32_input_mode),
            _ => None,
        }
    }

    fn handle_private_modes(&mut self, params: &CsiParams, enabled: bool) {
        for i in 0..params.len() {
            self.apply_private_mode(params.get(i), enabled);
        }
    }

    fn handle_xtsave_modes(&mut self, params: &CsiParams) {
        const ALL_SAVABLE: &[usize] = &[
            1, 5, 6, 7, 9, 12, 25, 45, 69, 80, 1000, 1002, 1003, 1004, 1006, 1007, 1016, 1070,
            2004, 2026, 2027, 2031, 2048, 2501, 8452, 9001,
        ];
        if params.is_empty() {
            for &m in ALL_SAVABLE {
                if let Some(val) = self.query_private_mode(m) {
                    self.saved_private_modes.insert(m, val);
                }
            }
            return;
        }
        for i in 0..params.len() {
            let m = params.get(i);
            if let Some(val) = self.query_private_mode(m) {
                self.saved_private_modes.insert(m, val);
            }
        }
    }

    fn handle_xtrestore_modes(&mut self, params: &CsiParams) {
        if params.is_empty() {
            let saved: Vec<(usize, bool)> = self
                .saved_private_modes
                .iter()
                .map(|(&k, &v)| (k, v))
                .collect();
            for (m, val) in saved {
                self.apply_private_mode(m, val);
            }
            return;
        }
        for i in 0..params.len() {
            let m = params.get(i);
            if let Some(&val) = self.saved_private_modes.get(&m) {
                self.apply_private_mode(m, val);
            }
        }
    }

    fn handle_xtpushcolors(&mut self, params: &CsiParams) {
        let slot = params.get(0);
        let snap = self.palette.clone();
        if slot == 0 {
            if self.color_palette_stack.len() >= MAX_COLOR_STACK {
                self.color_palette_stack.remove(0);
            }
            self.color_palette_stack.push(snap);
        } else {
            let idx = (slot - 1).min(MAX_COLOR_STACK - 1);
            if idx >= self.color_palette_stack.len() {
                self.color_palette_stack
                    .resize(idx + 1, self.palette.clone());
            }
            self.color_palette_stack[idx] = snap;
        }
    }

    fn handle_xtpopcolors(&mut self, params: &CsiParams) {
        let slot = params.get(0);
        let restored = if slot == 0 {
            self.color_palette_stack.pop()
        } else {
            let idx = slot - 1;
            self.color_palette_stack.get(idx).cloned()
        };
        if let Some(pal) = restored {
            self.palette = pal;
            self.active_screen_mut().mark_all_dirty();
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
            let enabled = match mode {
                4 => Some(self.modes.insert_mode),
                8 => Some(self.modes.bidi_implicit_mode),
                20 => Some(self.modes.line_feed_new_line_mode),
                _ => None,
            };
            let state = match enabled {
                Some(true) => 1,
                Some(false) => 2,
                None => 0,
            };
            self.emit_response(&format!("\x1b[{mode};{state}$y"));
            return;
        }
        let enabled = self.query_private_mode(mode);
        let state = match enabled {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        };
        self.emit_response(&format!("\x1b[?{mode};{state}$y"));
    }

    fn handle_xtsmgraphics(&mut self, params: &CsiParams) {
        let pi = params.get(0);
        let pa = params.get(1);
        match pi {
            1 => {
                // Number of Sixel color registers
                match pa {
                    1..=4 => {
                        self.emit_response(&format!("\x1b[?1;0;{SIXEL_COLOR_REGISTERS}S"));
                    }
                    _ => self.emit_response("\x1b[?1;2;0S"),
                }
            }
            2 => {
                // Sixel graphics geometry (width;height in pixels)
                let (w, h) = match pa {
                    1..=3 => {
                        let pw = if self.pixel_width() > 0 {
                            self.pixel_width().min(MAX_SIXEL_WIDTH)
                        } else {
                            (self.cols() * 8).min(MAX_SIXEL_WIDTH)
                        };
                        let ph = if self.pixel_height() > 0 {
                            self.pixel_height().min(MAX_SIXEL_HEIGHT)
                        } else {
                            (self.rows() * 16).min(MAX_SIXEL_HEIGHT)
                        };
                        (pw, ph)
                    }
                    4 => (MAX_SIXEL_WIDTH, MAX_SIXEL_HEIGHT),
                    _ => {
                        self.emit_response("\x1b[?2;2;0S");
                        return;
                    }
                };
                self.emit_response(&format!("\x1b[?2;0;{w};{h}S"));
            }
            _ => self.emit_response(&format!("\x1b[?{pi};1;0S")),
        }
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
        self.modes.modify_other_keys = 0;
        self.modes.rect_attr_extent = false;
        self.charsets = CharsetState::default();
        let scr = self.active_screen_mut();
        scr.cursor.style = CellStyle::DEFAULT;
        scr.cursor.style_id = 0;
        scr.cursor.visible = true;
        scr.cursor.hyperlink_id = 0;
        scr.cursor.protected = false;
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
