use super::datum::{Datum, DatumKind, SyntaxSymbol};
use super::error::{SchemeError, SchemeResult};
use super::lexer::{Lexer, Token, TokenKind};
use super::source_location::SourceSpan;

const MAX_PARSE_DEPTH: usize = 128;

/// Recursive-descent S-expression reader producing `Vec<Datum>` with exact `SourceSpan`s.
pub struct Parser {
    tokens: Vec<Token>,
    index: usize,
    depth: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            index: 0,
            depth: 0,
        }
    }

    pub fn parse(source: &str, source_name: &str) -> SchemeResult<Vec<Datum>> {
        let mut lexer = Lexer::new(source, source_name);
        let tokens = lexer.tokenize()?;
        let mut parser = Self::new(tokens);
        parser.parse_all()
    }

    pub fn parse_all(&mut self) -> SchemeResult<Vec<Datum>> {
        let mut forms = Vec::new();
        while !self.is_at_end() {
            if let Some(datum) = self.parse_datum_skipping_comments()? {
                forms.push(datum);
            }
        }
        Ok(forms)
    }

    pub fn parse_next_datum(&mut self) -> SchemeResult<Option<Datum>> {
        self.parse_datum_skipping_comments()
    }

    fn current(&self) -> &Token {
        let idx = self.index.min(self.tokens.len().saturating_sub(1));
        &self.tokens[idx]
    }

    fn is_at_end(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }

    fn advance(&mut self) -> Token {
        let tok = self.current().clone();
        if self.index + 1 < self.tokens.len() {
            self.index += 1;
        }
        tok
    }

    fn skip_datum_comments(&mut self) -> SchemeResult<()> {
        while matches!(self.current().kind, TokenKind::DatumComment) {
            let comment_tok = self.advance();
            if self.is_at_end() {
                return Err(SchemeError::parse(
                    "Expected datum after '#;'",
                    comment_tok.span,
                ));
            }
            let _ = self.parse_datum()?;
        }
        Ok(())
    }

    fn parse_datum_skipping_comments(&mut self) -> SchemeResult<Option<Datum>> {
        self.skip_datum_comments()?;
        if self.is_at_end() {
            return Ok(None);
        }
        Ok(Some(self.parse_datum()?))
    }

    fn parse_datum(&mut self) -> SchemeResult<Datum> {
        self.skip_datum_comments()?;
        let tok = self.current().clone();
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(SchemeError::parse(
                "Maximum S-expression nesting depth exceeded",
                tok.span,
            ));
        }
        self.depth += 1;
        let res = self.parse_datum_inner(tok);
        self.depth -= 1;
        res
    }

    fn parse_datum_inner(&mut self, tok: Token) -> SchemeResult<Datum> {
        match tok.kind {
            TokenKind::Bool(b) => {
                self.advance();
                Ok(Datum::new(DatumKind::Bool(b), tok.span))
            }
            TokenKind::Int(i) => {
                self.advance();
                Ok(Datum::new(DatumKind::Int(i), tok.span))
            }
            TokenKind::BigInt(b) => {
                self.advance();
                Ok(Datum::new(DatumKind::BigInt(b), tok.span))
            }
            TokenKind::Rational(n, d) => {
                self.advance();
                Ok(Datum::new(DatumKind::Rational(n, d), tok.span))
            }
            TokenKind::Float(f) => {
                self.advance();
                Ok(Datum::new(DatumKind::Float(f), tok.span))
            }
            TokenKind::Char(c) => {
                self.advance();
                Ok(Datum::new(DatumKind::Char(c), tok.span))
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(Datum::new(DatumKind::String(s), tok.span))
            }
            TokenKind::Symbol(s) => {
                self.advance();
                Ok(Datum::new(
                    DatumKind::Symbol(SyntaxSymbol::new(s)),
                    tok.span,
                ))
            }
            TokenKind::Keyword(k) => {
                self.advance();
                Ok(Datum::new(DatumKind::Keyword(k), tok.span))
            }
            TokenKind::Quote => self.parse_prefix_form("quote"),
            TokenKind::Quasiquote => self.parse_prefix_form("quasiquote"),
            TokenKind::Unquote => self.parse_prefix_form("unquote"),
            TokenKind::UnquoteSplicing => self.parse_prefix_form("unquote-splicing"),
            TokenKind::LeftParen => self.parse_list(TokenKind::RightParen, ")"),
            TokenKind::LeftBracket => self.parse_list(TokenKind::RightBracket, "]"),
            TokenKind::VectorOpen => self.parse_vector(),
            TokenKind::BytevectorOpen => self.parse_bytevector(),
            TokenKind::RightParen => Err(SchemeError::parse("Unexpected ')'", tok.span)),
            TokenKind::RightBracket => Err(SchemeError::parse("Unexpected ']'", tok.span)),
            TokenKind::Dot => Err(SchemeError::parse(
                "Unexpected '.' outside of dotted pair",
                tok.span,
            )),
            TokenKind::DatumComment => Err(SchemeError::parse("Unexpected '#;'", tok.span)),
            TokenKind::Eof => Err(SchemeError::parse("Unexpected end of input", tok.span)),
        }
    }

    fn parse_prefix_form(&mut self, name: &str) -> SchemeResult<Datum> {
        let prefix_tok = self.advance();
        if self.is_at_end() {
            return Err(SchemeError::parse(
                format!("Expected datum after '{name}' shorthand"),
                prefix_tok.span,
            ));
        }
        let inner = self.parse_datum()?;
        let span = SourceSpan::new(
            prefix_tok.span.source_name.clone(),
            prefix_tok.span.start,
            inner.span.end,
        );
        Ok(Datum::list(
            vec![Datum::symbol(name, prefix_tok.span), inner],
            span,
        ))
    }

    fn parse_list(&mut self, closing: TokenKind, closing_char: &str) -> SchemeResult<Datum> {
        let open_tok = self.advance();
        let mut elements = Vec::new();

        loop {
            self.skip_datum_comments()?;

            if self.current().kind == closing {
                let close_tok = self.advance();
                let span = SourceSpan::new(
                    open_tok.span.source_name.clone(),
                    open_tok.span.start,
                    close_tok.span.end,
                );
                return Ok(Datum::list(elements, span));
            }

            if self.is_at_end() {
                return Err(SchemeError::parse(
                    format!("Unclosed list: expected '{closing_char}'"),
                    open_tok.span,
                ));
            }

            if matches!(self.current().kind, TokenKind::Dot) {
                let dot_tok = self.advance();
                if elements.is_empty() {
                    return Err(SchemeError::parse(
                        "Unexpected '.' at start of list",
                        dot_tok.span,
                    ));
                }
                let tail = self.parse_datum()?;
                self.skip_datum_comments()?;
                if self.current().kind != closing {
                    return Err(SchemeError::parse(
                        format!("Expected '{closing_char}' after dotted tail"),
                        self.current().span.clone(),
                    ));
                }
                let close_tok = self.advance();
                let span = SourceSpan::new(
                    open_tok.span.source_name.clone(),
                    open_tok.span.start,
                    close_tok.span.end,
                );
                return Ok(Datum::new(
                    DatumKind::DottedList(elements, Box::new(tail)),
                    span,
                ));
            }

            elements.push(self.parse_datum()?);
        }
    }

    fn parse_vector(&mut self) -> SchemeResult<Datum> {
        let open_tok = self.advance();
        let mut elements = Vec::new();
        loop {
            self.skip_datum_comments()?;
            if matches!(self.current().kind, TokenKind::RightParen) {
                let close_tok = self.advance();
                let span = SourceSpan::new(
                    open_tok.span.source_name.clone(),
                    open_tok.span.start,
                    close_tok.span.end,
                );
                return Ok(Datum::new(DatumKind::Vector(elements), span));
            }
            if self.is_at_end() {
                return Err(SchemeError::parse(
                    "Unclosed vector `#(...)`",
                    open_tok.span,
                ));
            }
            elements.push(self.parse_datum()?);
        }
    }

    fn parse_bytevector(&mut self) -> SchemeResult<Datum> {
        let open_tok = self.advance();
        let mut bytes = Vec::new();
        loop {
            self.skip_datum_comments()?;
            if matches!(self.current().kind, TokenKind::RightParen) {
                let close_tok = self.advance();
                let span = SourceSpan::new(
                    open_tok.span.source_name.clone(),
                    open_tok.span.start,
                    close_tok.span.end,
                );
                return Ok(Datum::new(DatumKind::Bytevector(bytes), span));
            }
            if self.is_at_end() {
                return Err(SchemeError::parse(
                    "Unclosed bytevector `#u8(...)`",
                    open_tok.span,
                ));
            }
            let item = self.parse_datum()?;
            match item.kind {
                DatumKind::Int(n) if (0..=255).contains(&n) => bytes.push(n as u8),
                _ => {
                    return Err(SchemeError::parse(
                        "Bytevector elements must be integers in 0..255",
                        item.span,
                    ));
                }
            }
        }
    }
}
