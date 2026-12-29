//! High-throughput streaming Paul Williams VT500 / xterm / Ghostty byte state machine.
//!
//! Features:
//! - Contiguous printable ASCII bulk fast-path in ground state (`0x20..=0x7E`).
//! - Incremental UTF-8 decoding resilient to multi-byte scalars split across PTY reads.
//! - Zero-allocation fixed-capacity CSI parameter + colon subparameter buffer
//!   (`38:2::R:G:B`, `4:3` curly underlines, Kitty keyboard protocol).
//! - Bounded OSC / DCS / APC string collectors (16 MiB cap accommodates Kitty Graphics payloads).

use crate::simd::{find_osc_special, find_st_special, scan_non_control, scan_printable_ascii};
use crate::unicode_width::Utf8StreamDecoder;

/// Zero-allocation CSI parameter buffer supporting both `;`-separated parameters and
/// `:`-separated subparameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsiParams {
    storage: [u16; Self::MAX_PARAMS],
    len: usize,
    /// Bit `i` is set if parameter `i` is a colon-delimited subparameter of the preceding param.
    subparam_mask: u32,
    /// Leading private prefix byte (`?`, `>`, `<`, `=`), or `0` if none.
    pub private_prefix: u8,
}

impl Default for CsiParams {
    fn default() -> Self {
        Self::new()
    }
}

impl CsiParams {
    pub const MAX_PARAMS: usize = 32;

    pub const fn new() -> Self {
        Self {
            storage: [0; Self::MAX_PARAMS],
            len: 0,
            subparam_mask: 0,
            private_prefix: 0,
        }
    }

    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn reset(&mut self) {
        self.len = 0;
        self.subparam_mask = 0;
        self.private_prefix = 0;
    }

    #[inline(always)]
    pub fn push(&mut self, value: u16, is_subparam: bool) {
        if self.len >= Self::MAX_PARAMS {
            return;
        }
        let idx = self.len;
        self.storage[idx] = value;
        self.len += 1;
        if is_subparam && idx < 32 {
            self.subparam_mask |= 1u32 << idx;
        }
    }

    #[inline(always)]
    pub const fn is_subparam(&self, index: usize) -> bool {
        index < 32 && (self.subparam_mask & (1u32 << index)) != 0
    }

    #[inline(always)]
    pub const fn get(&self, index: usize) -> usize {
        if index < self.len {
            self.storage[index] as usize
        } else {
            0
        }
    }

    /// Returns parameter at `index`, substituting `default_val` if absent or `0`.
    #[inline(always)]
    pub const fn param(&self, index: usize, default_val: usize) -> usize {
        if index >= self.len {
            return default_val;
        }
        let v = self.storage[index] as usize;
        if v == 0 { default_val } else { v }
    }

    /// Iterates top-level parameter groups as slices `&[u16]` (first element is the main param,
    /// remaining elements are its colon-delimited subparameters). Zero heap allocation!
    pub fn iter_groups(&self) -> CsiParamGroups<'_> {
        CsiParamGroups {
            params: self,
            pos: 0,
        }
    }
}

/// Zero-allocation iterator over top-level CSI parameter groups and their colon subparameters.
pub struct CsiParamGroups<'a> {
    params: &'a CsiParams,
    pos: usize,
}

impl<'a> Iterator for CsiParamGroups<'a> {
    type Item = &'a [u16];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.params.len {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.params.len && self.params.is_subparam(self.pos) {
            self.pos += 1;
        }
        Some(&self.params.storage[start..self.pos])
    }
}

/// Callback receiver invoked by [`VtParser`] for each decoded terminal action.
pub trait VtActionHandler {
    /// Bulk printable ASCII fast-path (`0x20..=0x7E`) in ground state.
    fn print_ascii(&mut self, bytes: &[u8]);
    /// Single decoded Unicode scalar.
    fn print_char(&mut self, ch: char);
    /// C0 control byte (`0x00..=0x1F`, e.g., BEL, BS, HT, LF, CR).
    fn execute_control(&mut self, byte: u8);
    /// ESC sequence dispatch (`ESC [intermediates] final`).
    fn esc_dispatch(&mut self, intermediates: &[u8], final_byte: u8);
    /// CSI sequence dispatch (`ESC [ [prefix] params [intermediates] final`).
    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8);
    /// OSC string payload (`ESC ] payload BEL|ST`).
    fn osc_dispatch(&mut self, payload: &[u8]);
    /// DCS sequence (`ESC P [prefix] params [intermediates] final payload ST`).
    fn dcs_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        final_byte: u8,
        payload: &[u8],
    );
    /// APC string payload (`ESC _ payload ST`, e.g., Kitty Graphics Protocol).
    fn apc_dispatch(&mut self, payload: &[u8]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsPassthrough,
    DcsIgnore,
    OscString,
    ApcString,
    SosPmString,
}

/// Max OSC/DCS/APC buffer size (16 MiB accommodates Kitty Graphics PNG/RGBA payloads safely).
const MAX_STRING_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Capacity watermark above which `string_buffer` shrinks back after dispatching a large payload.
const STRING_BUFFER_SHRINK_THRESHOLD: usize = 64 * 1024;
/// Retained steady-state capacity after shrinking a large string payload buffer.
const STRING_BUFFER_RETAIN_CAP: usize = 4096;

/// High-throughput streaming VT500 / xterm / Ghostty parser.
#[derive(Debug, Clone)]
pub struct VtParser {
    state: State,
    utf8: Utf8StreamDecoder,
    csi_params: CsiParams,
    current_param: u32,
    has_param_digit: bool,
    next_is_subparam: bool,
    intermediates: [u8; 4],
    intermediates_len: usize,
    string_buffer: Vec<u8>,
    dcs_final_byte: u8,
    escape_pending_in_string: bool,
}

impl Default for VtParser {
    fn default() -> Self {
        Self::new()
    }
}

impl VtParser {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            utf8: Utf8StreamDecoder::new(),
            csi_params: CsiParams::new(),
            current_param: 0,
            has_param_digit: false,
            next_is_subparam: false,
            intermediates: [0; 4],
            intermediates_len: 0,
            string_buffer: Vec::with_capacity(256),
            dcs_final_byte: 0,
            escape_pending_in_string: false,
        }
    }

    pub fn reset(&mut self) {
        self.state = State::Ground;
        self.utf8.reset();
        self.csi_params.reset();
        self.current_param = 0;
        self.has_param_digit = false;
        self.next_is_subparam = false;
        self.intermediates_len = 0;
        self.string_buffer.clear();
        self.dcs_final_byte = 0;
        self.escape_pending_in_string = false;
    }

    /// Feeds a chunk of raw bytes from a PTY or string into the parser.
    pub fn feed<H: VtActionHandler>(&mut self, bytes: &[u8], handler: &mut H) {
        let count = bytes.len();
        let mut i = 0;
        while i < count {
            match self.state {
                State::Ground => {
                    let first = bytes[i];
                    if (0x20..=0x7E).contains(&first) {
                        // SIMD-accelerated contiguous printable ASCII fast-path.
                        let run_len = scan_printable_ascii(&bytes[i..]);
                        self.utf8.reset();
                        handler.print_ascii(&bytes[i..i + run_len]);
                        i += run_len;
                        continue;
                    }
                    if first >= 0x80 && self.utf8.is_idle() {
                        // SIMD non-control scan + bulk valid UTF-8 decoding fast-path.
                        let span_len = scan_non_control(&bytes[i..]);
                        let slice = &bytes[i..i + span_len];
                        let valid_len = match std::str::from_utf8(slice) {
                            Ok(s) => {
                                for ch in s.chars() {
                                    handler.print_char(ch);
                                }
                                span_len
                            }
                            Err(err) => {
                                let valid_up_to = err.valid_up_to();
                                if valid_up_to > 0 {
                                    // SAFETY: `std::str::from_utf8` guarantees `slice[..valid_up_to]` is valid UTF-8.
                                    let valid_str = unsafe {
                                        std::str::from_utf8_unchecked(&slice[..valid_up_to])
                                    };
                                    for ch in valid_str.chars() {
                                        handler.print_char(ch);
                                    }
                                }
                                valid_up_to
                            }
                        };
                        if valid_len > 0 {
                            i += valid_len;
                            continue;
                        }
                    }
                }
                State::OscString
                | State::ApcString
                | State::DcsPassthrough
                | State::SosPmString
                | State::DcsIgnore
                    if !self.escape_pending_in_string =>
                {
                    // SIMD bulk scan to the next terminator/abort byte (`ESC`, `BEL`, `CAN`, `SUB`).
                    let rest = &bytes[i..];
                    let bulk_len = if self.state == State::OscString {
                        find_osc_special(rest)
                    } else {
                        find_st_special(rest)
                    };
                    if bulk_len > 0 {
                        if !matches!(self.state, State::SosPmString | State::DcsIgnore) {
                            let avail =
                                MAX_STRING_PAYLOAD_BYTES.saturating_sub(self.string_buffer.len());
                            let copy_len = bulk_len.min(avail);
                            if copy_len > 0 {
                                self.string_buffer.extend_from_slice(&rest[..copy_len]);
                            }
                        }
                        i += bulk_len;
                        if i >= count {
                            break;
                        }
                    }
                }
                _ => {}
            }

            let byte = bytes[i];
            i += 1;
            self.process_byte(byte, handler);
        }
    }

    #[inline(always)]
    fn push_intermediate(&mut self, byte: u8) {
        if self.intermediates_len < self.intermediates.len() {
            self.intermediates[self.intermediates_len] = byte;
            self.intermediates_len += 1;
        }
    }

    #[inline(always)]
    fn process_byte<H: VtActionHandler>(&mut self, byte: u8, handler: &mut H) {
        match self.state {
            State::OscString
            | State::ApcString
            | State::DcsPassthrough
            | State::SosPmString
            | State::DcsIgnore => {
                self.process_string_byte(byte, handler);
                return;
            }
            _ => {}
        }

        // Anywhere transitions (CAN=0x18, SUB=0x1A, ESC=0x1B)
        if byte == 0x18 || byte == 0x1A {
            self.utf8.reset();
            self.state = State::Ground;
            handler.execute_control(byte);
            return;
        }
        if byte == 0x1B {
            self.utf8.reset();
            self.intermediates_len = 0;
            self.state = State::Escape;
            return;
        }

        match self.state {
            State::Ground => {
                if byte < 0x20 {
                    self.utf8.reset();
                    handler.execute_control(byte);
                } else if byte == 0x7F {
                    // DEL ignored in ground
                } else if byte < 0x7F {
                    self.utf8.reset();
                    handler.print_char(byte as char);
                } else if let Some(ch) = self.utf8.decode(byte) {
                    handler.print_char(ch);
                }
            }

            State::Escape => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                    self.state = State::EscapeIntermediate;
                } else if byte == 0x5B {
                    // '[' -> CSI
                    self.begin_csi();
                } else if byte == 0x5D {
                    // ']' -> OSC
                    self.begin_string(State::OscString);
                } else if byte == 0x50 {
                    // 'P' -> DCS
                    self.begin_dcs();
                } else if byte == 0x5F {
                    // '_' -> APC (Kitty Graphics Protocol)
                    self.begin_string(State::ApcString);
                } else if byte == 0x58 || byte == 0x5E {
                    // 'X' SOS or '^' PM
                    self.begin_string(State::SosPmString);
                } else if (0x30..=0x7E).contains(&byte) {
                    self.state = State::Ground;
                    handler.esc_dispatch(&self.intermediates[..self.intermediates_len], byte);
                } else {
                    self.state = State::Ground;
                }
            }

            State::EscapeIntermediate => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                } else if (0x30..=0x7E).contains(&byte) {
                    self.state = State::Ground;
                    handler.esc_dispatch(&self.intermediates[..self.intermediates_len], byte);
                } else {
                    self.state = State::Ground;
                }
            }

            State::CsiEntry => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if (0x3C..=0x3F).contains(&byte) {
                    // '<', '=', '>', '?'
                    self.csi_params.private_prefix = byte;
                    self.state = State::CsiParam;
                } else if byte.is_ascii_digit() {
                    self.current_param = (byte - b'0') as u32;
                    self.has_param_digit = true;
                    self.state = State::CsiParam;
                } else if byte == b';' || byte == b':' {
                    self.csi_params.push(0, false);
                    self.next_is_subparam = byte == b':';
                    self.state = State::CsiParam;
                } else if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                    self.state = State::CsiIntermediate;
                } else if (0x40..=0x7E).contains(&byte) {
                    self.state = State::Ground;
                    handler.csi_dispatch(
                        &self.csi_params,
                        &self.intermediates[..self.intermediates_len],
                        byte,
                    );
                } else if byte != 0x7F {
                    self.state = State::CsiIgnore;
                }
            }

            State::CsiParam => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if byte.is_ascii_digit() {
                    self.current_param =
                        (self.current_param * 10 + (byte - b'0') as u32).min(65535);
                    self.has_param_digit = true;
                } else if byte == b';' || byte == b':' {
                    self.flush_csi_param();
                    self.next_is_subparam = byte == b':';
                } else if (0x20..=0x2F).contains(&byte) {
                    self.flush_csi_param();
                    self.push_intermediate(byte);
                    self.state = State::CsiIntermediate;
                } else if (0x40..=0x7E).contains(&byte) {
                    self.flush_csi_param();
                    self.state = State::Ground;
                    handler.csi_dispatch(
                        &self.csi_params,
                        &self.intermediates[..self.intermediates_len],
                        byte,
                    );
                } else if byte != 0x7F {
                    self.state = State::CsiIgnore;
                }
            }

            State::CsiIntermediate => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                } else if (0x40..=0x7E).contains(&byte) {
                    self.state = State::Ground;
                    handler.csi_dispatch(
                        &self.csi_params,
                        &self.intermediates[..self.intermediates_len],
                        byte,
                    );
                } else if byte != 0x7F {
                    self.state = State::CsiIgnore;
                }
            }

            State::CsiIgnore => {
                if byte < 0x20 {
                    handler.execute_control(byte);
                } else if (0x40..=0x7E).contains(&byte) {
                    self.state = State::Ground;
                }
            }

            State::DcsEntry => {
                if (0x3C..=0x3F).contains(&byte) {
                    self.csi_params.private_prefix = byte;
                    self.state = State::DcsParam;
                } else if byte.is_ascii_digit() {
                    self.current_param = (byte - b'0') as u32;
                    self.has_param_digit = true;
                    self.state = State::DcsParam;
                } else if byte == b';' || byte == b':' {
                    self.csi_params.push(0, false);
                    self.next_is_subparam = byte == b':';
                    self.state = State::DcsParam;
                } else if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                    self.state = State::DcsIntermediate;
                } else if (0x40..=0x7E).contains(&byte) {
                    self.dcs_final_byte = byte;
                    self.string_buffer.clear();
                    self.escape_pending_in_string = false;
                    self.state = State::DcsPassthrough;
                } else if byte >= 0x20 {
                    self.state = State::DcsIgnore;
                }
            }

            State::DcsParam => {
                if byte.is_ascii_digit() {
                    self.current_param =
                        (self.current_param * 10 + (byte - b'0') as u32).min(65535);
                    self.has_param_digit = true;
                } else if byte == b';' || byte == b':' {
                    self.flush_csi_param();
                    self.next_is_subparam = byte == b':';
                } else if (0x20..=0x2F).contains(&byte) {
                    self.flush_csi_param();
                    self.push_intermediate(byte);
                    self.state = State::DcsIntermediate;
                } else if (0x40..=0x7E).contains(&byte) {
                    self.flush_csi_param();
                    self.dcs_final_byte = byte;
                    self.string_buffer.clear();
                    self.escape_pending_in_string = false;
                    self.state = State::DcsPassthrough;
                } else if byte >= 0x20 {
                    self.state = State::DcsIgnore;
                }
            }

            State::DcsIntermediate => {
                if (0x20..=0x2F).contains(&byte) {
                    self.push_intermediate(byte);
                } else if (0x40..=0x7E).contains(&byte) {
                    self.dcs_final_byte = byte;
                    self.string_buffer.clear();
                    self.escape_pending_in_string = false;
                    self.state = State::DcsPassthrough;
                } else if byte >= 0x20 {
                    self.state = State::DcsIgnore;
                }
            }

            _ => self.state = State::Ground,
        }
    }

    fn reset_sequence_params(&mut self) {
        self.csi_params.reset();
        self.current_param = 0;
        self.has_param_digit = false;
        self.next_is_subparam = false;
        self.intermediates_len = 0;
    }

    fn begin_csi(&mut self) {
        self.reset_sequence_params();
        self.state = State::CsiEntry;
    }

    fn begin_dcs(&mut self) {
        self.reset_sequence_params();
        self.dcs_final_byte = 0;
        self.state = State::DcsEntry;
    }

    fn begin_string(&mut self, next_state: State) {
        self.string_buffer.clear();
        self.escape_pending_in_string = false;
        self.state = next_state;
    }

    #[inline(always)]
    fn flush_csi_param(&mut self) {
        let val = if self.has_param_digit {
            self.current_param as u16
        } else {
            0
        };
        self.csi_params.push(val, self.next_is_subparam);
        self.current_param = 0;
        self.has_param_digit = false;
        self.next_is_subparam = false;
    }

    fn clear_string_buffer(&mut self) {
        self.string_buffer.clear();
        if self.string_buffer.capacity() > STRING_BUFFER_SHRINK_THRESHOLD {
            self.string_buffer.shrink_to(STRING_BUFFER_RETAIN_CAP);
        }
    }

    fn dispatch_current_string<H: VtActionHandler>(&mut self, state: State, handler: &mut H) {
        match state {
            State::OscString => handler.osc_dispatch(&self.string_buffer),
            State::ApcString => handler.apc_dispatch(&self.string_buffer),
            State::DcsPassthrough => handler.dcs_dispatch(
                &self.csi_params,
                &self.intermediates[..self.intermediates_len],
                self.dcs_final_byte,
                &self.string_buffer,
            ),
            _ => {}
        }
        self.clear_string_buffer();
    }

    fn process_string_byte<H: VtActionHandler>(&mut self, byte: u8, handler: &mut H) {
        let current_state = self.state;
        if self.escape_pending_in_string {
            self.escape_pending_in_string = false;
            if byte == 0x5C {
                // ST (`ESC \`)
                self.state = State::Ground;
                self.dispatch_current_string(current_state, handler);
                return;
            }
            // Aborted by a new ESC sequence
            self.state = State::Escape;
            self.intermediates_len = 0;
            self.process_byte(byte, handler);
            return;
        }

        if current_state == State::OscString && byte == 0x07 {
            // BEL terminates OSC
            self.state = State::Ground;
            self.dispatch_current_string(current_state, handler);
        } else if byte == 0x1B {
            self.escape_pending_in_string = true;
        } else if byte == 0x18 || byte == 0x1A {
            self.state = State::Ground;
            self.clear_string_buffer();
        } else if !matches!(current_state, State::SosPmString | State::DcsIgnore)
            && self.string_buffer.len() < MAX_STRING_PAYLOAD_BYTES
        {
            self.string_buffer.push(byte);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CountingHandler {
        last_osc_len: usize,
    }

    impl VtActionHandler for CountingHandler {
        fn print_ascii(&mut self, _bytes: &[u8]) {}
        fn print_char(&mut self, _ch: char) {}
        fn execute_control(&mut self, _byte: u8) {}
        fn esc_dispatch(&mut self, _intermediates: &[u8], _final_byte: u8) {}
        fn csi_dispatch(&mut self, _params: &CsiParams, _intermediates: &[u8], _final_byte: u8) {}
        fn osc_dispatch(&mut self, payload: &[u8]) {
            self.last_osc_len = payload.len();
        }
        fn dcs_dispatch(
            &mut self,
            _params: &CsiParams,
            _intermediates: &[u8],
            _final_byte: u8,
            _payload: &[u8],
        ) {
        }
        fn apc_dispatch(&mut self, _payload: &[u8]) {}
    }

    #[test]
    fn parser_shrinks_string_buffer_after_large_payload() {
        let mut parser = VtParser::new();
        let mut handler = CountingHandler { last_osc_len: 0 };
        let mut seq = Vec::with_capacity(130_000);
        seq.extend_from_slice(b"\x1b]0;");
        seq.resize(seq.len() + 128_000, b'A');
        seq.push(0x07);
        parser.feed(&seq, &mut handler);
        assert_eq!(handler.last_osc_len, 128_002);
        assert!(
            parser.string_buffer.capacity() <= STRING_BUFFER_SHRINK_THRESHOLD,
            "string_buffer retained oversized capacity {}",
            parser.string_buffer.capacity()
        );
    }
}
