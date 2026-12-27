use std::fmt;

use super::source_location::SourceSpan;

/// A single frame in a Scheme stack trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrameInfo {
    pub function_name: String,
    pub span: Option<SourceSpan>,
}

impl StackFrameInfo {
    pub fn new(function_name: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self {
            function_name: function_name.into(),
            span,
        }
    }
}

impl fmt::Display for StackFrameInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(span) = &self.span
            && span.is_valid()
        {
            return write!(f, "  at {} ({})", self.function_name, span);
        }
        write!(f, "  at {}", self.function_name)
    }
}

/// Structured error type surfaced by the lexer, parser, macro expander, compiler, VM, and FFI.
#[derive(Debug, Clone)]
pub enum SchemeError {
    LexError {
        message: String,
        span: Box<SourceSpan>,
    },
    ParseError {
        message: String,
        span: Box<SourceSpan>,
    },
    MacroError {
        message: String,
        span: Box<SourceSpan>,
    },
    CompileError {
        message: String,
        span: Box<SourceSpan>,
    },
    RuntimeError {
        message: String,
        span: Option<Box<SourceSpan>>,
        stack_trace: Vec<StackFrameInfo>,
    },
    TypeError {
        expected: String,
        actual: String,
        context: Option<String>,
        span: Option<Box<SourceSpan>>,
        stack_trace: Vec<StackFrameInfo>,
    },
    ArityError {
        name: String,
        expected: String,
        actual: usize,
        span: Option<Box<SourceSpan>>,
        stack_trace: Vec<StackFrameInfo>,
    },
    UnboundVariable {
        name: String,
        span: Option<Box<SourceSpan>>,
        stack_trace: Vec<StackFrameInfo>,
    },
    FuelExhausted {
        limit: usize,
    },
    Cancelled,
    MemoryLimitExceeded {
        limit_bytes: usize,
        requested_bytes: usize,
    },
    StackOverflow {
        max_depth: usize,
    },
    CapabilityDenied {
        capability: String,
        operation: String,
    },
    ModuleError {
        message: String,
    },
    RaisedValue {
        description: String,
        stack_trace: Vec<StackFrameInfo>,
    },
    FfiError {
        message: String,
    },
}

impl SchemeError {
    pub fn lex(message: impl Into<String>, span: SourceSpan) -> Self {
        Self::LexError {
            message: message.into(),
            span: Box::new(span),
        }
    }

    pub fn parse(message: impl Into<String>, span: SourceSpan) -> Self {
        Self::ParseError {
            message: message.into(),
            span: Box::new(span),
        }
    }

    pub fn macro_err(message: impl Into<String>, span: SourceSpan) -> Self {
        Self::MacroError {
            message: message.into(),
            span: Box::new(span),
        }
    }

    pub fn compile(message: impl Into<String>, span: SourceSpan) -> Self {
        Self::CompileError {
            message: message.into(),
            span: Box::new(span),
        }
    }

    pub fn runtime(message: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self::RuntimeError {
            message: message.into(),
            span: span.map(Box::new),
            stack_trace: Vec::new(),
        }
    }

    pub fn type_err(
        expected: impl Into<String>,
        actual: impl Into<String>,
        context: Option<impl Into<String>>,
        span: Option<SourceSpan>,
    ) -> Self {
        Self::TypeError {
            expected: expected.into(),
            actual: actual.into(),
            context: context.map(Into::into),
            span: span.map(Box::new),
            stack_trace: Vec::new(),
        }
    }

    pub fn arity(
        name: impl Into<String>,
        expected: impl Into<String>,
        actual: usize,
        span: Option<SourceSpan>,
    ) -> Self {
        Self::ArityError {
            name: name.into(),
            expected: expected.into(),
            actual,
            span: span.map(Box::new),
            stack_trace: Vec::new(),
        }
    }

    pub fn unbound(name: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self::UnboundVariable {
            name: name.into(),
            span: span.map(Box::new),
            stack_trace: Vec::new(),
        }
    }

    pub fn capability_denied(capability: impl Into<String>, operation: impl Into<String>) -> Self {
        Self::CapabilityDenied {
            capability: capability.into(),
            operation: operation.into(),
        }
    }

    pub fn module_err(message: impl Into<String>) -> Self {
        Self::ModuleError {
            message: message.into(),
        }
    }

    pub fn ffi(message: impl Into<String>) -> Self {
        Self::FfiError {
            message: message.into(),
        }
    }

    /// Primary source span where this error originated, if known.
    pub fn span(&self) -> Option<&SourceSpan> {
        match self {
            Self::LexError { span, .. }
            | Self::ParseError { span, .. }
            | Self::MacroError { span, .. }
            | Self::CompileError { span, .. } => span.is_valid().then_some(span.as_ref()),
            Self::RuntimeError { span, .. }
            | Self::TypeError { span, .. }
            | Self::ArityError { span, .. }
            | Self::UnboundVariable { span, .. } => span.as_deref().filter(|s| s.is_valid()),
            Self::RaisedValue { stack_trace, .. } => stack_trace
                .first()
                .and_then(|f| f.span.as_ref())
                .filter(|s| s.is_valid()),
            _ => None,
        }
    }

    /// Scheme call-stack trace captured at the point of failure (innermost frame first).
    pub fn stack_trace(&self) -> &[StackFrameInfo] {
        match self {
            Self::RuntimeError { stack_trace, .. }
            | Self::TypeError { stack_trace, .. }
            | Self::ArityError { stack_trace, .. }
            | Self::UnboundVariable { stack_trace, .. }
            | Self::RaisedValue { stack_trace, .. } => stack_trace,
            _ => &[],
        }
    }

    /// Attaches a stack trace if this error variant supports one and doesn't already have one.
    pub fn with_stack_trace(mut self, trace: Vec<StackFrameInfo>) -> Self {
        if trace.is_empty() || !self.stack_trace().is_empty() {
            return self;
        }
        match &mut self {
            Self::RuntimeError { stack_trace, .. }
            | Self::TypeError { stack_trace, .. }
            | Self::ArityError { stack_trace, .. }
            | Self::UnboundVariable { stack_trace, .. }
            | Self::RaisedValue { stack_trace, .. } => {
                *stack_trace = trace;
            }
            _ => {}
        }
        self
    }

    /// Single-line headline summary (without source snippet or stack trace).
    pub fn headline(&self) -> String {
        match self {
            Self::LexError { message, .. } => format!("Lex error: {message}"),
            Self::ParseError { message, .. } => format!("Parse error: {message}"),
            Self::MacroError { message, .. } => format!("Macro expansion error: {message}"),
            Self::CompileError { message, .. } => format!("Compile error: {message}"),
            Self::RuntimeError { message, .. } => format!("Runtime error: {message}"),
            Self::TypeError {
                expected,
                actual,
                context,
                ..
            } => {
                if let Some(ctx) = context {
                    format!("Type error in {ctx}: expected {expected}, got {actual}")
                } else {
                    format!("Type error: expected {expected}, got {actual}")
                }
            }
            Self::ArityError {
                name,
                expected,
                actual,
                ..
            } => format!("Arity error in {name}: expected {expected} argument(s), got {actual}"),
            Self::UnboundVariable { name, .. } => format!("Unbound variable '{name}'"),
            Self::FuelExhausted { limit } => {
                format!("Execution limit exceeded: exhausted {limit} VM instructions")
            }
            Self::Cancelled => "Execution cancelled".to_string(),
            Self::MemoryLimitExceeded {
                limit_bytes,
                requested_bytes,
            } => format!(
                "Memory limit exceeded: limit is {limit_bytes} bytes, requested {requested_bytes} bytes"
            ),
            Self::StackOverflow { max_depth } => {
                format!("Call stack overflow: exceeded maximum depth of {max_depth}")
            }
            Self::CapabilityDenied {
                capability,
                operation,
            } => format!(
                "Sandbox capability denied: '{operation}' requires '{capability}' capability"
            ),
            Self::ModuleError { message } => format!("Module error: {message}"),
            Self::RaisedValue { description, .. } => {
                format!("Uncaught Scheme exception: {description}")
            }
            Self::FfiError { message } => format!("FFI error: {message}"),
        }
    }

    /// Renders a Rust/Steel-style multi-line diagnostic including offending source line,
    /// caret underline (`^^^`), and numbered Scheme call-stack backtrace.
    pub fn render_diagnostic<'a, F>(
        &self,
        source_lookup: F,
        fallback_stack_trace: &[StackFrameInfo],
    ) -> String
    where
        F: Fn(&str) -> Option<&'a str>,
    {
        let mut lines = Vec::new();
        lines.push(format!("error: {}", self.headline()));

        if let Some(active_span) = self.span() {
            lines.push(format!("  --> {active_span}"));
            if let Some(source_text) = source_lookup(&active_span.source_name) {
                let source_lines: Vec<&str> = source_text.split('\n').collect();
                let line_idx = active_span.start.line.saturating_sub(1) as usize;
                if line_idx < source_lines.len() {
                    let line_num_str = active_span.start.line.to_string();
                    let gutter = " ".repeat(line_num_str.len());
                    let code_line = source_lines[line_idx].trim_end_matches('\r');
                    let start_col = (active_span.start.column as usize).max(1);
                    let caret_width = if active_span.end.line == active_span.start.line
                        && active_span.end.column > active_span.start.column
                    {
                        (active_span.end.column - active_span.start.column) as usize
                    } else {
                        1
                    };
                    let pad = " ".repeat(start_col.saturating_sub(1));
                    let code_chars = code_line.chars().count();
                    let max_width = code_chars
                        .saturating_sub(start_col.saturating_sub(1))
                        .max(1);
                    let carets = "^".repeat(caret_width.min(max_width).max(1));
                    lines.push(format!(" {gutter} |"));
                    lines.push(format!(" {line_num_str} | {code_line}"));
                    lines.push(format!(" {gutter} | {pad}{carets}"));
                }
            }
        }

        let trace = if self.stack_trace().is_empty() {
            fallback_stack_trace
        } else {
            self.stack_trace()
        };
        if !trace.is_empty() {
            lines.push("stack backtrace:".to_string());
            for (idx, frame) in trace.iter().enumerate() {
                if let Some(fspan) = &frame.span
                    && fspan.is_valid()
                {
                    lines.push(format!("  {idx}: {} ({fspan})", frame.function_name));
                } else {
                    lines.push(format!("  {idx}: {}", frame.function_name));
                }
            }
        }

        lines.join("\n")
    }
}

impl fmt::Display for SchemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LexError { message, span } => write!(f, "Lex error at {span}: {message}"),
            Self::ParseError { message, span } => write!(f, "Parse error at {span}: {message}"),
            Self::MacroError { message, span } => {
                write!(f, "Macro expansion error at {span}: {message}")
            }
            Self::CompileError { message, span } => write!(f, "Compile error at {span}: {message}"),
            Self::RuntimeError {
                message,
                span,
                stack_trace,
            } => {
                write!(f, "Runtime error")?;
                if let Some(s) = span
                    && s.is_valid()
                {
                    write!(f, " at {s}")?;
                }
                write!(f, ": {message}")?;
                for frame in stack_trace {
                    write!(f, "\n{frame}")?;
                }
                Ok(())
            }
            Self::TypeError {
                expected,
                actual,
                context,
                span,
                stack_trace,
            } => {
                write!(f, "Type error")?;
                if let Some(ctx) = context {
                    write!(f, " in {ctx}")?;
                }
                if let Some(s) = span
                    && s.is_valid()
                {
                    write!(f, " at {s}")?;
                }
                write!(f, ": expected {expected}, got {actual}")?;
                for frame in stack_trace {
                    write!(f, "\n{frame}")?;
                }
                Ok(())
            }
            Self::ArityError {
                name,
                expected,
                actual,
                span,
                stack_trace,
            } => {
                write!(f, "Arity error in {name}")?;
                if let Some(s) = span
                    && s.is_valid()
                {
                    write!(f, " at {s}")?;
                }
                write!(f, ": expected {expected} argument(s), got {actual}")?;
                for frame in stack_trace {
                    write!(f, "\n{frame}")?;
                }
                Ok(())
            }
            Self::UnboundVariable {
                name,
                span,
                stack_trace,
            } => {
                if let Some(s) = span
                    && s.is_valid()
                {
                    write!(f, "Unbound variable '{name}' at {s}")?;
                } else {
                    write!(f, "Unbound variable '{name}'")?;
                }
                for frame in stack_trace {
                    write!(f, "\n{frame}")?;
                }
                Ok(())
            }
            Self::RaisedValue {
                description,
                stack_trace,
            } => {
                write!(f, "Uncaught Scheme exception: {description}")?;
                for frame in stack_trace {
                    write!(f, "\n{frame}")?;
                }
                Ok(())
            }
            _ => write!(f, "{}", self.headline()),
        }
    }
}

impl std::error::Error for SchemeError {}

impl From<String> for SchemeError {
    fn from(message: String) -> Self {
        Self::FfiError { message }
    }
}

impl From<&str> for SchemeError {
    fn from(message: &str) -> Self {
        Self::FfiError {
            message: message.to_string(),
        }
    }
}

pub type SchemeResult<T> = Result<T, SchemeError>;
