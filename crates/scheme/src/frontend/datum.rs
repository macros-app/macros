use crate::value::BigInt;

use super::source_location::SourceSpan;

/// A hygienic identifier carrying its surface name and macro expansion marks (Flatt/Kohlbecker scopes).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxSymbol {
    pub name: String,
    pub marks: Vec<u64>,
}

impl SyntaxSymbol {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            marks: Vec::new(),
        }
    }

    pub fn with_marks(name: impl Into<String>, marks: Vec<u64>) -> Self {
        Self {
            name: name.into(),
            marks,
        }
    }

    /// Toggles `mark` in the sorted mark set (standard Kohlbecker/Dybvig mark cancellation).
    pub fn applying_mark(&self, mark: u64) -> Self {
        let mut next = self.marks.clone();
        if let Ok(idx) = next.binary_search(&mark) {
            next.remove(idx);
        } else {
            next.push(mark);
            next.sort_unstable();
        }
        Self {
            name: self.name.clone(),
            marks: next,
        }
    }

    /// Produces a unique mangled name for the compiler when marks are present.
    pub fn mangled_name(&self) -> String {
        if self.marks.is_empty() {
            return self.name.clone();
        }
        let mut out = format!("{}__hyg", self.name);
        for m in &self.marks {
            out.push('_');
            out.push_str(&m.to_string());
        }
        out
    }
}

/// An S-expression datum kind.
#[derive(Debug, Clone, PartialEq)]
pub enum DatumKind {
    Bool(bool),
    Int(i64),
    BigInt(BigInt),
    Rational(BigInt, BigInt),
    Float(f64),
    Char(char),
    String(String),
    Symbol(SyntaxSymbol),
    Keyword(String),
    List(Vec<Datum>),
    DottedList(Vec<Datum>, Box<Datum>),
    Vector(Vec<Datum>),
    Bytevector(Vec<u8>),
}

/// An S-expression datum with attached source span information.
/// Serves as both the parsed syntax tree and input/output of the hygienic macro expander.
#[derive(Debug, Clone, PartialEq)]
pub struct Datum {
    pub kind: DatumKind,
    pub span: SourceSpan,
}

impl Datum {
    pub fn new(kind: DatumKind, span: SourceSpan) -> Self {
        Self { kind, span }
    }

    pub fn synthetic(kind: DatumKind) -> Self {
        Self {
            kind,
            span: SourceSpan::synthetic(),
        }
    }

    pub fn symbol(name: impl Into<String>, span: SourceSpan) -> Self {
        Self {
            kind: DatumKind::Symbol(SyntaxSymbol::new(name)),
            span,
        }
    }

    pub fn symbol_with_marks(name: impl Into<String>, marks: Vec<u64>, span: SourceSpan) -> Self {
        Self {
            kind: DatumKind::Symbol(SyntaxSymbol::with_marks(name, marks)),
            span,
        }
    }

    pub fn list(items: Vec<Datum>, span: SourceSpan) -> Self {
        Self {
            kind: DatumKind::List(items),
            span,
        }
    }

    pub fn symbol_value(&self) -> Option<&SyntaxSymbol> {
        if let DatumKind::Symbol(s) = &self.kind {
            Some(s)
        } else {
            None
        }
    }

    pub fn symbol_name(&self) -> Option<&str> {
        if let DatumKind::Symbol(s) = &self.kind {
            Some(s.name.as_str())
        } else {
            None
        }
    }

    pub fn keyword_name(&self) -> Option<&str> {
        if let DatumKind::Keyword(k) = &self.kind {
            Some(k.as_str())
        } else {
            None
        }
    }

    /// Recursively applies a hygiene mark to all identifiers inside this datum.
    pub fn applying_mark(&self, mark: u64) -> Self {
        let kind = match &self.kind {
            DatumKind::Symbol(sym) => DatumKind::Symbol(sym.applying_mark(mark)),
            DatumKind::List(items) => {
                DatumKind::List(items.iter().map(|d| d.applying_mark(mark)).collect())
            }
            DatumKind::DottedList(head, tail) => DatumKind::DottedList(
                head.iter().map(|d| d.applying_mark(mark)).collect(),
                Box::new(tail.applying_mark(mark)),
            ),
            DatumKind::Vector(items) => {
                DatumKind::Vector(items.iter().map(|d| d.applying_mark(mark)).collect())
            }
            other => other.clone(),
        };
        Self {
            kind,
            span: self.span.clone(),
        }
    }

    /// Strips all hygiene marks (used when converting syntax to quoted runtime data).
    pub fn stripped_of_marks(&self) -> Self {
        let kind = match &self.kind {
            DatumKind::Symbol(sym) => DatumKind::Symbol(SyntaxSymbol::new(sym.name.clone())),
            DatumKind::List(items) => {
                DatumKind::List(items.iter().map(Self::stripped_of_marks).collect())
            }
            DatumKind::DottedList(head, tail) => DatumKind::DottedList(
                head.iter().map(Self::stripped_of_marks).collect(),
                Box::new(tail.stripped_of_marks()),
            ),
            DatumKind::Vector(items) => {
                DatumKind::Vector(items.iter().map(Self::stripped_of_marks).collect())
            }
            other => other.clone(),
        };
        Self {
            kind,
            span: self.span.clone(),
        }
    }

    /// Formats this datum back into readable Scheme S-expression syntax (used by macroexpand).
    pub fn format_sexp(&self) -> String {
        match &self.kind {
            DatumKind::Bool(b) => if *b { "#t" } else { "#f" }.to_string(),
            DatumKind::Int(i) => i.to_string(),
            DatumKind::BigInt(b) => b.to_string(),
            DatumKind::Rational(n, d) => format!("{n}/{d}"),
            DatumKind::Float(f) => {
                if f.is_nan() {
                    "+nan.0".to_string()
                } else if f.is_infinite() {
                    if f.is_sign_positive() {
                        "+inf.0".to_string()
                    } else {
                        "-inf.0".to_string()
                    }
                } else {
                    let s = f.to_string();
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        format!("{s}.0")
                    } else {
                        s
                    }
                }
            }
            DatumKind::Char(c) => match c {
                ' ' => "#\\space".to_string(),
                '\n' => "#\\newline".to_string(),
                '\t' => "#\\tab".to_string(),
                '\r' => "#\\return".to_string(),
                _ => format!("#\\{c}"),
            },
            DatumKind::String(s) => {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        _ => out.push(c),
                    }
                }
                out.push('"');
                out
            }
            DatumKind::Symbol(s) => s.mangled_name(),
            DatumKind::Keyword(k) => format!("#:{k}"),
            DatumKind::List(items) => {
                let parts: Vec<String> = items.iter().map(Self::format_sexp).collect();
                format!("({})", parts.join(" "))
            }
            DatumKind::DottedList(head, tail) => {
                let parts: Vec<String> = head.iter().map(Self::format_sexp).collect();
                format!("({} . {})", parts.join(" "), tail.format_sexp())
            }
            DatumKind::Vector(items) => {
                let parts: Vec<String> = items.iter().map(Self::format_sexp).collect();
                format!("#({})", parts.join(" "))
            }
            DatumKind::Bytevector(bytes) => {
                let parts: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
                format!("#u8({})", parts.join(" "))
            }
        }
    }
}
