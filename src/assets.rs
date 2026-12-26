//! Bundled assets (icons), embedded at compile time and served to GPUI's SVG
//! renderer. `window.paint_svg` resolves a path like `"icons/folder.svg"`
//! through this source. Icons are Lucide (MIT) — single-stroke, so they render
//! monochrome and tint with whatever color the element passes.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};
use include_dir::{Dir, include_dir};

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets");

pub struct Assets;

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
        assert!(registry.load("icons/maximize-2.svg").is_some());
        assert!(registry.load("icons/x.svg").is_some());
        assert!(registry.load("icons/laptop.svg").is_some());
        assert!(registry.load("icons/globe.svg").is_some());
        assert!(registry.load("icons/search.svg").is_some());
        assert!(registry.load("icons/plus.svg").is_some());
        assert!(registry.load("icons/zap-off.svg").is_some());
        // Nested filetype & CLI icon sets must also be discovered recursively.
        assert!(registry.load("icons/filetypes/rust.svg").is_some());
        assert!(registry.load("icons/filetypes/python.svg").is_some());
        assert!(registry.load("icons/cli/claude.svg").is_some());
        assert!(registry.load("icons/cli/antigravity.svg").is_some());
        assert!(registry.load("icons/cli/codex.svg").is_some());
        assert!(registry.load("icons/cli/cursor.svg").is_some());
    }
}
