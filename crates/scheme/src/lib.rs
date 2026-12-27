//! **macros-scheme** — A full-featured, embeddable R7RS + Steel-inspired Scheme scripting language
//! written in pure Rust with zero external dependencies, designed for the Macros editor.
//!
//! # Highlights
//! - **NaN-Boxed 64-Bit `Value` + Tracing Mark-and-Sweep GC** (unboxed flat `Pair` & `Box` pools + bitset sweeping)
//! - **Full R7RS Exact Numeric Tower** (`i64` fixnums, arbitrary-precision `BigInt`, canonical exact `Rational`, IEEE-754 `f64`)
//! - **Bytecode VM + 3-Tier Pure-Rust ARM64 JIT + OSR** (Fixnum, Float64, and Guarded Value tiers on Apple Silicon)
//! - **Hygienic `syntax-rules` Macros, Pattern Matching (`match`), `struct`, `define-record-type`, Composable Transducers**
//! - **First-Class Continuations** (`call/cc`, `dynamic-wind`, delimited `reset`/`shift`), Multiple Values, Dynamic Parameters, Structured Exceptions (`guard`/`raise`)
//! - **Lexically Isolated Modules** (`provide`, `require`, `only-in`, `prefix-in`, `define-library`, virtual modules)
//! - **Batteries-Included Zero-Dependency Stdlib**: Streaming Ports & I/O, RFC 8259 JSON, Unicode Regex, Date/Time, Cryptography (SHA-2/HMAC/AES-GCM/ChaCha20-Poly1305/Ed25519), Sandboxed HTTP/1.1 + Pluggable `HttpTransport`
//! - **Ergonomic Rust FFI & Cooperative `AsyncEngine`**: Typed `register_fn` (0..=8 args), `UserData`, GC-rooted `SchemeFunction`, lock-free `CancellationToken` (`C-g`), Declarative JSON `SandboxConfig`, and Rust/Steel-style caret error diagnostics.

pub mod api;
pub mod bytecode;
pub mod frontend;
pub mod jit;
pub mod macros;
pub mod runtime;
pub mod stdlib;
pub mod value;

#[cfg(feature = "async")]
pub use api::AsyncEngine;
pub use api::{
    Engine, FromSchemeVal, IntoSchemeResult, IntoSchemeVal, RegisterFn, RegisterMethod,
    SchemeFunction, SchemeValue, SymbolInfo,
};
pub use frontend::{SchemeError, SchemeResult, SourcePosition, SourceSpan, StackFrameInfo};
pub use jit::{JITStatistics, JITTieringConfig};
pub use runtime::{
    CancellationToken, EnvironmentPolicy, FilesystemPolicy, ModulePolicy, NetworkPolicy,
    SandboxCapabilities, SandboxConfig,
};
#[cfg(feature = "network")]
pub use stdlib::network::{Http1Transport, HttpRequest, HttpResponse, HttpTransport};
pub use value::heap_objects::{UserData, UserDataBox};
pub use value::{BigInt, HeapStatistics, Rational};
