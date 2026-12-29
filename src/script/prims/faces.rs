//! Face and theme primitives: colors, fonts, underline / bold / wavy, and
//! theme loading.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    reg.section(Section::Faces);
    {
        // `(theme-names)` → every bundled theme name (the stem of each
        // scheme/themes/*.scm). The `load-theme` wrapper in core.scm reads this to
        // complete theme names — in the M-x prompt and the in-buffer argument CAPF.
        reg.register_fn("theme-names", || -> Vec<String> {
            crate::runtime::theme_names()
        });
    }
    register_binary(reg, queue, "set-face", EditorCommand::SetFace);
    // `(set-face-background name color)` — the background painted behind
    // overlay text using `name` (plot heatmaps' `plot-heat-N-bg`).
    register_binary(
        reg,
        queue,
        "set-face-background",
        EditorCommand::SetFaceBackground,
    );
    // `(set-face-font name family)` — the font family for text under `name`
    // (an installed or bundled family, e.g. "Macros Plot").
    register_binary(reg, queue, "set-face-font", EditorCommand::SetFaceFont);
    register_binary(
        reg,
        queue,
        "set-face-underline",
        EditorCommand::SetFaceUnderline,
    );
    register_binary(reg, queue, "set-face-bold", EditorCommand::SetFaceBold);
    register_binary(reg, queue, "set-face-wavy", EditorCommand::SetFaceWavy);
    {
        // `(theme-set-plot-shared-faces)` — install the theme-invariant viridis
        // heatmap ramp (`plot-heat-0..7` + `-bg` + `-cell` with contrast fg) and
        // bind the bundled "Macros Plot" font onto every chart glyph face.
        let q = queue.clone();
        reg.register_fn("theme-set-plot-shared-faces", move || {
            const RAMP: &[(&str, &str, &str)] = &[
                ("plot-heat-0", "#440154", "#f0f0f0"),
                ("plot-heat-1", "#46327e", "#f0f0f0"),
                ("plot-heat-2", "#365c8d", "#f0f0f0"),
                ("plot-heat-3", "#277f8e", "#f0f0f0"),
                ("plot-heat-4", "#1fa187", "#141414"),
                ("plot-heat-5", "#4ac16d", "#141414"),
                ("plot-heat-6", "#a0da39", "#141414"),
                ("plot-heat-7", "#fde725", "#141414"),
            ];
            for &(name, color, cell_fg) in RAMP {
                q.push(EditorCommand::SetFace(name.into(), color.into()));
                q.push(EditorCommand::SetFaceBackground(
                    format!("{name}-bg"),
                    color.into(),
                ));
                let cell = format!("{name}-cell");
                q.push(EditorCommand::SetFace(cell.clone(), cell_fg.into()));
                q.push(EditorCommand::SetFaceBackground(cell, color.into()));
            }
            for name in [
                "plot-series-0",
                "plot-series-1",
                "plot-series-2",
                "plot-series-3",
                "plot-series-4",
                "plot-series-5",
                "plot-ok",
                "plot-warn",
                "plot-error",
                "plot-shade",
                "plot-heat-0",
                "plot-heat-1",
                "plot-heat-2",
                "plot-heat-3",
                "plot-heat-4",
                "plot-heat-5",
                "plot-heat-6",
                "plot-heat-7",
            ] {
                q.push(EditorCommand::SetFaceFont(
                    name.into(),
                    "Macros Plot".into(),
                ));
            }
        });
    }
    {
        // `load-theme-impl` accepts a string or a symbol — `(load-theme "x")` and
        // `(load-theme 'x)` both reach here via the core.scm wrapper. Any other
        // value is stringified, so a bad arg echoes "No theme named …" rather than
        // failing to type-check. The wrapper adds the no-arg interactive prompt.
        register_unary(reg, queue, "load-theme-impl", |Name(name)| {
            EditorCommand::LoadTheme(name)
        });
    }
}
