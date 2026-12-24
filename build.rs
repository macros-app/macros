//! Build script for the `macros` desktop binary.
//!
//! Windows-only: embed the application icon and version metadata into
//! `macros.exe` via a compiled resource (`.res`), so the installed Start-menu /
//! taskbar shortcut shows a real icon. The WiX installer (`wix/main.wxs`) sets
//! NO `Shortcut/@Icon` on purpose — it lets the shell resolve the icon from the
//! exe, whose path is stable across upgrades. `winresource` is gated to
//! `cfg(windows)` build-dependencies in `Cargo.toml`, so non-Windows builds do
//! nothing here.
//!
//! Vendored tree-sitter C grammars (Mermaid, Racket) are compiled by
//! `crates/highlights/build.rs`.

fn main() {
    #[cfg(windows)]
    {
        // Only re-run when the icon changes.
        println!("cargo:rerun-if-changed=assets/brand/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/brand/icon.ico");
        // Best-effort: a missing toolchain/icon must not hard-fail the build of
        // the editor itself. CI ships the .ico (scripts/build_icons.sh), so in
        // a release build this always succeeds.
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource: failed to embed icon: {e}");
        }
    }
}
