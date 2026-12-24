//! Build script for `highlights`:
//!
//! 1. Bake `BUILD_TARGET` into the crate so Windows runtime grammar compilation
//!    (`grammar.rs`) can locate the host C/C++ toolchain via `cc`.
//! 2. Compile the vendored tree-sitter C parsers under `grammars/` (Mermaid and
//!    Racket) into static libraries linked directly into the crate.

fn main() {
    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=BUILD_TARGET={target}");
    }

    // Mermaid: parser only. Racket: parser + external scanner.
    compile_grammar(
        "tree-sitter-mermaid",
        "grammars/tree-sitter-mermaid/src",
        false,
    );
    compile_grammar(
        "tree-sitter-racket",
        "grammars/tree-sitter-racket/src",
        true,
    );
}

/// Compile a vendored grammar's C sources into a static library: `parser.c`
/// (always) plus `scanner.c` when `has_scanner`, alongside its bundled
/// `tree_sitter` headers.
fn compile_grammar(name: &str, dir: &str, has_scanner: bool) {
    let mut build = cc::Build::new();
    build.include(dir).file(format!("{dir}/parser.c"));
    println!("cargo:rerun-if-changed={dir}/parser.c");
    if has_scanner {
        build.file(format!("{dir}/scanner.c"));
        println!("cargo:rerun-if-changed={dir}/scanner.c");
    }
    build
        // tree-sitter's generated parser.c trips these on -Wall; they're benign.
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-unused-but-set-variable")
        .warnings(false)
        .compile(name);
}
