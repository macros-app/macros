//! Bundled assets (icons), embedded at compile time and served to GPUI's SVG
//! renderer. `window.paint_svg` resolves a path like `"icons/folder.svg"`
//! through this source. Icons are Lucide (ISC License, with portions from
//! Feather under MIT) — single-stroke, so they render monochrome and tint with
//! whatever color the element passes.

use std::borrow::Cow;
use std::io::Read;

use flate2::read::GzDecoder;
use gpui::{AssetSource, Result, SharedString};
use include_dir::{Dir, include_dir};

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets");

pub struct Assets;

/// Load the bundled fonts directly from [`ASSETS`] so each font file is
/// embedded in the binary only once (avoiding a second copy via `include_bytes!`).
///
/// Ships:
/// - `Lilex-Regular.ttf`: default monospace editor typeface (SIL OFL 1.1).
/// - `MacrosPlot-Regular.ttf`: text-chart glyphs at Lilex's exact cell width (MIT).
/// - `SymbolsNerdFontMono-Regular.ttf.gz`: Nerd Fonts v3 symbols-only monospace
///   fallback for terminal prompts, icons, and PUA glyphs, stored gzipped to
///   keep the binary compact and decompressed once at startup.
pub fn bundled_fonts() -> Vec<Cow<'static, [u8]>> {
    let lilex = ASSETS
        .get_file("fonts/Lilex-Regular.ttf")
        .expect("bundled Lilex-Regular.ttf missing")
        .contents();
    let plot = ASSETS
        .get_file("fonts/MacrosPlot-Regular.ttf")
        .expect("bundled MacrosPlot-Regular.ttf missing")
        .contents();
    let nerd_gz = ASSETS
        .get_file("fonts/SymbolsNerdFontMono-Regular.ttf.gz")
        .expect("bundled SymbolsNerdFontMono-Regular.ttf.gz missing")
        .contents();

    let mut nerd_ttf = Vec::with_capacity(nerd_gz.len() * 2);
    GzDecoder::new(nerd_gz)
        .read_to_end(&mut nerd_ttf)
        .expect("bundled SymbolsNerdFontMono-Regular.ttf.gz should decompress");

    vec![
        Cow::Borrowed(lilex),
        Cow::Borrowed(plot),
        Cow::Owned(nerd_ttf),
    ]
}

fn collect_files(dir: &include_dir::Dir<'static>, out: &mut Vec<SharedString>) {
    for file in dir.files() {
        let path = file.path().to_string_lossy().replace('\\', "/");
        out.push(SharedString::from(path));
    }
    for sub in dir.dirs() {
        collect_files(sub, out);
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS.get_file(path).map(|f| Cow::Borrowed(f.contents())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let dir = if path.is_empty() {
            Some(&ASSETS)
        } else {
            ASSETS.get_dir(path)
        };
        let mut out = Vec::new();
        if let Some(dir) = dir {
            collect_files(dir, &mut out);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_registry_registers_nested_icons() {
        // gpui-ce's `AssetRegistry::from(AssetSource)` discovers every asset via
        // `list("")`; nested icons like `icons/chevron-down.svg` must show up.
        let registry = gpui::AssetRegistry::from(Assets);
        assert!(registry.load("icons/chevron-down.svg").is_some());
        assert!(registry.load("icons/folder.svg").is_some());
        assert!(registry.load("icons/split-right.svg").is_some());
        assert!(registry.load("icons/split-down.svg").is_some());
        assert!(registry.load("icons/grid.svg").is_some());
        assert!(registry.load("icons/maximize-2.svg").is_some());
        assert!(registry.load("icons/minimize-2.svg").is_some());
        assert!(registry.load("icons/x.svg").is_some());
        assert!(registry.load("icons/download.svg").is_some());
        assert!(registry.load("icons/rotate-cw.svg").is_some());
        assert!(registry.load("icons/laptop.svg").is_some());
        assert!(registry.load("icons/layers.svg").is_some());
        assert!(registry.load("icons/globe.svg").is_some());
        assert!(registry.load("icons/network.svg").is_some());
        assert!(registry.load("icons/search.svg").is_some());
        assert!(registry.load("icons/plus.svg").is_some());
        assert!(registry.load("icons/zap-off.svg").is_some());
        assert!(registry.load("icons/move.svg").is_some());
        assert!(registry.load("icons/git-branch.svg").is_some());
        assert!(registry.load("icons/lock.svg").is_some());
        assert!(registry.load("icons/menu.svg").is_some());
        assert!(registry.load("icons/win-minimize.svg").is_some());
        assert!(registry.load("icons/win-maximize.svg").is_some());
        assert!(registry.load("icons/win-restore.svg").is_some());
        assert!(registry.load("icons/win-close.svg").is_some());
        assert!(registry.load("icons/tabs/antigravity.png").is_some());
        assert!(registry.load("icons/tabs/claude.png").is_some());
        assert!(registry.load("icons/tabs/cursor.png").is_some());
        assert!(registry.load("icons/tabs/codex.png").is_some());
        assert!(registry.load("icons/tabs/macros.png").is_some());
        assert!(registry.load("icons/tabs/macros-light.png").is_some());
        assert!(registry.load("icons/tabs/prose.png").is_some());
        assert!(registry.load("icons/tabs/shell.png").is_some());
        assert!(registry.load("icons/tabs/docker.png").is_some());
        assert!(registry.load("icons/tabs/yaml.png").is_some());
        assert!(registry.load("icons/tabs/toml.png").is_some());
        assert!(registry.load("icons/tabs/swift.png").is_some());
        assert!(registry.load("icons/tabs/csharp.png").is_some());
        assert!(registry.load("icons/tabs/kotlin.png").is_some());
        assert!(registry.load("icons/tabs/php.png").is_some());
        assert!(registry.load("icons/tabs/nix.png").is_some());
        assert!(registry.load("icons/tabs/elixir.png").is_some());
        assert!(registry.load("icons/tabs/haskell.png").is_some());
        assert!(registry.load("icons/tabs/ocaml.png").is_some());
        assert!(registry.load("icons/tabs/r.png").is_some());
        assert!(registry.load("icons/tabs/scala.png").is_some());
    }

    #[test]
    fn bundled_fonts_include_valid_lilex_plot_and_nerd_symbols() {
        let fonts = bundled_fonts();
        assert_eq!(fonts.len(), 3);
        for (idx, bytes) in fonts.iter().enumerate() {
            assert!(
                bytes.len() > 1024,
                "bundled font #{idx} unexpectedly small ({} bytes)",
                bytes.len()
            );
            // TrueType sfnt header (`\0\x01\0\0`) or OpenType CFF (`OTTO`).
            let sig = &bytes[..4];
            assert!(
                sig == b"\x00\x01\x00\x00" || sig == b"OTTO",
                "bundled font #{idx} had invalid sfnt header {sig:?}"
            );
        }
        // Decompressed SymbolsNerdFontMono-Regular.ttf is ~2.5 MB.
        assert!(fonts[2].len() > 1_000_000);
    }
}
