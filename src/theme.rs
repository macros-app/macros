use std::collections::HashMap;

use gpui::{ColorExt, Global, Hsla};

/// Hex `0xRRGGBB` → [`Hsla`], wrapping `gpui::rgb_to_hsla(gpui::rgb(hex))`.
pub fn rgb(hex: u32) -> Hsla {
    gpui::rgb_to_hsla(gpui::rgb(hex))
}

/// Hex `0xRRGGBBAA` → [`Hsla`], wrapping `gpui::rgb_to_hsla(gpui::rgba(hex))`.
pub fn rgba(hex: u32) -> Hsla {
    gpui::rgb_to_hsla(gpui::rgba(hex))
}

/// A color theme: a palette mapping face names to their display attributes.
///
/// "Faces" are the Emacs unit of styling — named display attributes that both
/// UI chrome (`background`, `cursor`, `region`, `mode-line-bg`, …) and syntax
/// tokens (`comment`, `string`, `keyword`, …) reference. Everything that draws
/// looks colors up by name, so swapping the palette restyles the whole editor.
///
/// The palette itself is defined in Scheme (`scheme/themes/*.scm`, applied via
/// `set-face`); this type only stores and looks up faces, with per-call
/// fallbacks for the brief bootstrap before the runtime loads. Held as a gpui
/// global (`cx.global::<Theme>()`), the same way Zed does theming.
#[derive(Default)]
pub struct Theme {
    faces: HashMap<String, Face>,
    /// Name of the most recently loaded bundled theme (e.g. `"macros-dark"`).
    active_name: Option<String>,
}

/// One face's attributes. Every attribute is independent: a face may have
/// only a background, or only bold, and each `set-face-*` primitive touches
/// just its own field. `load-theme` resets the faces themes own (see
/// `runtime::theme_face_names`); other faces keep their attributes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Face {
    /// Foreground color (`set-face`). Without one, `color()` falls back to the
    /// caller's default — so a bold-only face is "default foreground, bold".
    fg: Option<Hsla>,
    /// Background color (`set-face-background`), painted behind overlay text
    /// that uses the face; a face with ONLY a background leaves the text color
    /// it lands on unchanged (so it can layer under a foreground face).
    bg: Option<Hsla>,
    /// Font family (`set-face-font`): text under the face shapes with this
    /// family instead of the editor font — the plot faces use the bundled
    /// "Macros Plot" glyph font so chart columns stay on the editor's grid.
    font: Option<String>,
    bold: bool,
    /// `set-face-underline`.
    underline: bool,
    /// `set-face-wavy` (spellcheck squiggles). Kept apart from `underline`
    /// because the two toggle independently: wavy implies an underline, and
    /// turning wavy back off leaves a straight one if that was also set.
    wavy: bool,
}

/// How a face's text is underlined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline {
    Straight,
    /// A squiggle (spellcheck).
    Wavy,
}

impl Global for Theme {}

impl Theme {
    /// Record the active theme name when `load-theme` runs.
    pub fn set_active_name(&mut self, name: impl Into<String>) {
        self.active_name = Some(name.into());
    }

    /// The most recently loaded theme's name, if any.
    pub fn active_name(&self) -> Option<&str> {
        self.active_name.as_deref()
    }

    /// Drop every face whose name `owned` says belongs to a theme, keeping the
    /// rest (faces a module or the user's config set, e.g. `diff-added`).
    pub fn clear_faces(&mut self, owned: impl Fn(&str) -> bool) {
        self.faces.retain(|name, _| !owned(name));
    }

    fn face(&self, name: &str) -> Option<&Face> {
        self.faces.get(name)
    }

    fn face_mut(&mut self, name: impl Into<String>) -> &mut Face {
        self.faces.entry(name.into()).or_default()
    }

    /// Look up a face color, falling back when the face is undefined.
    pub fn color(&self, name: &str, fallback: Hsla) -> Hsla {
        self.face(name).and_then(|f| f.fg).unwrap_or(fallback)
    }

    pub fn background(&self) -> Hsla {
        self.color("background", rgb(0x1e1e1e))
    }

    pub fn foreground(&self) -> Hsla {
        self.color("foreground", rgb(0xd4d4d4))
    }

    /// Title-bar background (unfocused window chrome). Defaults to the window
    /// background so the custom title-bar strip blends into the frame; set the
    /// `title-bar-bg` face in a theme to give it its own color.
    pub fn title_bar_bg(&self) -> Hsla {
        self.color("title-bar-bg", self.background())
    }

    /// Title-bar and outer chrome background for the window's active (focused)
    /// vs. inactive (unfocused) state.
    ///
    /// `title-bar-bg` is the unfocused color; when the window is focused, the
    /// chrome darkens slightly (or uses an explicit `title-bar-active-bg` face
    /// if defined) so window focus reads across both the title bar and the
    /// outer border framing the buffers.
    pub fn title_bar_bg_for_active(&self, active: bool) -> Hsla {
        let unfocused = self.title_bar_bg();
        if !active {
            return unfocused;
        }
        let mut focused = unfocused;
        let delta = if unfocused.lightness < 0.5 {
            0.032
        } else {
            0.040
        };
        focused.lightness = (focused.lightness - delta).max(0.0);
        self.color("title-bar-active-bg", focused)
    }

    /// Title-bar text color. Defaults to the dimmed foreground.
    pub fn title_bar_fg(&self) -> Hsla {
        self.color("title-bar-fg", self.color("dim", self.foreground()))
    }

    /// Title-bar dropdown pill fill. Defaults to a subtle lightness step off
    /// `title-bar-bg` so third-party themes still get distinct pills.
    pub fn title_bar_pill_bg(&self) -> Hsla {
        let base = self.title_bar_bg();
        let mut fallback = base;
        fallback.lightness = if base.lightness < 0.5 {
            (base.lightness + 0.055).min(1.0)
        } else if base.lightness > 0.92 {
            (base.lightness - 0.05).max(0.0)
        } else {
            (base.lightness + 0.045).min(1.0)
        };
        self.color("title-bar-pill-bg", fallback)
    }

    /// Title-bar dropdown pill hairline border.
    pub fn title_bar_pill_border(&self) -> Hsla {
        let fallback = if self.title_bar_bg().lightness < 0.5 {
            gpui::white().opacity(0.20)
        } else {
            gpui::black().opacity(0.10)
        };
        self.color("title-bar-pill-border", fallback)
    }

    /// Accent color used to tint the active title-bar buffer tab (soft tinted
    /// glass fill + matching specular rim). Defaults to `minibuffer-prompt`
    /// (falling back to `keyword` and a dark/light blue) so custom themes
    /// harmonize automatically; themes can override it via
    /// `title-bar-tab-accent`.
    pub fn title_bar_tab_accent(&self) -> Hsla {
        let fallback = if self.title_bar_bg().lightness < 0.5 {
            rgb(0x87c3ff)
        } else {
            rgb(0x5c6370)
        };
        let prompt_or_keyword = self.color("keyword", fallback);
        self.color(
            "title-bar-tab-accent",
            self.color("minibuffer-prompt", prompt_or_keyword),
        )
    }

    /// Outer 1px groove around the inset buffer card.
    pub fn buffer_bevel_outer(&self) -> Hsla {
        let fallback = if self.title_bar_bg().lightness < 0.5 {
            gpui::black().opacity(0.45)
        } else {
            let mut c = self.color("dim", self.foreground());
            c.alpha *= 0.35;
            c
        };
        self.color("buffer-bevel-outer", fallback)
    }

    /// Inner 1px catchlight rim around the rounded buffer card.
    pub fn buffer_bevel_inner(&self) -> Hsla {
        let fallback = if self.title_bar_bg().lightness < 0.5 {
            let mut c = self.foreground();
            c.alpha *= 0.12;
            c
        } else {
            gpui::white().opacity(0.85)
        };
        self.color("buffer-bevel-inner", fallback)
    }

    /// Fill color for the pane split drop-zone preview shown while dragging a
    /// buffer title onto another pane. Defaults to a neutral foreground tint
    /// tuned for dark vs. light buffer surfaces so it harmonizes across themes;
    /// themes can override it via the `pane-drop-bg` face.
    pub fn pane_drop_bg(&self) -> Hsla {
        let dark = self.background().lightness < 0.5;
        let fallback = self.foreground().opacity(if dark { 0.12 } else { 0.08 });
        self.color("pane-drop-bg", fallback)
    }

    /// Border color for the pane split drop-zone preview. Defaults to a crisp
    /// foreground-derived edge tuned for dark vs. light buffer surfaces; themes
    /// can override it via the `pane-drop-border` face.
    pub fn pane_drop_border(&self) -> Hsla {
        let dark = self.background().lightness < 0.5;
        let fallback = self.foreground().opacity(if dark { 0.38 } else { 0.30 });
        self.color("pane-drop-border", fallback)
    }

    /// Set (or override) a face color — drives `set-face` from Steel.
    pub fn set(&mut self, name: impl Into<String>, color: Hsla) {
        self.face_mut(name).fg = Some(color);
    }

    /// Whether `name` has a foreground color of its own (vs. a caller default).
    pub fn has_color(&self, name: &str) -> bool {
        self.face(name).is_some_and(|f| f.fg.is_some())
    }

    /// Whether `name` has any defined face entry in the current theme.
    pub fn has_face(&self, name: &str) -> bool {
        self.faces.contains_key(name)
    }

    /// Whether the active theme background is dark (`lightness < 0.5`).
    pub fn is_dark(&self) -> bool {
        self.background().lightness < 0.5
    }

    /// Render the active theme and all defined faces as a wire palette for
    /// multiplexer clients that advertised the `"theme"` capability.
    pub fn to_wire_palette(&self) -> crate::multiplexer::protocol::WireThemePalette {
        use crate::multiplexer::protocol::{WireFaceStyle, WireThemePalette};

        let faces = self
            .faces
            .iter()
            .map(|(name, f)| {
                (
                    name.clone(),
                    WireFaceStyle {
                        fg: f.fg.map(format_hex),
                        bg: f.bg.map(format_hex),
                        bold: f.bold,
                        underline: f.underline,
                        wavy: f.wavy,
                        font: f.font.clone(),
                    },
                )
            })
            .collect();
        WireThemePalette {
            name: self.active_name.clone(),
            is_dark: self.is_dark(),
            background: format_hex(self.background()),
            foreground: format_hex(self.foreground()),
            faces,
        }
    }

    /// Render the active theme and all defined faces as a sorted plain-text
    /// summary (for the `macros://theme` MCP resource).
    pub fn format_palette(&self) -> String {
        let name = self.active_name.as_deref().unwrap_or("(default)");
        let polarity = if self.is_dark() { "dark" } else { "light" };
        let mut names: Vec<&str> = self.faces.keys().map(String::as_str).collect();
        names.sort_unstable();
        let mut out = format!("theme: {name} ({polarity})\nfaces: {}\n", names.len());
        for fname in names {
            let f = &self.faces[fname];
            let mut attrs = Vec::new();
            if let Some(fg) = f.fg {
                attrs.push(format!("fg={}", format_hex(fg)));
            }
            if let Some(bg) = f.bg {
                attrs.push(format!("bg={}", format_hex(bg)));
            }
            if f.bold {
                attrs.push("bold".into());
            }
            if f.wavy {
                attrs.push("wavy".into());
            } else if f.underline {
                attrs.push("underline".into());
            }
            if let Some(font) = &f.font {
                attrs.push(format!("font={font:?}"));
            }
            out.push_str(&format!("  {fname:<26} {}\n", attrs.join("  ")));
        }
        out.truncate(out.trim_end_matches('\n').len());
        out
    }

    pub fn set_background(&mut self, name: impl Into<String>, color: Hsla) {
        self.face_mut(name).bg = Some(color);
    }

    /// The face's background color, if one was set.
    pub fn background_of(&self, name: &str) -> Option<Hsla> {
        self.face(name).and_then(|f| f.bg)
    }

    pub fn set_font(&mut self, name: impl Into<String>, family: impl Into<String>) {
        self.face_mut(name).font = Some(family.into());
    }

    /// The face's font family, if one was set.
    pub fn font_of(&self, name: &str) -> Option<&str> {
        self.face(name).and_then(|f| f.font.as_deref())
    }

    /// Turn a face's underline attribute on or off — drives `set-face-underline`
    /// from Steel.
    pub fn set_underline(&mut self, name: impl Into<String>, on: bool) {
        self.face_mut(name).underline = on;
    }

    /// The underline style for `name`, if it's underlined at all.
    pub fn underline(&self, name: &str) -> Option<Underline> {
        match self.face(name) {
            Some(f) if f.wavy => Some(Underline::Wavy),
            Some(f) if f.underline => Some(Underline::Straight),
            _ => None,
        }
    }

    /// Turn a face's wavy-underline attribute on or off — drives
    /// `set-face-wavy` from Steel.
    pub fn set_wavy(&mut self, name: impl Into<String>, on: bool) {
        self.face_mut(name).wavy = on;
    }

    /// Whether text in `name` should be bold.
    pub fn is_bold(&self, name: &str) -> bool {
        self.face(name).is_some_and(|f| f.bold)
    }

    /// Turn a face's bold attribute on or off — drives `set-face-bold` from
    /// Steel.
    pub fn set_bold(&mut self, name: impl Into<String>, on: bool) {
        self.face_mut(name).bold = on;
    }
}

/// Format an [`Hsla`] color as `#rrggbb` (or `#rrggbbaa` when translucent).
pub fn format_hex(c: Hsla) -> String {
    let h = c.hue.into_positive_degrees() / 60.0;
    let s = c.saturation.clamp(0.0, 1.0);
    let l = c.lightness.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = chroma * (1.0 - (h % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = l - chroma * 0.5;
    let byte = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = (byte(r1), byte(g1), byte(b1));
    let a = (c.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

/// Parse a `#rrggbb` or `#rrggbbaa` color string into an `Hsla`.
pub fn parse_color(s: &str) -> Option<Hsla> {
    let hex = s.trim().trim_start_matches('#');
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok().map(rgb),
        8 => u32::from_str_radix(hex, 16).ok().map(rgba),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_attributes_are_independent() {
        let mut theme = Theme::default();
        let red: Hsla = rgb(0xff0000);
        let fallback: Hsla = rgb(0x00ff00);
        theme.set_bold("b", true);
        // A bold-only face has no color of its own.
        assert!(theme.is_bold("b") && !theme.has_color("b"));
        assert_eq!(theme.color("b", fallback), fallback);
        theme.set("b", red);
        assert_eq!(theme.color("b", fallback), red);
        assert!(theme.is_bold("b"));
        assert_eq!(theme.background_of("b"), None);
        assert_eq!(theme.font_of("missing"), None);
    }

    #[test]
    fn format_palette_lists_theme_and_attributes() {
        let mut theme = Theme::default();
        theme.set_active_name("macros-dark");
        theme.set("background", rgb(0x18181a));
        theme.set("plot-ok", rgb(0x8ec07c));
        theme.set_font("plot-ok", "Macros Plot");
        theme.set_bold("plot-title", true);
        theme.set_background("plot-heat-0-bg", rgb(0x440154));
        let out = theme.format_palette();
        assert!(
            out.starts_with("theme: macros-dark (dark)\nfaces: 4\n"),
            "{out}"
        );
        assert!(out.contains("plot-ok"), "{out}");
        assert!(out.contains("fg=#8ec07c"), "{out}");
        assert!(out.contains("font=\"Macros Plot\""), "{out}");
        assert!(out.contains("bg=#440154"), "{out}");
        assert!(out.contains("bold"), "{out}");
        assert!(theme.has_face("plot-ok") && !theme.has_face("nope"));
    }

    #[test]
    fn wavy_and_straight_underlines_toggle_independently() {
        let mut theme = Theme::default();
        assert_eq!(theme.underline("u"), None);
        theme.set_underline("u", true);
        assert_eq!(theme.underline("u"), Some(Underline::Straight));
        theme.set_wavy("u", true);
        assert_eq!(theme.underline("u"), Some(Underline::Wavy));
        // Turning wavy off again leaves the straight underline.
        theme.set_wavy("u", false);
        assert_eq!(theme.underline("u"), Some(Underline::Straight));
        theme.set_underline("u", false);
        assert_eq!(theme.underline("u"), None);
        // Wavy alone still underlines.
        theme.set_wavy("w", true);
        assert_eq!(theme.underline("w"), Some(Underline::Wavy));
    }

    #[test]
    fn title_bar_bg_darkens_when_focused_and_preserves_unfocused_color() {
        let mut dark = Theme::default();
        let dark_unfocused = rgb(0x242426);
        dark.set("title-bar-bg", dark_unfocused);
        assert_eq!(dark.title_bar_bg_for_active(false), dark_unfocused);
        let dark_focused = dark.title_bar_bg_for_active(true);
        assert!(dark_focused.lightness < dark_unfocused.lightness);
        assert!((dark_unfocused.lightness - dark_focused.lightness - 0.032).abs() < 1e-5);

        let mut light = Theme::default();
        let light_unfocused = rgb(0xececee);
        light.set("title-bar-bg", light_unfocused);
        assert_eq!(light.title_bar_bg_for_active(false), light_unfocused);
        let light_focused = light.title_bar_bg_for_active(true);
        assert!(light_focused.lightness < light_unfocused.lightness);
        assert!((light_unfocused.lightness - light_focused.lightness - 0.040).abs() < 1e-5);

        // Explicit `title-bar-active-bg` overrides focused color while keeping unfocused intact.
        let custom_active = rgb(0x111113);
        dark.set("title-bar-active-bg", custom_active);
        assert_eq!(dark.title_bar_bg_for_active(false), dark_unfocused);
        assert_eq!(dark.title_bar_bg_for_active(true), custom_active);

        // Black chrome clamps cleanly at 0.0 lightness.
        let mut pitch_black = Theme::default();
        pitch_black.set("title-bar-bg", rgb(0x000000));
        assert_eq!(pitch_black.title_bar_bg_for_active(true).lightness, 0.0);
    }

    #[test]
    fn pane_drop_colors_adapt_to_dark_light_and_overrides() {
        let mut dark = Theme::default();
        let dark_fg = rgb(0xd8dee9);
        dark.set("background", rgb(0x18181a));
        dark.set("foreground", dark_fg);
        assert_eq!(dark.pane_drop_bg(), dark_fg.opacity(0.12));
        assert_eq!(dark.pane_drop_border(), dark_fg.opacity(0.38));

        let mut light = Theme::default();
        let light_fg = rgb(0x141414);
        light.set("background", rgb(0xfcfcfc));
        light.set("foreground", light_fg);
        assert_eq!(light.pane_drop_bg(), light_fg.opacity(0.08));
        assert_eq!(light.pane_drop_border(), light_fg.opacity(0.30));

        // Explicit face overrides take precedence.
        let custom_bg = rgba(0xebdbb222);
        let custom_border = rgba(0xebdbb277);
        dark.set("pane-drop-bg", custom_bg);
        dark.set("pane-drop-border", custom_border);
        assert_eq!(dark.pane_drop_bg(), custom_bg);
        assert_eq!(dark.pane_drop_border(), custom_border);
    }

    #[test]
    fn title_bar_tab_accent_falls_back_through_prompt_keyword_and_polarity() {
        let mut dark = Theme::default();
        dark.set("title-bar-bg", rgb(0x242426));
        assert_eq!(dark.title_bar_tab_accent(), rgb(0x87c3ff));

        let kw = rgb(0x83d6c5);
        dark.set("keyword", kw);
        assert_eq!(dark.title_bar_tab_accent(), kw);

        let prompt = rgb(0x61afef);
        dark.set("minibuffer-prompt", prompt);
        assert_eq!(dark.title_bar_tab_accent(), prompt);

        let explicit = rgb(0xe394dc);
        dark.set("title-bar-tab-accent", explicit);
        assert_eq!(dark.title_bar_tab_accent(), explicit);

        let mut light = Theme::default();
        light.set("title-bar-bg", rgb(0xececee));
        assert_eq!(light.title_bar_tab_accent(), rgb(0x5c6370));
    }
}
