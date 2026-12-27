# macros-scheme

**macros-scheme** is a modern, full-featured, embeddable **R7RS Scheme** implementation written in pure Rust with **zero external dependencies**, designed for ergonomic embedding in the **Macros** editor.

## Highlights

- **NaN-Boxed 64-Bit `Value` + Tracing Mark-and-Sweep GC**:
  - Unboxed IEEE-754 `f64`s, 48-bit signed fixnums, Unicode scalars, interned symbols, and O(1) heap-kind tags without pointer dereferencing.
  - Unboxed flat `Pair` (16-byte) and `Box` (8-byte) pools with 1-bit `u64` bitset sweeping (64 cells/word).
- **Full R7RS Exact Numeric Tower**:
  - Automatic promotion/demotion between 48-bit fixnums, arbitrary-precision `BigInt` (Knuth Algorithm D division, `gcd`, `lcm`, `exact-integer-sqrt`), canonical reduced exact `Rational` (`1/3`, `-5/7`, `numerator`/`denominator`, `inexact->exact`), and IEEE-754 `f64`.
- **Bytecode VM + 3-Tier Pure-Rust ARM64 & x86-64 JIT + OSR**:
  - Compact 32-bit fixed-width bytecode ISA, proper tail-call optimization (TCO), assignment-converted lexical closures, and flat O(1) global slots.
  - Pure-Rust AArch64 (`MAP_JIT` on Apple Silicon / `mprotect` on Linux) and x86-64 baseline JIT (zero C/LLVM dependencies) with:
    1. **Fixnum Tier**: unboxed `i64` loops & recursion with exact overflow deoptimization to `BigInt`.
    2. **Float64 Tier**: unboxed scalar FP (`D0–D19` / `XMM0–XMM15`) loops & recursion.
    3. **Guarded Value Tier**: NaN-boxed 64-bit `Value` loops with inline type guards, direct `car`/`cdr`/`null?`/`pair?` loads from `Heap::pair_cells`, and sound deoptimization.
    4. **On-Stack Replacement (OSR)**: promotes single-call hot `let loop`s into native machine code mid-execution, with automatic GC reclamation of dead JIT buffers.
- **Modern Scheme Ergonomics & UTF-8 Native Syntax**:
  - Full UTF-8 identifiers (`λ`, Greek, CJK, emoji), Unicode character literals & predicates, hex escapes (`\x...;`), and UTF-8 string/bytevector conversions.
  - Hygienic `syntax-rules` macros (`define-syntax`, `let-syntax`, `letrec-syntax`, ellipses, literals).
  - Multiple return values (`values`, `call-with-values`, `let-values`, `let*-values`, `define-values`, multi-value `call/cc`).
  - Structs (`struct` with `#:transparent`, `#:mutable`) & R7RS `define-record-type`.
  - Pattern matching (`match` with literals, lists, pairs, vectors, structs, predicates, `and`/`or`, and `#:when` guards).
  - Composable lazy **transducers** (`mapping`, `filtering`, `taking`, `dropping`, `flat-mapping`, `transduce`, `into-list`, `into-vector`, `into-sum`, `into-count`).
  - First-class **continuations** (`call/cc`, `dynamic-wind`), composable **delimited continuations** (`reset` / `shift`), dynamic parameters (`make-parameter`, `parameterize`), and R7RS structured exceptions (`guard`, `raise`, `raise-continuable`, `with-exception-handler`).
  - Lexically isolated **modules** (`provide`, `require`, `only-in`, `prefix-in`, relative paths, cycle detection, R7RS `define-library`, plus in-memory virtual modules).
- **Batteries-Included Standard Library (Zero External Dependencies)**:
  - **Streaming Ports & I/O**: textual & binary file, string, and bytevector ports.
  - **Pure-Rust Cryptography**: `sha256`/`384`/`512`, `hmac-sha256`, `aes-gcm` & `chacha20` AEAD, `ed25519` keygen/sign/verify, OS CSPRNG (`crypto-random-bytes`), Base64/Base64URL/Hex, `constant-time-equal?`.
  - **HTTP/1.1 & JSON**: `http-get`, `http-post`, `http-request`, pluggable `HttpTransport` (for TLS or mock servers), `json-parse`, `json-stringify`, `url-encode`/`url-decode` — strictly gated by `NetworkPolicy` (host wildcards, scheme allowlist, redirect SSRF validation, max response size, timeout).
  - **Unicode Regex & Date/Time**: `regex-match?`, `regex-find`, `regex-find-all`, `regex-replace`, `regex-replace-all`, `regex-split`, `current-second`, `current-jiffy`, `jiffies-per-second`, `date-now-iso8601`, `date-format-iso8601`, `date-parse-iso8601`, `date-components`.
- **Ergonomic Rust Embedding (`Send`), Cooperative `AsyncEngine`, Modular Features & Diagnostics**:
  - `Engine` and `AsyncEngine` are `Send`, with typed `register_fn` (0..=12 args + zero-copy `&str` support, infallible or `Result` return), `FromSchemeVal`/`IntoSchemeVal`, custom `UserData` types + `register_method`, GC-rooted `SchemeFunction` handles, and zero-`SchemeValue` typed callbacks (`call_fn_0`..`call_fn_3`).
  - `AsyncEngine` (zero-dependency `std::future::Future`) with **true cooperative VM suspension** across `.await` points and cooperative time-slicing (`set_yield_interval`), plus lock-free `CancellationToken` (`C-g`) polled in both the VM loop and JIT back-edges.
  - Modular Cargo feature flags (`jit`, `async`, `ports`, `json`, `regex`, `crypto`, `network`, `repl` — all enabled by default; use `default-features = false` for a minimal core embed).
  - Declarative JSON sandbox (`SandboxConfig`) enforcing instruction fuel, GC heap caps, call depth, capabilities, canonicalized filesystem prefixes, env allowlists, module policies, and network policies.
  - Rich Rust-style multi-line error diagnostics with source snippets, caret underlines (`^^^`), and Scheme stack backtraces (`engine.format_error(&err)`).

## Quick Start

```rust
use macros_scheme::Engine;

let mut engine = Engine::new();

// Register a typed Rust function (0..=8 args, infallible or Result)
engine.register_fn("greet", |name: String, times: usize| {
    vec![format!("Hello, {name}!"); times].join(" ")
});

let greeting: String = engine.eval_as(r#"(greet "Macros" 2)"#).unwrap();
assert_eq!(greeting, "Hello, Macros! Hello, Macros!");

// Composable transducers
let sum: i64 = engine.eval_as(r#"
(into-sum (range 1 100)
          (composing (filtering even?)
                     (mapping (λ (x) (* x x)))
                     (taking 5)))
"#).unwrap();
assert_eq!(sum, 220);

// Exact numeric tower
let ratio = engine.eval("(+ 1/3 1/6)").unwrap();
assert_eq!(ratio.to_string(), "1/2");
```

## Interactive REPL & CLI

```bash
# Start interactive REPL
cargo run --bin macros-scheme-repl

# Evaluate inline expression or file under a JSON sandbox policy
cargo run --bin macros-scheme-repl -- -e '(+ 1/3 1/6)'
cargo run --bin macros-scheme-repl -- --sandbox policy.json script.scm
```

## Testing

```bash
cargo test
```

## Fuzz Testing

Coverage-guided `cargo-fuzz` (libFuzzer + ASan) targets live in `crates/scheme/fuzz/`:

- `lexer_parser` — tokenizer and S-expression parser on arbitrary UTF-8
- `macro_expander` — hygienic `syntax-rules` expansion and compile checking (raw + structured)
- `eval_sandbox` — full sandboxed interpreter, GC, stdlib, and error diagnostics
- `eval_jit` — structured differential fuzzing (interpreter vs. JIT) plus arbitrary sandboxed JIT eval
- `json_roundtrip` — RFC 8259 JSON parser/serializer round-trip and `SandboxConfig::from_json`
- `regex_engine` — regex compiler, matcher, replace, and split

### Prerequisites

```bash
rustup toolchain install nightly
cargo install cargo-fuzz
```

### Running

```bash
# Run a single target directly with cargo-fuzz for 60 seconds
cd crates/scheme
cargo +nightly fuzz run eval_sandbox -- -max_total_time=60

# Or use the repo helper script from the repository root
./scripts/fuzz-scheme.sh 600               # split 600s across all targets
./scripts/fuzz-scheme.sh eval_jit 120      # fuzz one target for 120s
./scripts/fuzz-scheme.sh list              # list targets
```
