use crate::value::BigInt;

use super::error::{SchemeError, SchemeResult};
use super::source_location::{SourcePosition, SourceSpan};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Dot,
    Quote,
    Quasiquote,
    Unquote,
    UnquoteSplicing,
    VectorOpen,
    BytevectorOpen,
    DatumComment,
    Bool(bool),
    Int(i64),
    BigInt(BigInt),
    Rational(BigInt, BigInt),
    Float(f64),
    Char(char),
    String(String),
    Symbol(String),
    Keyword(String),
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: SourceSpan,
}

/// High-throughput UTF-8 byte-scanning R7RS + Steel lexer.
pub struct Lexer<'a> {
    source_name: String,
    source: &'a str,
    bytes: &'a [u8],
    index: usize,
    line: u32,
    column: u32,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str, source_name: impl Into<String>) -> Self {
        Self {
            source_name: source_name.into(),
            source,
            bytes: source.as_bytes(),
            index: 0,
            line: 1,
            column: 1,
        }
    }

    pub fn tokenize(&mut self) -> SchemeResult<Vec<Token>> {
        let mut tokens = Vec::with_capacity(self.bytes.len() / 3 + 4);

        loop {
            self.skip_whitespace_and_comments()?;
            let start = self.current_position();
            let Some(b) = self.peek(0) else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: SourceSpan::new(self.source_name.clone(), start, start),
                });
                break;
            };

            match b {
                b'(' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::LeftParen, start));
                }
                b')' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::RightParen, start));
                }
                b'[' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::LeftBracket, start));
                }
                b']' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::RightBracket, start));
                }
                b'\'' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::Quote, start));
                }
                b'`' => {
                    self.advance();
                    tokens.push(self.make_token(TokenKind::Quasiquote, start));
                }
                b',' => {
                    self.advance();
                    if self.peek(0) == Some(b'@') {
                        self.advance();
                        tokens.push(self.make_token(TokenKind::UnquoteSplicing, start));
                    } else {
                        tokens.push(self.make_token(TokenKind::Unquote, start));
                    }
                }
                b'"' => {
                    let s = self.read_string(start)?;
                    tokens.push(self.make_token(TokenKind::String(s), start));
                }
                b'|' => {
                    let sym = self.read_escaped_symbol(start)?;
                    tokens.push(self.make_token(TokenKind::Symbol(sym), start));
                }
                b'#' => {
                    let tok = self.read_hash_token(start)?;
                    tokens.push(tok);
                }
                _ => {
                    let tok = self.read_atom(start)?;
                    tokens.push(tok);
                }
            }
        }

        Ok(tokens)
    }

    #[inline(always)]
    fn current_position(&self) -> SourcePosition {
        SourcePosition::new(self.line, self.column, self.index)
    }

    #[inline(always)]
    fn make_token(&self, kind: TokenKind, start: SourcePosition) -> Token {
        Token {
            kind,
            span: SourceSpan::new(self.source_name.clone(), start, self.current_position()),
        }
    }

    #[inline(always)]
    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.index + offset).copied()
    }

    #[inline(always)]
    fn advance(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.index)?;
        self.index += 1;
        if b == b'\n' {
            self.line += 1;
            self.column = 1;
        } else if (b & 0xC0) != 0x80 {
            // Advance column on UTF-8 lead bytes (not continuation bytes) for accurate caret positions.
            self.column += 1;
        }
        Some(b)
    }

    #[inline(always)]
    fn is_ascii_whitespace(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
    }

    #[inline(always)]
    fn is_delimiter(b: Option<u8>) -> bool {
        match b {
            None => true,
            Some(c) => matches!(
                c,
                b' ' | b'\t'
                    | b'\n'
                    | b'\r'
                    | 0x0B
                    | 0x0C
                    | b'('
                    | b')'
                    | b'['
                    | b']'
                    | b'"'
                    | b';'
            ),
        }
    }

    fn skip_whitespace_and_comments(&mut self) -> SchemeResult<()> {
        while let Some(b) = self.peek(0) {
            if Self::is_ascii_whitespace(b) {
                self.advance();
            } else if b == b';' {
                while let Some(c) = self.peek(0) {
                    if c == b'\n' {
                        break;
                    }
                    self.advance();
                }
            } else if b == b'#' && self.peek(1) == Some(b'|') {
                self.skip_block_comment()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn skip_block_comment(&mut self) -> SchemeResult<()> {
        let start = self.current_position();
        self.advance();
        self.advance();
        let mut depth = 1usize;
        while depth > 0 {
            let Some(b) = self.peek(0) else {
                return Err(SchemeError::lex(
                    "Unterminated block comment `#| ... |#`",
                    SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                ));
            };
            if b == b'#' && self.peek(1) == Some(b'|') {
                self.advance();
                self.advance();
                depth += 1;
            } else if b == b'|' && self.peek(1) == Some(b'#') {
                self.advance();
                self.advance();
                depth -= 1;
            } else {
                self.advance();
            }
        }
        Ok(())
    }

    fn read_string(&mut self, start: SourcePosition) -> SchemeResult<String> {
        self.advance(); // opening '"'
        let content_start = self.index;
        let mut scan = self.index;

        // Fast scan for unescaped strings
        while scan < self.bytes.len() {
            let b = self.bytes[scan];
            if b == b'"' {
                let result = self.source[content_start..scan].to_string();
                while self.index <= scan {
                    self.advance();
                }
                return Ok(result);
            }
            if b == b'\\' {
                break;
            }
            scan += 1;
        }

        let mut out = Vec::with_capacity(32);
        while let Some(b) = self.peek(0) {
            if b == b'"' {
                self.advance();
                return String::from_utf8(out).map_err(|_| {
                    SchemeError::lex(
                        "Invalid UTF-8 in string literal",
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    )
                });
            }
            if b == b'\\' {
                self.advance();
                let Some(esc) = self.advance() else {
                    return Err(SchemeError::lex(
                        "Unterminated escape sequence in string literal",
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    ));
                };
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'0' => out.push(0x00),
                    b'x' => {
                        let hex_start = self.index;
                        while let Some(hc) = self.peek(0) {
                            if hc == b';' {
                                break;
                            }
                            self.advance();
                        }
                        let hex_end = self.index;
                        if self.peek(0) != Some(b';') {
                            return Err(SchemeError::lex(
                                "Expected ';' after hex escape `\\x...;`",
                                SourceSpan::new(
                                    self.source_name.clone(),
                                    start,
                                    self.current_position(),
                                ),
                            ));
                        }
                        self.advance();
                        let hex = &self.source[hex_start..hex_end];
                        let code = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                        let Some(ch) = code else {
                            return Err(SchemeError::lex(
                                format!("Invalid hex scalar `\\x{hex};`"),
                                SourceSpan::new(
                                    self.source_name.clone(),
                                    start,
                                    self.current_position(),
                                ),
                            ));
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    b'\n' => {
                        while let Some(ws) = self.peek(0) {
                            if ws == b' ' || ws == b'\t' {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                    }
                    other => out.push(other),
                }
            } else {
                self.advance();
                out.push(b);
            }
        }

        Err(SchemeError::lex(
            "Unterminated string literal",
            SourceSpan::new(self.source_name.clone(), start, self.current_position()),
        ))
    }

    fn read_escaped_symbol(&mut self, start: SourcePosition) -> SchemeResult<String> {
        self.advance(); // '|'
        let mut out = Vec::new();
        while let Some(b) = self.peek(0) {
            if b == b'|' {
                self.advance();
                return String::from_utf8(out).map_err(|_| {
                    SchemeError::lex(
                        "Invalid UTF-8 in escaped symbol",
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    )
                });
            }
            if b == b'\\' {
                self.advance();
                let Some(esc) = self.advance() else {
                    return Err(SchemeError::lex(
                        "Unterminated escape sequence in escaped symbol `|...|`",
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    ));
                };
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'|' => out.push(b'|'),
                    b'\\' => out.push(b'\\'),
                    b'x' => {
                        let hex_start = self.index;
                        while let Some(hc) = self.peek(0) {
                            if hc == b';' {
                                break;
                            }
                            self.advance();
                        }
                        let hex_end = self.index;
                        if self.peek(0) != Some(b';') {
                            return Err(SchemeError::lex(
                                "Expected ';' after hex escape `\\x...;` in symbol",
                                SourceSpan::new(
                                    self.source_name.clone(),
                                    start,
                                    self.current_position(),
                                ),
                            ));
                        }
                        self.advance();
                        let hex = &self.source[hex_start..hex_end];
                        let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                        else {
                            return Err(SchemeError::lex(
                                format!("Invalid hex scalar `\\x{hex};` in symbol"),
                                SourceSpan::new(
                                    self.source_name.clone(),
                                    start,
                                    self.current_position(),
                                ),
                            ));
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    other => out.push(other),
                }
            } else {
                self.advance();
                out.push(b);
            }
        }
        Err(SchemeError::lex(
            "Unterminated escaped symbol `|...|`",
            SourceSpan::new(self.source_name.clone(), start, self.current_position()),
        ))
    }

    fn read_hash_token(&mut self, start: SourcePosition) -> SchemeResult<Token> {
        self.advance(); // '#'
        let Some(next) = self.peek(0) else {
            return Err(SchemeError::lex(
                "Unexpected end of input after '#'",
                SourceSpan::new(self.source_name.clone(), start, self.current_position()),
            ));
        };

        match next {
            b'(' => {
                self.advance();
                Ok(self.make_token(TokenKind::VectorOpen, start))
            }
            b';' => {
                self.advance();
                Ok(self.make_token(TokenKind::DatumComment, start))
            }
            b':' => {
                self.advance();
                let kw = self.read_identifier_slice().to_string();
                if kw.is_empty() {
                    return Err(SchemeError::lex(
                        "Expected keyword name after '#:'",
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    ));
                }
                Ok(self.make_token(TokenKind::Keyword(kw), start))
            }
            b'\\' => {
                self.advance();
                let ch = self.read_character_literal(start)?;
                Ok(self.make_token(TokenKind::Char(ch), start))
            }
            b't' | b'T' | b'f' | b'F' => {
                let word = self.read_identifier_slice().to_ascii_lowercase();
                if word == "t" || word == "true" {
                    Ok(self.make_token(TokenKind::Bool(true), start))
                } else if word == "f" || word == "false" {
                    Ok(self.make_token(TokenKind::Bool(false), start))
                } else {
                    Err(SchemeError::lex(
                        format!("Invalid boolean literal '#{word}'"),
                        SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                    ))
                }
            }
            b'x' | b'X' => {
                self.advance();
                self.read_radix_number(16, "#x", start)
            }
            b'b' | b'B' => {
                self.advance();
                self.read_radix_number(2, "#b", start)
            }
            b'o' | b'O' => {
                self.advance();
                self.read_radix_number(8, "#o", start)
            }
            b'd' | b'D' => {
                self.advance();
                self.read_radix_number(10, "#d", start)
            }
            b'u' if self.peek(1) == Some(b'8') && self.peek(2) == Some(b'(') => {
                self.advance();
                self.advance();
                self.advance();
                Ok(self.make_token(TokenKind::BytevectorOpen, start))
            }
            _ => {
                let rest = self.read_identifier_slice().to_string();
                Err(SchemeError::lex(
                    format!("Unknown reader dispatch '#{rest}'"),
                    SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                ))
            }
        }
    }

    fn read_character_literal(&mut self, start: SourcePosition) -> SchemeResult<char> {
        if self.index >= self.bytes.len() {
            return Err(SchemeError::lex(
                "Unexpected end of input in character literal",
                SourceSpan::new(self.source_name.clone(), start, self.current_position()),
            ));
        }
        let lit_start = self.index;
        // Consume at least one full UTF-8 scalar (handles `#\(` and `#\ `)
        self.advance();
        while let Some(b) = self.peek(0) {
            if (b & 0xC0) == 0x80 {
                self.advance();
            } else {
                break;
            }
        }

        if Self::is_delimiter(self.peek(0)) {
            let s = &self.source[lit_start..self.index];
            let mut chars = s.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return Ok(ch);
            }
            return Err(SchemeError::lex(
                "Character literal must be a single Unicode scalar",
                SourceSpan::new(self.source_name.clone(), start, self.current_position()),
            ));
        }

        while !Self::is_delimiter(self.peek(0)) {
            self.advance();
        }
        let name = &self.source[lit_start..self.index];
        match name.to_ascii_lowercase().as_str() {
            "space" => Ok(' '),
            "newline" => Ok('\n'),
            "tab" => Ok('\t'),
            "return" => Ok('\r'),
            "null" => Ok('\0'),
            "alarm" => Ok('\x07'),
            "backspace" => Ok('\x08'),
            "escape" => Ok('\x1B'),
            "delete" => Ok('\x7F'),
            _ => {
                if let Some(hex) = name.strip_prefix('x').or_else(|| name.strip_prefix('X'))
                    && let Ok(code) = u32::from_str_radix(hex, 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    return Ok(ch);
                }
                Err(SchemeError::lex(
                    format!("Unknown character name '#\\{name}'"),
                    SourceSpan::new(self.source_name.clone(), start, self.current_position()),
                ))
            }
        }
    }

    fn read_radix_number(
        &mut self,
        radix: u32,
        prefix: &str,
        start: SourcePosition,
    ) -> SchemeResult<Token> {
        let raw = self.read_identifier_slice().to_string();
        if raw.is_empty() {
            return Err(SchemeError::lex(
                format!("Invalid base-{radix} integer '{prefix}{raw}'"),
                SourceSpan::new(self.source_name.clone(), start, self.current_position()),
            ));
        }
        if let Ok(v) = i64::from_str_radix(&raw, radix) {
            return Ok(self.make_token(TokenKind::Int(v), start));
        }
        if let Some((num_str, den_str)) = raw.split_once('/')
            && let (Some(num), Some(den)) = (
                BigInt::from_str_radix(num_str, radix),
                BigInt::from_str_radix(den_str, radix),
            )
            && !den.is_zero()
            && !den.is_negative()
        {
            return Ok(self.make_token(TokenKind::Rational(num, den), start));
        }
        if let Some(big) = BigInt::from_str_radix(&raw, radix) {
            return Ok(self.make_token(TokenKind::BigInt(big), start));
        }
        Err(SchemeError::lex(
            format!("Invalid base-{radix} integer '{prefix}{raw}'"),
            SourceSpan::new(self.source_name.clone(), start, self.current_position()),
        ))
    }

    #[inline(always)]
    fn read_identifier_slice(&mut self) -> &'a str {
        let start_idx = self.index;
        while !Self::is_delimiter(self.peek(0)) {
            self.advance();
        }
        &self.source[start_idx..self.index]
    }

    fn read_atom(&mut self, start: SourcePosition) -> SchemeResult<Token> {
        let start_idx = self.index;
        while !Self::is_delimiter(self.peek(0)) {
            self.advance();
        }
        let end_idx = self.index;
        let len = end_idx - start_idx;

        if len == 1 && self.bytes[start_idx] == b'.' {
            return Ok(self.make_token(TokenKind::Dot, start));
        }

        let first = self.bytes[start_idx];
        let is_digit = first.is_ascii_digit();
        let is_signed_start = matches!(first, b'-' | b'+') && len > 1;

        if (is_digit || is_signed_start)
            && let Some(fast_int) = Self::parse_fast_i64(&self.bytes[start_idx..end_idx])
        {
            return Ok(self.make_token(TokenKind::Int(fast_int), start));
        }

        let text = &self.source[start_idx..end_idx];
        match text.to_ascii_lowercase().as_str() {
            "+inf.0" => return Ok(self.make_token(TokenKind::Float(f64::INFINITY), start)),
            "-inf.0" => return Ok(self.make_token(TokenKind::Float(f64::NEG_INFINITY), start)),
            "+nan.0" | "-nan.0" => return Ok(self.make_token(TokenKind::Float(f64::NAN), start)),
            _ => {}
        }

        if is_digit || is_signed_start {
            if let Some(big) = BigInt::from_str_radix(text, 10) {
                return Ok(self.make_token(TokenKind::BigInt(big), start));
            }
            if let Some((num_part, den_part)) = text.split_once('/')
                && !den_part.is_empty()
                && !den_part.starts_with('+')
                && !den_part.starts_with('-')
                && let (Some(num), Some(den)) = (
                    BigInt::from_str_radix(num_part, 10),
                    BigInt::from_str_radix(den_part, 10),
                )
                && !den.is_zero()
            {
                return Ok(self.make_token(TokenKind::Rational(num, den), start));
            }
        }

        if is_digit
            || is_signed_start
            || (first == b'.' && len > 1 && self.bytes[start_idx + 1].is_ascii_digit())
        {
            let all_float_chars = self.bytes[start_idx..end_idx]
                .iter()
                .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'));
            if all_float_chars && let Ok(dbl) = text.parse::<f64>() {
                return Ok(self.make_token(TokenKind::Float(dbl), start));
            }
        }

        Ok(self.make_token(TokenKind::Symbol(text.to_string()), start))
    }

    #[inline(always)]
    fn parse_fast_i64(slice: &[u8]) -> Option<i64> {
        let mut i = 0usize;
        let mut negative = false;
        match *slice.first()? {
            b'-' => {
                negative = true;
                i += 1;
            }
            b'+' => {
                i += 1;
            }
            _ => {}
        }
        if i >= slice.len() {
            return None;
        }
        let mut acc: i64 = 0;
        while i < slice.len() {
            let b = slice[i];
            if !b.is_ascii_digit() {
                return None;
            }
            let digit = (b - b'0') as i64;
            let m = acc.checked_mul(10)?;
            acc = if negative {
                m.checked_sub(digit)?
            } else {
                m.checked_add(digit)?
            };
            i += 1;
        }
        Some(acc)
    }
}
