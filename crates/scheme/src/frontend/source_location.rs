use std::fmt;

/// A 1-based line/column and 0-based UTF-8 byte offset within a source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SourcePosition {
    pub line: u32,
    pub column: u32,
    pub offset: usize,
}

impl SourcePosition {
    pub const SYNTHETIC: Self = Self {
        line: 0,
        column: 0,
        offset: 0,
    };

    pub const fn new(line: u32, column: u32, offset: usize) -> Self {
        Self {
            line,
            column,
            offset,
        }
    }
}

/// A half-open source span with a source name (file path or `<eval>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    pub source_name: String,
    pub start: SourcePosition,
    pub end: SourcePosition,
}

impl SourceSpan {
    pub fn synthetic() -> Self {
        Self {
            source_name: String::from("<synthetic>"),
            start: SourcePosition::SYNTHETIC,
            end: SourcePosition::SYNTHETIC,
        }
    }

    pub fn new(source_name: impl Into<String>, start: SourcePosition, end: SourcePosition) -> Self {
        Self {
            source_name: source_name.into(),
            start,
            end,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.start.line > 0
    }
}

impl Default for SourceSpan {
    fn default() -> Self {
        Self::synthetic()
    }
}

impl fmt::Display for SourceSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}",
            self.source_name, self.start.line, self.start.column
        )
    }
}
