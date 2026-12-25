//! OSC, DCS, and APC (Kitty Graphics Protocol) handlers for [`Terminal`].
//!
//! Supports Ghostty & Swiftty's modern OSC/DCS/APC suite:
//! - `OSC 0/1/2`: window & icon titles
//! - `OSC 4/10/11/12` & `104/110/111/112`: dynamic palette & fg/bg/cursor color query/set/reset
//! - `OSC 7`: current working directory reporting (`file://host/path`)
//! - `OSC 8`: terminal hyperlinks
//! - `OSC 52`: clipboard read/write (with [`ClipboardPolicy`])
//! - `OSC 133`: FinalTerm / Ghostty semantic shell integration prompt/command/exit marks
//! - `DCS + q`: `XTGETTCAP` terminfo queries
//! - `DCS $ q`: `DECRQSS` status string queries
//! - `APC G`: Kitty Graphics Protocol

use crate::base64;
use crate::cell::Hyperlink;
use crate::config::ClipboardPolicy;
use crate::grid::{CursorShape, PromptMark};
use crate::kitty_graphics::KittyGraphicsCommand;
use crate::parser::CsiParams;
use crate::style::TerminalRgb;
use crate::terminal::Terminal;

impl Terminal {
    pub(crate) fn handle_osc(&mut self, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(payload);
        let (cmd_str, body) = match text.split_once(';') {
            Some((c, b)) => (c, b),
            None => (text.as_ref(), ""),
        };
        let Ok(cmd) = cmd_str.parse::<u32>() else {
            return;
        };

        match cmd {
            0 => {
                self.title = body.to_string();
                self.icon_title = body.to_string();
                if let Some(ref mut cb) = self.callbacks.on_title_change {
                    cb(body.to_string());
                }
            }
            1 => {
                self.icon_title = body.to_string();
            }
            2 => {
                self.title = body.to_string();
                if let Some(ref mut cb) = self.callbacks.on_title_change {
                    cb(body.to_string());
                }
            }
            4 => self.handle_osc4_palette(body),
            7 => {
                if let Some(path) = decode_osc7_path(body) {
                    self.working_directory = Some(path.clone());
                    if let Some(ref mut cb) = self.callbacks.on_working_directory_change {
                        cb(path);
                    }
                }
            }
            8 => self.handle_osc8_hyperlink(body),
            10 => self.handle_osc_dynamic_color(10, body),
            11 => self.handle_osc_dynamic_color(11, body),
            12 => self.handle_osc_dynamic_color(12, body),
            52 => self.handle_osc52_clipboard(body),
            104 => {
                let base = self.theme().palette.colors;
                if body.is_empty() {
                    self.palette.reset_all_overrides(&base);
                } else {
                    for part in body.split(';') {
                        if let Ok(idx) = part.parse::<usize>()
                            && idx < 256
                        {
                            self.palette.reset_override(idx, &base);
                        }
                    }
                }
            }
            110 => {
                self.palette.default_foreground = self.theme().palette.default_foreground;
                self.palette.fg_override = None;
            }
            111 => {
                self.palette.default_background = self.theme().palette.default_background;
                self.palette.bg_override = None;
            }
            112 => {
                self.palette.cursor_color = self.theme().palette.cursor_color;
            }
            133 => self.handle_osc133_prompt_mark(body),
            _ => {}
        }
    }

    pub(crate) fn handle_dcs(
        &mut self,
        _params: &CsiParams,
        intermediates: &[u8],
        final_byte: u8,
        payload: &[u8],
    ) {
        // XTGETTCAP (`ESC P + q <hex-cap-name> ESC \`)
        if intermediates == *b"+" && final_byte == b'q' {
            let req = String::from_utf8_lossy(payload);
            for hex_name in req.split(';') {
                if let Some(name) = decode_hex_string(hex_name) {
                    if let Some(val) = terminfo_capability(&name) {
                        let hex_val = encode_hex_string(val);
                        self.emit_response(&format!("\x1bP1+r{hex_name}={hex_val}\x1b\\"));
                    } else {
                        self.emit_response(&format!("\x1bP0+r{hex_name}\x1b\\"));
                    }
                }
            }
            return;
        }

        // DECRQSS (`ESC P $ q <selector> ESC \`)
        if intermediates == *b"$" && final_byte == b'q' {
            let selector = String::from_utf8_lossy(payload);
            match selector.as_ref() {
                "m" => self.emit_response("\x1bP1$r0m\x1b\\"),
                "r" => {
                    let scr = self.active_screen();
                    let top = scr.scroll_top + 1;
                    let bot = scr.scroll_bottom + 1;
                    self.emit_response(&format!("\x1bP1$r{top};{bot}r\x1b\\"));
                }
                " q" => {
                    let cur = self.active_screen().cursor;
                    let code = match (cur.shape, cur.blinking) {
                        (CursorShape::Block, true) => 1,
                        (CursorShape::Block, false) => 2,
                        (CursorShape::Underline, true) => 3,
                        (CursorShape::Underline, false) => 4,
                        (CursorShape::Bar, true) => 5,
                        (CursorShape::Bar, false) => 6,
                    };
                    self.emit_response(&format!("\x1bP1$r{code} q\x1b\\"));
                }
                _ => self.emit_response("\x1bP0$r\x1b\\"),
            }
        }
    }

    pub(crate) fn handle_apc(&mut self, payload: &[u8]) {
        let Some(cmd) = KittyGraphicsCommand::parse(payload) else {
            return;
        };
        let is_alt = self.modes.alternate_screen;
        let (row, col, evicted_base) = {
            let scr = self.active_screen();
            let cur = scr.cursor;
            let row = if is_alt {
                cur.row
            } else {
                scr.scrollback.len() + cur.row
            };
            (row, cur.col, scr.scrollback.total_evicted())
        };
        if let Some(reply) = self
            .graphics
            .process_on_screen(cmd, row, col, is_alt, evicted_base)
        {
            self.emit_response(&reply);
        }
    }

    // --- OSC Parsing Helpers ------------------------------------------------

    fn handle_osc8_hyperlink(&mut self, body: &str) {
        let Some((params_part, uri)) = body.split_once(';') else {
            return;
        };
        if uri.is_empty() {
            self.active_screen_mut().cursor.hyperlink_id = 0;
            return;
        }
        let mut link_id = None;
        for kv in params_part.split(':') {
            if let Some(val) = kv.strip_prefix("id=") {
                link_id = Some(val.to_string());
            }
        }
        let id = self.hyperlinks.intern(Hyperlink::new(link_id, uri));
        self.active_screen_mut().cursor.hyperlink_id = id;
    }

    fn handle_osc52_clipboard(&mut self, body: &str) {
        if self.clipboard_policy == ClipboardPolicy::Deny {
            return;
        }
        let Some((selection, data_part)) = body.split_once(';') else {
            return;
        };
        if data_part == "?" {
            if self.clipboard_policy == ClipboardPolicy::Allow
                && let Some(ref mut cb) = self.callbacks.on_clipboard_request
            {
                cb(selection.to_string(), None);
            }
        } else if let Some(decoded) = base64::decode(data_part.as_bytes())
            && let Some(ref mut cb) = self.callbacks.on_clipboard_request
        {
            cb(
                selection.to_string(),
                Some(String::from_utf8_lossy(&decoded).into_owned()),
            );
        }
    }

    fn handle_osc133_prompt_mark(&mut self, body: &str) {
        let mut parts = body.split(';');
        let Some(kind) = parts.next() else {
            return;
        };
        let mark = match kind {
            "A" => PromptMark::PromptStart,
            "B" => PromptMark::CommandStart,
            "C" => PromptMark::CommandExecuted,
            "D" => PromptMark::CommandFinished {
                exit_code: parts.next().and_then(|s| s.parse::<i32>().ok()),
            },
            _ => return,
        };
        if let PromptMark::CommandFinished { exit_code } = mark {
            self.last_exit_code = exit_code;
        }
        let abs_line = {
            let scr = self.active_screen_mut();
            let row_idx = scr.cursor.row;
            let abs = scr.scrollback.len() + row_idx;
            match mark {
                PromptMark::PromptStart => {
                    scr.lines[row_idx].prompt_mark = Some(PromptMark::PromptStart);
                    scr.lines[row_idx].command_exit_code = None;
                    scr.lines[row_idx].command_executed = false;
                }
                PromptMark::CommandExecuted => {
                    scr.lines[row_idx].command_executed = true;
                    if scr.lines[row_idx].prompt_mark != Some(PromptMark::PromptStart) {
                        scr.lines[row_idx].prompt_mark = Some(PromptMark::CommandExecuted);
                    }
                }
                PromptMark::CommandFinished { exit_code } => {
                    // Attach the exit code to the most recent preceding PromptStart row
                    // (since shells emit `133;D;<code>` right before `133;A` on the new prompt
                    // row, storing it on the previous prompt avoids losing it when `133;A` fires).
                    for line in (0..=abs).rev() {
                        if let Some(prev) = scr.row_at_absolute_line_mut(line)
                            && prev.prompt_mark == Some(PromptMark::PromptStart)
                        {
                            if prev.command_exit_code.is_none() {
                                prev.command_exit_code = exit_code;
                                prev.dirty = true;
                            }
                            break;
                        }
                    }
                    if scr.lines[row_idx].prompt_mark.is_none() {
                        scr.lines[row_idx].prompt_mark = Some(mark);
                    }
                }
                PromptMark::CommandStart => {
                    if scr.lines[row_idx].prompt_mark != Some(PromptMark::PromptStart) {
                        scr.lines[row_idx].prompt_mark = Some(mark);
                    }
                }
            }
            scr.lines[row_idx].dirty = true;
            abs
        };
        if let Some(ref mut cb) = self.callbacks.on_prompt_event {
            cb(mark, abs_line);
        }
    }

    fn handle_osc_dynamic_color(&mut self, code: u32, body: &str) {
        if body == "?" {
            let color = match code {
                10 => self
                    .palette
                    .fg_override
                    .unwrap_or(self.palette.default_foreground),
                11 => self
                    .palette
                    .bg_override
                    .unwrap_or(self.palette.default_background),
                _ => self.palette.cursor_color,
            };
            self.emit_response(&format!("\x1b]{code};{}\x1b\\", format_x11_color(color)));
        } else if let Some(parsed) = parse_x11_color(body) {
            match code {
                10 => {
                    self.palette.default_foreground = parsed;
                    self.palette.fg_override = Some(parsed);
                }
                11 => {
                    self.palette.default_background = parsed;
                    self.palette.bg_override = Some(parsed);
                }
                12 => self.palette.cursor_color = parsed,
                _ => {}
            }
        }
    }

    fn handle_osc4_palette(&mut self, body: &str) {
        let parts: Vec<&str> = body.split(';').collect();
        let mut i = 0;
        while i + 1 < parts.len() {
            if let Ok(idx) = parts[i].parse::<usize>()
                && idx < 256
            {
                let spec = parts[i + 1];
                if spec == "?" {
                    let c = self.palette.colors[idx];
                    self.emit_response(&format!("\x1b]4;{idx};{}\x1b\\", format_x11_color(c)));
                } else if let Some(parsed) = parse_x11_color(spec) {
                    self.palette.set_override(idx, parsed);
                }
            }
            i += 2;
        }
    }
}

fn decode_osc7_path(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix("file://") {
        let slash = rest.find('/')?;
        let path_encoded = &rest[slash..];
        return Some(percent_decode(path_encoded));
    }
    if raw.starts_with('/') {
        return Some(raw.to_string());
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn format_x11_color(c: TerminalRgb) -> String {
    format!(
        "rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}",
        c.r, c.r, c.g, c.g, c.b, c.b
    )
}

fn parse_x11_color(spec: &str) -> Option<TerminalRgb> {
    if spec.starts_with('#') {
        return TerminalRgb::from_hex_str(spec);
    }
    if let Some(rest) = spec.strip_prefix("rgb:") {
        let mut comps = rest.split('/');
        let r = parse_x11_channel(comps.next()?)?;
        let g = parse_x11_channel(comps.next()?)?;
        let b = parse_x11_channel(comps.next()?)?;
        if comps.next().is_some() {
            return None;
        }
        return Some(TerminalRgb::new(r, g, b));
    }
    None
}

fn parse_x11_channel(s: &str) -> Option<u8> {
    let v = u32::from_str_radix(s, 16).ok()?;
    match s.len() {
        1 => Some((v * 17) as u8),
        2 => Some(v as u8),
        3 => Some((v >> 4) as u8),
        4 => Some((v >> 8) as u8),
        _ => None,
    }
}

fn terminfo_capability(name: &str) -> Option<&'static str> {
    match name {
        "TN" => Some("xterm-256color"),
        "RGB" | "Tc" => Some(""),
        "colors" => Some("256"),
        _ => None,
    }
}

fn decode_hex_string(hex: &str) -> Option<String> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for chunk in chunks {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    String::from_utf8(out).ok()
}

fn encode_hex_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for &b in text.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
