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
use crate::event::{
    AttentionRequest, ClipboardLocation, PointerShape, ProgressState, RichClipboardRequest,
};
use crate::grid::{CursorShape, PromptKind, PromptMark};
use crate::kitty_graphics::{KittyGraphicsCommand, KittyImageFormat};
use crate::notification::{DesktopNotification, NotificationAction, NotificationOccasion};
use crate::parser::CsiParams;
use crate::sixel::{SixelPalette, decode_sixel};
use crate::style::{CellStyle, StyleFlags, TerminalColor, TerminalRgb, UnderlineStyle};
use crate::terminal::{MAX_POINTER_STACK, Osc5522WriteState, Terminal};

const MAX_OSC5522_BYTES: usize = 16 * 1024 * 1024;
const MAX_USER_VARS: usize = 64;
const MAX_USER_VAR_BYTES: usize = 4096;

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
                if let Some((host, path)) = decode_osc7_uri(body) {
                    self.working_directory_host = host;
                    self.working_directory = Some(path.clone());
                    if let Some(ref mut cb) = self.callbacks.on_working_directory_change {
                        cb(path);
                    }
                }
            }
            8 => self.handle_osc8_hyperlink(body),
            9 => self.handle_osc9(body),
            10 => self.handle_osc_dynamic_color(10, body),
            11 => self.handle_osc_dynamic_color(11, body),
            12 => self.handle_osc_dynamic_color(12, body),
            22 => self.handle_osc22_pointer_shape(body),
            51 => self.handle_osc51_shell_action(body),
            52 => self.handle_osc52_clipboard(body),
            66 => self.handle_osc66_text_sizing(body),
            99 => self.handle_osc99_notification(body),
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
            633 => self.handle_osc633_shell_integration(body),
            777 => self.handle_osc777_notification(body),
            1337 => self.handle_osc1337_iterm2(body),
            5522 => self.handle_osc5522_rich_clipboard(body),
            _ => {}
        }
    }

    pub(crate) fn handle_dcs(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        final_byte: u8,
        payload: &[u8],
    ) {
        // DEC Sixel Graphics (`ESC P P1 ; P2 ; P3 q <sixel-data> ESC \`)
        if intermediates.is_empty() && final_byte == b'q' {
            self.handle_sixel_dcs(params, payload);
            return;
        }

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
                "m" => {
                    let sgr = format_sgr_style(self.active_screen().cursor.style);
                    self.emit_response(&format!("\x1bP1$r{sgr}m\x1b\\"));
                }
                "r" => {
                    let scr = self.active_screen();
                    let top = scr.scroll_top + 1;
                    let bot = scr.scroll_bottom + 1;
                    self.emit_response(&format!("\x1bP1$r{top};{bot}r\x1b\\"));
                }
                "s" => {
                    let scr = self.active_screen();
                    let left = scr.scroll_left + 1;
                    let right = scr.scroll_right + 1;
                    self.emit_response(&format!("\x1bP1$r{left};{right}s\x1b\\"));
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
                "\"q" => {
                    let code = if self.active_screen().cursor.protected {
                        1
                    } else {
                        2
                    };
                    self.emit_response(&format!("\x1bP1$r{code}\"q\x1b\\"));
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
        let cell_px = self.cell_pixel_size();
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
        let outcome =
            self.graphics
                .process_with_metrics(cmd, row, col, is_alt, evicted_base, cell_px);
        if let Some((c_span, r_span)) = outcome.cursor_advance {
            self.advance_cursor_for_image(c_span, r_span);
        }
        if let Some(reply) = outcome.reply {
            self.emit_response(&reply);
        }
    }

    fn handle_sixel_dcs(&mut self, params: &CsiParams, payload: &[u8]) {
        let transparent = params.get(1) == 1;
        let bg = self
            .palette
            .bg_override
            .unwrap_or(self.palette.default_background);

        let decoded = if self.modes.sixel_private_color_registers {
            let mut private_pal = SixelPalette::new();
            decode_sixel(payload, transparent, bg, &mut private_pal)
        } else {
            decode_sixel(payload, transparent, bg, &mut self.sixel_palette)
        };
        let Some(img) = decoded else {
            return;
        };

        let is_alt = self.modes.alternate_screen;
        let cell_px = self.cell_pixel_size();
        let (cell_w, cell_h) = (cell_px.0.max(1), cell_px.1.max(1));
        let cols_span = img.width.div_ceil(cell_w).max(1);
        let rows_span = img.height.div_ceil(cell_h).max(1);

        let (anchor_row, anchor_col, evicted_base) = {
            let scr = self.active_screen();
            let (r_view, c_view) = if self.modes.sixel_scrolling {
                (scr.cursor.row, scr.cursor.col)
            } else {
                (0, 0)
            };
            let row = if is_alt {
                r_view
            } else {
                scr.scrollback.len() + r_view
            };
            (row, c_view, scr.scrollback.total_evicted())
        };

        self.graphics.place_inline_image(
            KittyImageFormat::Rgba32,
            img.rgba,
            img.width,
            img.height,
            anchor_row,
            anchor_col,
            Some(cols_span),
            Some(rows_span),
            is_alt,
            evicted_base,
        );

        if self.modes.sixel_scrolling {
            if self.modes.sixel_cursor_to_right {
                self.advance_cursor_for_image(cols_span, rows_span);
            } else {
                let max_lines = self.rows().saturating_mul(2).max(1);
                for _ in 0..rows_span.min(max_lines) {
                    self.line_feed();
                }
                let lr = self.modes.left_right_margin_mode;
                let scr = self.active_screen_mut();
                scr.cursor.col = if lr { scr.scroll_left } else { 0 };
                scr.cursor.pending_wrap = false;
            }
        }
    }

    fn handle_osc66_text_sizing(&mut self, body: &str) {
        let Some((meta, text)) = body.split_once(';') else {
            return;
        };
        let Some(params) = crate::text_sizing::Osc66Params::parse(meta) else {
            return;
        };
        self.write_osc66_scaled_text(params, text);
    }

    fn handle_osc1337_iterm2(&mut self, body: &str) {
        if let Some(rest) = body.strip_prefix("SetUserVar=") {
            if let Some((raw_name, raw_b64)) = rest.split_once('=') {
                let name = raw_name.trim();
                if !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    && let Some(decoded) = base64::decode(raw_b64.trim().as_bytes())
                    && decoded.len() <= MAX_USER_VAR_BYTES
                {
                    let value = String::from_utf8_lossy(&decoded).into_owned();
                    if self.user_vars.len() < MAX_USER_VARS || self.user_vars.contains_key(name) {
                        self.user_vars.insert(name.to_string(), value.clone());
                        if let Some(ref mut cb) = self.callbacks.on_user_var_change {
                            cb(name.to_string(), value);
                        }
                    }
                }
            }
            return;
        }
        if let Some(dir) = body.strip_prefix("CurrentDir=") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                self.working_directory = Some(trimmed.to_string());
                if let Some(ref mut cb) = self.callbacks.on_working_directory_change {
                    cb(trimmed.to_string());
                }
            }
            return;
        }
        if let Some(remote) = body.strip_prefix("RemoteHost=") {
            let host = remote.split_once('@').map_or(remote, |(_, h)| h).trim();
            if !host.is_empty() {
                self.working_directory_host = Some(host.to_string());
            }
            return;
        }
        if let Some(arg) = body.strip_prefix("RequestAttention=") {
            let req = match arg.trim().to_ascii_lowercase().as_str() {
                "yes" | "start" => Some(AttentionRequest::Start),
                "once" | "fireworks" => Some(AttentionRequest::Once),
                "no" | "false" => Some(AttentionRequest::Cancel),
                _ => None,
            };
            if let Some(req) = req
                && let Some(ref mut cb) = self.callbacks.on_attention_request
            {
                cb(req);
            }
            return;
        }

        let is_alt = self.modes.alternate_screen;
        let cell_px = self.cell_pixel_size();
        let grid_size = (self.cols(), self.rows());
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
        if let Some((c_span, r_span)) = self.iterm2_graphics.process(
            body,
            &mut self.graphics,
            row,
            col,
            is_alt,
            evicted_base,
            grid_size,
            cell_px,
        ) {
            self.advance_cursor_for_image(c_span, r_span);
        }
    }

    // --- OSC Parsing Helpers ------------------------------------------------

    /// Handle Kitty `OSC 22` mouse pointer shape protocol (`set`, `>` push, `<` pop, `=` replace, `?` query).
    fn handle_osc22_pointer_shape(&mut self, body: &str) {
        let prev = self.pointer_shape();
        if let Some(query) = body.strip_prefix('?') {
            if query == "__current__" {
                let name = prev.as_name();
                self.emit_response(&format!("\x1b]22;{name}\x1b\\"));
            } else {
                let flags: Vec<&str> = query
                    .split(',')
                    .map(|name| {
                        if !name.is_empty() && PointerShape::from_name(name).is_some() {
                            "1"
                        } else {
                            "0"
                        }
                    })
                    .collect();
                self.emit_response(&format!("\x1b]22;{}\x1b\\", flags.join(",")));
            }
            return;
        }

        let pick_shape = |list: &str| -> Option<PointerShape> {
            if list.is_empty() {
                return Some(PointerShape::Default);
            }
            list.split(',').find_map(PointerShape::from_name)
        };

        if let Some(rest) = body.strip_prefix('>') {
            let shape = pick_shape(rest).unwrap_or(PointerShape::Default);
            if self.pointer_shape_stack.len() >= MAX_POINTER_STACK {
                self.pointer_shape_stack.remove(0);
            }
            self.pointer_shape_stack.push(shape);
        } else if body.starts_with('<') {
            self.pointer_shape_stack.pop();
        } else if let Some(rest) = body.strip_prefix('=') {
            if let Some(shape) = pick_shape(rest) {
                if let Some(top) = self.pointer_shape_stack.last_mut() {
                    *top = shape;
                } else {
                    self.pointer_shape_stack.push(shape);
                }
            }
        } else if let Some(shape) = pick_shape(body) {
            if let Some(top) = self.pointer_shape_stack.last_mut() {
                *top = shape;
            } else {
                self.pointer_shape_stack.push(shape);
            }
        }

        let next = self.pointer_shape();
        if next != prev
            && let Some(ref mut cb) = self.callbacks.on_pointer_shape_change
        {
            cb(next);
        }
    }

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
        let id = self.intern_hyperlink(Hyperlink::new(link_id, uri));
        self.active_screen_mut().cursor.hyperlink_id = id;
        self.maybe_compact_tables();
    }

    /// Handle ConEmu / Windows Terminal / Ghostty `OSC 9;4;<state>[;<progress>]`
    /// progress sequences, and route plain iTerm2 / ConEmu `OSC 9;<message>` desktop
    /// notifications through the `on_notification` callback.
    fn handle_osc9(&mut self, body: &str) {
        let rest = if body == "4" {
            Some("")
        } else {
            body.strip_prefix("4;")
        };

        if let Some(rest) = rest {
            let mut parts = rest.split(';');
            let state_code = parts.next().unwrap_or("").trim();
            let pct = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u16>().ok())
                .map(|v| v.min(100) as u8);

            let next = match state_code {
                "" | "0" => ProgressState::Hidden,
                "1" => ProgressState::Normal(pct.unwrap_or(0)),
                "2" => ProgressState::Error(pct),
                "3" => ProgressState::Indeterminate,
                "4" => ProgressState::Paused(pct),
                _ => return,
            };

            self.progress = next;
            if let Some(ref mut cb) = self.callbacks.on_progress_change {
                cb(next);
            }
            return;
        }

        let msg: String = body.trim().chars().take(4096).collect();
        if msg.is_empty() || is_conemu_osc9_subcommand(&msg) {
            return;
        }
        if let Some(ref mut cb) = self.callbacks.on_notification {
            cb(DesktopNotification {
                body: msg,
                occasion: NotificationOccasion::Unfocused,
                ..DesktopNotification::default()
            });
        }
    }

    /// Handle rxvt-unicode / VTE / Ghostty / WezTerm `OSC 777;notify;<title>[;<body>]`
    /// desktop notifications.
    fn handle_osc777_notification(&mut self, body: &str) {
        let Some(rest) = body.strip_prefix("notify;") else {
            return;
        };
        let (raw_title, raw_body) = match rest.split_once(';') {
            Some((t, b)) => (t, b),
            None => (rest, ""),
        };
        let title: String = raw_title.trim().chars().take(4096).collect();
        let body_text: String = raw_body.trim().chars().take(4096).collect();
        if title.is_empty() && body_text.is_empty() {
            return;
        }
        if let Some(ref mut cb) = self.callbacks.on_notification {
            cb(DesktopNotification {
                title,
                body: body_text,
                occasion: NotificationOccasion::Unfocused,
                ..DesktopNotification::default()
            });
        }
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

    fn handle_osc99_notification(&mut self, body: &str) {
        let Some(action) = self.notifications.process(body) else {
            return;
        };
        match action {
            NotificationAction::Show(notif) => {
                if let Some(ref mut cb) = self.callbacks.on_notification {
                    cb(notif);
                }
            }
            NotificationAction::Close { id } => {
                if let Some(ref mut cb) = self.callbacks.on_notification_close {
                    cb(id);
                }
            }
            NotificationAction::Reply(reply) => {
                self.emit_response(&reply);
            }
        }
    }

    /// Handle Kitty `OSC 5522` rich MIME-typed clipboard protocol (`type=write|wdata|read`).
    fn handle_osc5522_rich_clipboard(&mut self, body: &str) {
        if self.clipboard_policy == ClipboardPolicy::Deny {
            return;
        }
        let (meta_part, payload_part) = match body.split_once(';') {
            Some((m, p)) => (m, p),
            None => (body, ""),
        };
        let mut op_type = "";
        let mut loc = ClipboardLocation::Clipboard;
        let mut mime: Option<String> = None;
        let mut id: Option<String> = None;
        for kv in meta_part.split(':') {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "type" => op_type = v,
                    "loc" => {
                        loc = if v == "primary" {
                            ClipboardLocation::Primary
                        } else {
                            ClipboardLocation::Clipboard
                        };
                    }
                    "mime" => {
                        if let Some(dec) = base64::decode(v.as_bytes()) {
                            mime = Some(String::from_utf8_lossy(&dec).into_owned());
                        } else {
                            mime = Some(v.to_string());
                        }
                    }
                    "id" if !v.is_empty() && v.len() <= 128 => {
                        id = Some(v.to_string());
                    }
                    _ => {}
                }
            }
        }

        match op_type {
            "write" => {
                self.osc5522_write = Some(Osc5522WriteState {
                    location: loc,
                    id: id.clone(),
                    mime: mime.unwrap_or_else(|| "text/plain".to_string()),
                    data: Vec::new(),
                });
                let id_part = id.map_or(String::new(), |v| format!(":id={v}"));
                self.emit_response(&format!("\x1b]5522;type=write:status=OK{id_part}\x1b\\"));
            }
            "wdata" => {
                if payload_part.is_empty() {
                    if let Some(finished) = self.osc5522_write.take() {
                        let req = RichClipboardRequest::Write {
                            location: finished.location,
                            mime: finished.mime,
                            data: finished.data,
                            id: finished.id,
                        };
                        if let Some(ref mut cb) = self.callbacks.on_rich_clipboard_request {
                            cb(req);
                        }
                    }
                    return;
                }
                if let Some(decoded) = base64::decode(payload_part.as_bytes()) {
                    let state = self.osc5522_write.get_or_insert_with(|| Osc5522WriteState {
                        location: loc,
                        id: id.clone(),
                        mime: mime.clone().unwrap_or_else(|| "text/plain".to_string()),
                        data: Vec::new(),
                    });
                    if let Some(m) = mime {
                        state.mime = m;
                    }
                    let avail = MAX_OSC5522_BYTES.saturating_sub(state.data.len());
                    if avail > 0 {
                        state
                            .data
                            .extend_from_slice(&decoded[..decoded.len().min(avail)]);
                    }
                }
            }
            "read" => {
                if self.clipboard_policy != ClipboardPolicy::Allow {
                    let id_part = id.map_or(String::new(), |v| format!(":id={v}"));
                    self.emit_response(&format!("\x1b]5522;type=read:status=EPERM{id_part}\x1b\\"));
                    return;
                }
                let mimes: Vec<String> =
                    if let Some(decoded) = base64::decode(payload_part.as_bytes()) {
                        String::from_utf8_lossy(&decoded)
                            .split_whitespace()
                            .map(str::to_string)
                            .collect()
                    } else {
                        Vec::new()
                    };
                if let Some(ref mut cb) = self.callbacks.on_rich_clipboard_request {
                    cb(RichClipboardRequest::Read {
                        location: loc,
                        mimes,
                        id,
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_osc133_prompt_mark(&mut self, body: &str) {
        let mut parts = body.split(';');
        let Some(kind) = parts.next() else {
            return;
        };
        let mut osc133_cmdline: Option<String> = None;
        let mut prompt_kind = PromptKind::Initial;
        let mut prompt_aid: Option<String> = None;
        let mut prompt_click: Option<String> = None;
        let mark = match kind {
            "A" => {
                for param in parts {
                    if let Some(val) = param.strip_prefix("k=") {
                        prompt_kind = match val {
                            "c" => PromptKind::Continuation,
                            "s" => PromptKind::Secondary,
                            "r" => PromptKind::Right,
                            _ => PromptKind::Initial,
                        };
                    } else if let Some(val) = param.strip_prefix("aid=")
                        && !val.is_empty()
                    {
                        prompt_aid = Some(val.chars().take(128).collect());
                    } else if let Some(val) = param.strip_prefix("cl=")
                        && !val.is_empty()
                    {
                        prompt_click = Some(val.chars().take(64).collect());
                    }
                }
                PromptMark::PromptStart
            }
            "B" => PromptMark::CommandStart,
            "C" => {
                for param in parts {
                    if let Some(val) = param.strip_prefix("cmdline=") {
                        if let Some(clean) = sanitize_shell_command(val) {
                            osc133_cmdline = Some(clean);
                        }
                    } else if let Some(val) = param.strip_prefix("cmdline_url=") {
                        let decoded = percent_decode(val);
                        if let Some(clean) = sanitize_shell_command(&decoded) {
                            osc133_cmdline = Some(clean);
                        }
                    }
                }
                PromptMark::CommandExecuted
            }
            "D" => PromptMark::CommandFinished {
                exit_code: parts.next().and_then(|s| s.parse::<i32>().ok()),
            },
            _ => return,
        };
        if let Some(aid) = prompt_aid {
            self.last_prompt_aid = Some(aid);
        }
        if let Some(cl) = prompt_click {
            self.last_prompt_click_mode = Some(cl);
        }
        if let Some(cmd) = osc133_cmdline {
            self.last_command = Some(cmd.clone());
            if let Some(ref mut cb) = self.callbacks.on_command_change {
                cb(cmd);
            }
        }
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
                    scr.lines[row_idx].prompt_kind = prompt_kind;
                    scr.lines[row_idx].command_exit_code = None;
                    scr.lines[row_idx].command_executed = false;
                    scr.lines[row_idx].command_start_col = None;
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
                            && *prev.prompt_mark == Some(PromptMark::PromptStart)
                        {
                            if prev.command_exit_code.is_none() {
                                *prev.command_exit_code = exit_code;
                                *prev.dirty = true;
                            }
                            break;
                        }
                    }
                    if scr.lines[row_idx].prompt_mark.is_none() {
                        scr.lines[row_idx].prompt_mark = Some(mark);
                    }
                }
                PromptMark::CommandStart => {
                    scr.lines[row_idx].command_start_col = Some(scr.cursor.col);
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

    /// Handle Emacs `vterm`-style `OSC 51;E;<verb>[;<arg1>[;<arg2>...]]` host action requests.
    fn handle_osc51_shell_action(&mut self, body: &str) {
        const MAX_ARGS: usize = 16;
        const MAX_ARG_BYTES: usize = 4096;
        let Some(rest) = body.strip_prefix("E;") else {
            return;
        };
        let mut parts = rest.split(';');
        let Some(raw_verb) = parts.next() else {
            return;
        };
        let verb = raw_verb.trim();
        if verb.is_empty()
            || verb.len() > 64
            || !verb
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return;
        }
        let mut args = Vec::new();
        for part in parts.take(MAX_ARGS) {
            let decoded = unescape_osc633_command(part);
            if decoded.len() > MAX_ARG_BYTES {
                return;
            }
            args.push(decoded);
        }
        if let Some(ref mut cb) = self.callbacks.on_shell_action {
            cb(verb.to_string(), args);
        }
    }

    fn handle_osc633_shell_integration(&mut self, body: &str) {
        if let Some(prop) = body.strip_prefix("P;") {
            self.handle_osc633_property(prop);
            return;
        }
        let Some(rest) = body.strip_prefix("E;") else {
            return;
        };
        // VS Code `OSC 633;E;<cmd>[;<nonce>]` escapes literal `;` as `\x3b` and
        // `\` as `\\`, optionally appending a `;nonce` suffix. Strip a trailing
        // nonce token if present while preserving unescaped semicolons from
        // simpler shells.
        let raw_cmd = if let Some((head, tail)) = rest.rsplit_once(';') {
            if !tail.is_empty()
                && tail.len() >= 8
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                head
            } else {
                rest
            }
        } else {
            rest
        };
        let unescaped = unescape_osc633_command(raw_cmd);
        if let Some(cmd) = sanitize_shell_command(&unescaped) {
            self.last_command = Some(cmd.clone());
            if let Some(ref mut cb) = self.callbacks.on_command_change {
                cb(cmd);
            }
        }
    }

    fn handle_osc633_property(&mut self, prop: &str) {
        let Some((key, raw_val)) = prop.split_once('=') else {
            return;
        };
        let val = unescape_osc633_command(raw_val);
        match key {
            "Cwd" => {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    self.working_directory_host = None;
                    self.working_directory = Some(trimmed.to_string());
                    if let Some(ref mut cb) = self.callbacks.on_working_directory_change {
                        cb(trimmed.to_string());
                    }
                }
            }
            "Env" => {
                let next_label = sanitize_shell_command(&val);
                if self.shell_env.label != next_label {
                    self.shell_env.label = next_label;
                    if self.shell_env.label.is_none() {
                        self.shell_env.vars.clear();
                    }
                    let snap = self.shell_env.clone();
                    if let Some(ref mut cb) = self.callbacks.on_shell_env_change {
                        cb(snap);
                    }
                }
            }
            "EnvVar" => {
                let Some((var_name, var_val)) = val.split_once('=') else {
                    return;
                };
                if !is_allowed_shell_env_var(var_name) {
                    return;
                }
                let trimmed = var_val.trim();
                let changed = if trimmed.is_empty() {
                    self.shell_env.vars.remove(var_name).is_some()
                } else {
                    self.shell_env
                        .vars
                        .insert(var_name.to_string(), trimmed.to_string())
                        .as_deref()
                        != Some(trimmed)
                };
                if changed {
                    let snap = self.shell_env.clone();
                    if let Some(ref mut cb) = self.callbacks.on_shell_env_change {
                        cb(snap);
                    }
                }
            }
            "EnvReset" if !self.shell_env.is_empty() => {
                self.shell_env = crate::event::ShellEnv::default();
                let snap = self.shell_env.clone();
                if let Some(ref mut cb) = self.callbacks.on_shell_env_change {
                    cb(snap);
                }
            }
            _ => {}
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

/// Returns `true` when an `OSC 9;<body>` payload (already excluding `OSC 9;4`)
/// matches a ConEmu / Windows Terminal control subcommand such as `9;9;<cwd>`
/// (current working directory), `9;3;<title>`, `9;1;<ms>` (sleep), or `9;5`/`9;12`
/// (wait for input), which must not be surfaced as an iTerm2 desktop notification.
fn is_conemu_osc9_subcommand(body: &str) -> bool {
    if matches!(body, "5" | "9" | "12") {
        return true;
    }
    if let Some((head, _)) = body.split_once(';') {
        return matches!(
            head,
            "1" | "2" | "3" | "5" | "6" | "7" | "8" | "9" | "10" | "11" | "12"
        );
    }
    false
}

fn is_allowed_shell_env_var(name: &str) -> bool {
    matches!(
        name,
        "VIRTUAL_ENV" | "CONDA_PREFIX" | "CONDA_DEFAULT_ENV" | "IN_NIX_SHELL" | "DIRENV_DIR"
    )
}

/// Decode an `OSC 7` URI (`file://[host]/path`) into `(optional_host, decoded_path)`.
pub(crate) fn decode_osc7_uri(raw: &str) -> Option<(Option<String>, String)> {
    if let Some(rest) = raw.strip_prefix("file://") {
        let slash = rest.find('/')?;
        let host_raw = rest[..slash].trim();
        let host = if host_raw.is_empty() {
            None
        } else {
            Some(percent_decode(host_raw))
        };
        let mut path = percent_decode(&rest[slash..]);
        // Normalize Windows drive-letter URIs like `file://HOST/C:/Users/...` -> `C:/Users/...`.
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            path.remove(0);
        }
        return Some((host, path));
    }
    if raw.starts_with('/') {
        return Some((None, raw.to_string()));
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

fn format_sgr_style(style: CellStyle) -> String {
    let mut parts: Vec<String> = vec!["0".to_string()];
    if style.flags.contains(StyleFlags::BOLD) {
        parts.push("1".to_string());
    }
    if style.flags.contains(StyleFlags::FAINT) {
        parts.push("2".to_string());
    }
    if style.flags.contains(StyleFlags::ITALIC) {
        parts.push("3".to_string());
    }
    match style.underline_style {
        UnderlineStyle::None => {}
        UnderlineStyle::Single => parts.push("4".to_string()),
        UnderlineStyle::Double => parts.push("4:2".to_string()),
        UnderlineStyle::Curly => parts.push("4:3".to_string()),
        UnderlineStyle::Dotted => parts.push("4:4".to_string()),
        UnderlineStyle::Dashed => parts.push("4:5".to_string()),
    }
    if style.flags.contains(StyleFlags::BLINK) {
        parts.push("5".to_string());
    }
    if style.flags.contains(StyleFlags::INVERSE) {
        parts.push("7".to_string());
    }
    if style.flags.contains(StyleFlags::INVISIBLE) {
        parts.push("8".to_string());
    }
    if style.flags.contains(StyleFlags::STRIKETHROUGH) {
        parts.push("9".to_string());
    }
    if style.flags.contains(StyleFlags::OVERLINE) {
        parts.push("53".to_string());
    }
    match style.foreground {
        TerminalColor::Default => {}
        TerminalColor::Palette(idx @ 0..=7) => parts.push(format!("{}", 30 + idx)),
        TerminalColor::Palette(idx @ 8..=15) => parts.push(format!("{}", 90 + (idx - 8))),
        TerminalColor::Palette(idx) => parts.push(format!("38:5:{idx}")),
        TerminalColor::Rgb(r, g, b) => parts.push(format!("38:2::{r}:{g}:{b}")),
    }
    match style.background {
        TerminalColor::Default => {}
        TerminalColor::Palette(idx @ 0..=7) => parts.push(format!("{}", 40 + idx)),
        TerminalColor::Palette(idx @ 8..=15) => parts.push(format!("{}", 100 + (idx - 8))),
        TerminalColor::Palette(idx) => parts.push(format!("48:5:{idx}")),
        TerminalColor::Rgb(r, g, b) => parts.push(format!("48:2::{r}:{g}:{b}")),
    }
    match style.underline_color {
        TerminalColor::Default => {}
        TerminalColor::Palette(idx) => parts.push(format!("58:5:{idx}")),
        TerminalColor::Rgb(r, g, b) => parts.push(format!("58:2::{r}:{g}:{b}")),
    }
    parts.join(";")
}

fn terminfo_capability(name: &str) -> Option<&'static str> {
    match name {
        "TN" => Some("xterm-256color"),
        "RGB" | "Tc" | "Sync" | "fullkbd" => Some(""),
        "Su" | "U8" => Some("1"),
        "colors" => Some("256"),
        "Smulx" => Some("\x1b[4:%p1%dm"),
        "Setulc" => Some("\x1b[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm"),
        "setrgbf" => Some("\x1b[38:2::%p1%d:%p2%d:%p3%dm"),
        "setrgbb" => Some("\x1b[48:2::%p1%d:%p2%d:%p3%dm"),
        "setaf" => Some("\x1b[%?%p1%{8}%<%t3%p1%d%e%p1%{16}%<%t9%p1%{8}%-%d%e38;5;%p1%d%;m"),
        "setab" => Some("\x1b[%?%p1%{8}%<%t4%p1%d%e%p1%{16}%<%t10%p1%{8}%-%d%e48;5;%p1%d%;m"),
        "Ms" => Some("\x1b]52;%p1%s;%p2%s\x07"),
        "Smxx" => Some("\x1b[9m"),
        "Rmxx" => Some("\x1b[29m"),
        "Smol" => Some("\x1b[53m"),
        "Rmol" => Some("\x1b[55m"),
        "sitm" => Some("\x1b[3m"),
        "ritm" => Some("\x1b[23m"),
        "bold" => Some("\x1b[1m"),
        "dim" => Some("\x1b[2m"),
        "blink" => Some("\x1b[5m"),
        "rev" => Some("\x1b[7m"),
        "invis" => Some("\x1b[8m"),
        "sgr0" => Some("\x1b[0m"),
        "smcup" => Some("\x1b[?1049h"),
        "rmcup" => Some("\x1b[?1049l"),
        "csr" => Some("\x1b[%i%p1%d;%p2%dr"),
        "Ss" => Some("\x1b[%p1%d q"),
        "Se" => Some("\x1b[2 q"),
        "Cs" => Some("\x1b]12;%p1%s\x07"),
        "Cr" => Some("\x1b]112\x07"),
        "kbs" => Some("\x7f"),
        "kcbt" => Some("\x1b[Z"),
        "kcuu1" => Some("\x1bOA"),
        "kcud1" => Some("\x1bOB"),
        "kcuf1" => Some("\x1bOC"),
        "kcub1" => Some("\x1bOD"),
        "kdch1" => Some("\x1b[3~"),
        "khome" => Some("\x1bOH"),
        "kend" => Some("\x1bOF"),
        "kpp" => Some("\x1b[5~"),
        "knp" => Some("\x1b[6~"),
        "query-os-name" => Some(std::env::consts::OS),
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

/// Unescape VS Code `OSC 633;E` command escapes (`\\`, `\x3b`, `\x0a`, `\x0d`).
fn unescape_osc633_command(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                    continue;
                }
                b'x' if i + 3 < bytes.len() => {
                    if let (Some(hi), Some(lo)) =
                        (hex_nibble(bytes[i + 2]), hex_nibble(bytes[i + 3]))
                    {
                        out.push((hi << 4) | lo);
                        i += 4;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Collapse control characters and runs of whitespace into single spaces,
/// returning `None` if nothing remains.
fn sanitize_shell_command(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TerminalSession;
    use crate::event::TerminalEvent;
    use std::sync::{Arc, Mutex};

    #[test]
    fn osc9_4_parses_progress_states_and_ignores_notifications() {
        let session = TerminalSession::with_size(80, 24, 100);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        let _obs = session.add_observer(move |ev| {
            if let TerminalEvent::ProgressChanged(state) = ev {
                seen_cb.lock().unwrap().push(state);
            }
        });

        session.feed_str("\x1b]9;4;3\x07");
        assert_eq!(session.progress(), ProgressState::Indeterminate);
        session.feed_str("\x1b]9;4;1;42\x1b\\");
        assert_eq!(session.progress(), ProgressState::Normal(42));
        session.feed_str("\x1b]9;4;1;150\x07");
        assert_eq!(session.progress(), ProgressState::Normal(100));
        session.feed_str("\x1b]9;4;4;60\x07");
        assert_eq!(session.progress(), ProgressState::Paused(Some(60)));
        session.feed_str("\x1b]9;4;2\x07");
        assert_eq!(session.progress(), ProgressState::Error(None));
        session.feed_str("\x1b]9;4;0\x07");
        assert_eq!(session.progress(), ProgressState::Hidden);

        // Plain iTerm2 notification (`OSC 9;message`) must not emit progress.
        session.feed_str("\x1b]9;Task complete\x07");
        assert_eq!(session.progress(), ProgressState::Hidden);

        let recorded = seen.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ProgressState::Indeterminate,
                ProgressState::Normal(42),
                ProgressState::Normal(100),
                ProgressState::Paused(Some(60)),
                ProgressState::Error(None),
                ProgressState::Hidden,
            ]
        );
    }

    #[test]
    fn output_fingerprint_ignores_style_only_redraws_and_local_scroll() {
        let session = TerminalSession::with_size(40, 10, 100);
        session.feed_str("hello world");
        let (gen1, hash1) = session.output_fingerprint();

        // Identical text redrawn with different SGR colors (e.g. software cursor blink).
        session.feed_str("\x1b[1;1H\x1b[7mhello world\x1b[0m");
        let (gen2, hash2) = session.output_fingerprint();
        assert!(gen2 > gen1);
        assert_eq!(hash1, hash2);

        // Pure OSC title change does not change visible text hash.
        session.feed_str("\x1b]0;Antigravity — macros\x07");
        let (gen3, hash3) = session.output_fingerprint();
        assert!(gen3 > gen2);
        assert_eq!(hash1, hash3);

        // Local scroll does not advance output_generation.
        session.scroll(1);
        let (gen4, hash4) = session.output_fingerprint();
        assert_eq!(gen4, gen3);
        assert_eq!(hash4, hash3);

        // Actual text change (e.g. spinner tick or streamed token) changes hash.
        session.feed_str("\x1b[2;1H\u{280b} Thinking...");
        let (gen5, hash5) = session.output_fingerprint();
        assert!(gen5 > gen4);
        assert_ne!(hash5, hash1);
    }
}
