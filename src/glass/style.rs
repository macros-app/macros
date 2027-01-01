//! Liquid Glass surface fills, gradients, borders, and elevation shadows.

use gpui::{
    Background, BoxShadow, ColorExt, ColorSpace, Hsla, linear_color_stop, linear_gradient, px,
};

use super::{RimIntensity, has_native_window_backdrop};

/// Whether `color` represents a dark theme surface.
pub fn is_dark(color: Hsla) -> bool {
    color.lightness < 0.5
}

/// Default outer window chrome / title-bar alpha when `liquid-glass` is on
/// and no explicit `title-bar-opacity` override is configured.
pub fn default_frame_alpha(dark: bool) -> f32 {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        // Match macOS vibrancy and Windows Desktop Acrylic translucency so
        // behind-the-window colors and depth breathe softly through the title
        // bar and outer chrome while keeping controls crisp.
        if dark { 0.62 } else { 0.66 }
    } else if has_native_window_backdrop() {
        // Linux compositors vary widely in backdrop blur strength (and some
        // composite translucent windows without blurring), so keep the outer
        // chrome more opaque than macOS vibrancy to avoid distracting
        // wallpaper bleed behind title-bar tabs and buttons.
        if dark { 0.86 } else { 0.88 }
    } else {
        1.0
    }
}

/// Whether the OS window needs a native translucent/blurred backdrop surface:
/// always when `liquid-glass` is enabled, or when an explicit
/// `title-bar-opacity` below `1.0` requests translucency even with
/// `liquid-glass` disabled.
pub fn uses_window_backdrop(glass: bool, title_bar_opacity: Option<f32>) -> bool {
    glass || title_bar_opacity.is_some_and(|o| o < 1.0)
}

/// Outer window chrome / title-bar fill.
///
/// On macOS (native `NSGlassEffectView` / `NSVisualEffectView`), Windows
/// (DWM Desktop Acrylic / Acrylic blur), and Linux (compositor blur),
/// translucent alpha lets real behind-the-window refraction and vibrancy
/// breathe softly through the title bar, sidebars, and outer bevel margins.
/// When `opacity_override` is `Some`, it overrides the platform/theme default
/// alpha across the full `0.0..=1.0` range (both with `liquid-glass` enabled
/// and, for `< 1.0`, disabled).
pub fn frame_fill(base: Hsla, glass: bool, opacity_override: Option<f32>) -> Background {
    if !glass {
        return match opacity_override {
            Some(o) if has_native_window_backdrop() && o < 1.0 => {
                base.opacity(o.clamp(0.0, 1.0)).into()
            }
            _ => base.into(),
        };
    }
    let dark = is_dark(base);
    let alpha = opacity_override
        .map(|o| o.clamp(0.0, 1.0))
        .unwrap_or_else(|| default_frame_alpha(dark));
    let mut top = base.opacity(alpha);
    let mut bottom = base.opacity(alpha);
    if dark {
        // Windows 11 Dark Acrylic applies a slightly brighter built-in
        // luminosity floor than macOS Dark Aqua vibrancy, so keep the top
        // catchlight lift minimal on Windows to prevent the title bar from
        // washing out into a lighter gray.
        let top_lift = if cfg!(target_os = "windows") {
            0.006
        } else {
            0.036
        };
        top.lightness = (top.lightness + top_lift).min(1.0);
        bottom.lightness = (bottom.lightness - 0.018).max(0.0);
    } else {
        top.lightness = (top.lightness + 0.028).min(1.0);
        bottom.lightness = (bottom.lightness - 0.026).max(0.0);
    }
    linear_gradient(
        165.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Outer window chrome / title-bar color (solid/translucent variant for color
/// calculations and Settings / About title bars).
pub fn frame_bg(base: Hsla, glass: bool, opacity_override: Option<f32>) -> Hsla {
    if !glass {
        return match opacity_override {
            Some(o) if has_native_window_backdrop() && o < 1.0 => base.opacity(o.clamp(0.0, 1.0)),
            _ => base,
        };
    }
    let dark = is_dark(base);
    let mut c = base;
    if dark {
        let lift = if cfg!(target_os = "windows") {
            0.004
        } else {
            0.02
        };
        c.lightness = (c.lightness + lift).min(1.0);
    } else {
        c.lightness = (c.lightness + 0.012).min(1.0);
    }
    let alpha = opacity_override
        .map(|o| o.clamp(0.0, 1.0))
        .unwrap_or_else(|| default_frame_alpha(dark));
    c.opacity(alpha)
}

/// Translucent/sheened tint for sidebars (e.g. the Settings navigation sidebar).
pub fn sidebar_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let dark = is_dark(base);
    let mut c = base;
    if dark {
        c.lightness = (c.lightness + 0.015).min(1.0);
    } else {
        c.lightness = (c.lightness - 0.01).max(0.0);
    }
    if cfg!(target_os = "macos") {
        c.opacity(if dark { 0.56 } else { 0.62 })
    } else if cfg!(target_os = "windows") {
        c.opacity(if dark { 0.58 } else { 0.64 })
    } else if has_native_window_backdrop() {
        c.opacity(if dark { 0.82 } else { 0.84 })
    } else {
        c
    }
}

/// Inset editor buffer card background: keeps code razor-sharp while allowing
/// a subtle hint of behind-the-window depth behind the card.
pub fn buffer_card_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let alpha = if is_dark(base) { 0.93 } else { 0.95 };
    base.opacity(alpha)
}

/// Translucent fill color for floating overlays paired with `backdrop_blur`
/// (dropdown menus, context menus, Helm panel, transient popups, completion
/// popups). Lower alpha (~0.60 dark / ~0.69 light) paired with 28–32px blur
/// lets blurred syntax colors shine through while keeping text legible.
pub fn floating_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let alpha = if is_dark(base) { 0.60 } else { 0.69 };
    base.opacity(alpha)
}

/// Specular vertical sheen gradient in [`ColorSpace::Oklab`] for floating
/// frosted-glass surfaces, with a crisp top-edge catchlight fading smoothly
/// into the translucent body.
pub fn floating_fill(base: Hsla, glass: bool) -> Background {
    if !glass {
        return base.into();
    }
    let dark = is_dark(base);
    let mut top = floating_bg(base, true);
    let mut bottom = floating_bg(base, true);
    if dark {
        top.lightness = (top.lightness + 0.068).min(1.0);
        top.alpha = (top.alpha + 0.06).min(1.0);
        bottom.lightness = (bottom.lightness - 0.018).max(0.0);
    } else {
        top.lightness = (top.lightness + 0.055).min(1.0);
        top.alpha = (top.alpha + 0.05).min(1.0);
        bottom.lightness = (bottom.lightness - 0.022).max(0.0);
    }
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Translucent frosted-glass fill for overlaid buffer pane headers / top
/// mode-lines so scrolled syntax-highlighted code glows softly behind the bar.
pub fn pane_header_fill(base: Hsla, glass: bool) -> Background {
    if !glass {
        return gpui::transparent_black().into();
    }
    let dark = is_dark(base);
    let mut top = base.opacity(if dark { 0.68 } else { 0.74 });
    let mut bottom = base.opacity(if dark { 0.56 } else { 0.64 });
    if dark {
        top.lightness = (top.lightness + 0.04).min(1.0);
        bottom.lightness = (bottom.lightness + 0.01).min(1.0);
    } else {
        top.lightness = (top.lightness + 0.03).min(1.0);
        bottom.lightness = (bottom.lightness - 0.01).max(0.0);
    }
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Subtle bottom hairline separating an overlaid frosted pane header from the
/// crisp buffer viewport beneath it.
pub fn pane_header_border(dark: bool) -> Hsla {
    if dark {
        gpui::white().opacity(0.09)
    } else {
        gpui::black().opacity(0.08)
    }
}

/// Translucent outer 1px hairline border for beveled cards in Liquid Glass mode.
///
/// Using translucent black rather than an opaque theme hex ensures the outer
/// groove always reads darker than the native vibrancy shell behind it—even in
/// light mode over dark desktop wallpapers where an opaque `#d2d2d7` border
/// would otherwise invert and look lighter than the frosted frame.
pub fn card_outer_border(dark: bool) -> Hsla {
    if dark {
        gpui::black().opacity(0.50)
    } else {
        gpui::black().opacity(0.14)
    }
}

/// Diagonal 135° Fresnel specular rim gradient in [`ColorSpace::Oklab`] tuned
/// for the inner 1px bevel ring of [`beveled_card`] and
/// [`floating_beveled_card`].
///
/// Unlike [`specular_rim_gradient`] (used on standalone pills/panels without an
/// outer border), beveled cards already have a dark outer 1px border from
/// [`card_outer_border`]:
/// - In **light mode**, both stops stay luminous white (`0.94 → 0.50` active)
///   so the inner ring never darkens into a muddy shadow line inside the outer
///   border.
/// - In **dark mode**, the stops are toned down (`0.17 → 0.05` active,
///   `0.11 → 0.03` rest) so the catchlight feels machined rather than
///   wireframe-bright against dark buffer interiors.
pub fn card_rim_gradient(dark: bool, intensity: RimIntensity) -> Background {
    let (top_left, bottom_right) = match (dark, intensity) {
        (true, RimIntensity::Rest) => (gpui::white().opacity(0.11), gpui::white().opacity(0.03)),
        (true, RimIntensity::Hover) => (gpui::white().opacity(0.22), gpui::white().opacity(0.07)),
        (true, RimIntensity::Active) => (gpui::white().opacity(0.17), gpui::white().opacity(0.05)),
        (false, RimIntensity::Rest) => (gpui::white().opacity(0.88), gpui::white().opacity(0.44)),
        (false, RimIntensity::Hover) => (gpui::white().opacity(0.96), gpui::white().opacity(0.56)),
        (false, RimIntensity::Active) => (gpui::white().opacity(0.94), gpui::white().opacity(0.50)),
    };
    linear_gradient(
        135.,
        linear_color_stop(top_left, 0.),
        linear_color_stop(bottom_right, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Diagonal 135° Fresnel specular rim gradient in [`ColorSpace::Oklab`]: bright
/// top-left catchlight fading across the perimeter into soft bottom-right
/// bounce-light. Used on 1px-padded outer squircle wrappers around floating
/// panels, titlebar pills, and tabs.
pub fn specular_rim_gradient(dark: bool, intensity: RimIntensity) -> Background {
    let (top_left, bottom_right) = match (dark, intensity) {
        (true, RimIntensity::Rest) => (gpui::white().opacity(0.30), gpui::white().opacity(0.07)),
        (true, RimIntensity::Hover) => (gpui::white().opacity(0.46), gpui::white().opacity(0.14)),
        (true, RimIntensity::Active) => (gpui::white().opacity(0.38), gpui::white().opacity(0.11)),
        (false, RimIntensity::Rest) => (gpui::white().opacity(0.92), gpui::black().opacity(0.13)),
        (false, RimIntensity::Hover) => (gpui::white().opacity(1.0), gpui::black().opacity(0.18)),
        (false, RimIntensity::Active) => (gpui::white().opacity(0.96), gpui::black().opacity(0.15)),
    };
    linear_gradient(
        135.,
        linear_color_stop(top_left, 0.),
        linear_color_stop(bottom_right, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Linearly blend `tint` into `base` in sRGB by `amount` (`0.0..=1.0`),
/// preserving `base.alpha`.
pub fn tint_color(base: Hsla, tint: Hsla, amount: f32) -> Hsla {
    let t = amount.clamp(0.0, 1.0);
    let mut mixed = gpui::hsla_to_rgba(base);
    let accent = gpui::hsla_to_rgba(tint);
    mixed.color.red += (accent.color.red - mixed.color.red) * t;
    mixed.color.green += (accent.color.green - mixed.color.green) * t;
    mixed.color.blue += (accent.color.blue - mixed.color.blue) * t;
    mixed.alpha = base.alpha;
    gpui::rgb_to_hsla(mixed)
}

/// Interactive Liquid Glass capsule fill in [`ColorSpace::Oklab`] for titlebar
/// pills, tabs, and icon buttons. Shifts angle and brightens its top-left sheen
/// on hover and active states so controls feel optically responsive.
pub fn pill_fill(base: Hsla, dark: bool, intensity: RimIntensity) -> Background {
    let (angle, top_l, bot_l, alpha) = match (dark, intensity) {
        (true, RimIntensity::Rest) => (165., 0.025, -0.012, 0.36),
        (true, RimIntensity::Hover) => (145., 0.070, 0.005, 0.78),
        (true, RimIntensity::Active) => (155., 0.052, -0.015, 0.86),
        (false, RimIntensity::Rest) => (165., 0.025, -0.018, 0.42),
        (false, RimIntensity::Hover) => (145., 0.055, -0.005, 0.82),
        (false, RimIntensity::Active) => (155., 0.042, -0.022, 0.90),
    };
    let mut top = base.opacity(alpha);
    let mut bottom = base.opacity(alpha);
    top.lightness = (top.lightness + top_l).clamp(0.0, 1.0);
    bottom.lightness = (bottom.lightness + bot_l).clamp(0.0, 1.0);
    linear_gradient(
        angle,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Accent-tinted Liquid Glass fill in [`ColorSpace::Oklab`] for the active
/// title-bar buffer tab. Tinting the surface softly toward `accent` gives the
/// active tab a signature contrast in both dark mode (smoked tinted glass) and
/// light mode (cool frosted mist that keeps white squircle icon badges crisp).
pub fn active_tab_fill(base: Hsla, accent: Hsla, dark: bool, hovered: bool) -> Background {
    let (angle, top_tint, bot_tint, top_l, bot_l, top_a, bot_a) = match (dark, hovered) {
        (true, false) => (155., 0.18, 0.13, 0.028, -0.018, 0.86, 0.90),
        (true, true) => (145., 0.22, 0.16, 0.044, -0.008, 0.90, 0.92),
        (false, false) => (155., 0.07, 0.11, 0.014, -0.012, 0.88, 0.92),
        (false, true) => (145., 0.09, 0.13, 0.022, -0.005, 0.91, 0.94),
    };
    let mut top = tint_color(base, accent, top_tint).opacity(top_a);
    let mut bottom = tint_color(base, accent, bot_tint).opacity(bot_a);
    top.lightness = (top.lightness + top_l).clamp(0.0, 1.0);
    bottom.lightness = (bottom.lightness + bot_l).clamp(0.0, 1.0);
    linear_gradient(
        angle,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Diagonal 135° Oklab Fresnel specular rim tinted with the theme's tab accent
/// for the active title-bar buffer tab.
pub fn active_tab_rim_gradient(accent: Hsla, dark: bool, hovered: bool) -> Background {
    let (top_left, bottom_right) = match (dark, hovered) {
        (true, false) => (
            tint_color(gpui::white(), accent, 0.52).opacity(0.54),
            accent.opacity(0.24),
        ),
        (true, true) => (
            tint_color(gpui::white(), accent, 0.48).opacity(0.68),
            accent.opacity(0.34),
        ),
        (false, false) => (
            tint_color(gpui::white(), accent, 0.16).opacity(0.96),
            accent.opacity(0.32),
        ),
        (false, true) => (
            tint_color(gpui::white(), accent, 0.14).opacity(1.0),
            accent.opacity(0.42),
        ),
    };
    linear_gradient(
        135.,
        linear_color_stop(top_left, 0.),
        linear_color_stop(bottom_right, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Elevation + inner accent catchlight shadows for the active title-bar buffer
/// tab in both dark and light themes.
pub fn active_tab_shadows(accent: Hsla, dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.40)).blur_radius(px(5.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.16))
                .blur_radius(px(8.))
                .inset(),
            BoxShadow::new(
                px(0.),
                px(1.),
                tint_color(gpui::white(), accent, 0.38).opacity(0.24),
            )
            .blur_radius(px(1.))
            .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.08)).blur_radius(px(5.)),
            BoxShadow::new(px(0.), px(1.), accent.opacity(0.07)).blur_radius(px(4.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.06))
                .blur_radius(px(6.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.75))
                .blur_radius(px(1.))
                .inset(),
        ]
    }
}

/// Gentle neutral Liquid Glass hover fill for inactive title-bar buffer tabs,
/// clearly lifting hovered tabs off the title bar without competing with the
/// accent-tinted active tab.
pub fn inactive_tab_hover_fill(base: Hsla, dark: bool) -> Background {
    let (top_l, bot_l, alpha) = if dark {
        (0.045, -0.005, 0.52)
    } else {
        (0.030, -0.015, 0.58)
    };
    let mut top = base.opacity(alpha);
    let mut bottom = base.opacity(alpha);
    top.lightness = (top.lightness + top_l).clamp(0.0, 1.0);
    bottom.lightness = (bottom.lightness + bot_l).clamp(0.0, 1.0);
    linear_gradient(
        150.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Solid accent-tinted active tab fill when `liquid-glass` is disabled.
pub fn active_tab_flat_bg(base: Hsla, accent: Hsla, dark: bool) -> Hsla {
    tint_color(base, accent, if dark { 0.16 } else { 0.08 })
}

/// Subtle accent hairline border for the active tab when `liquid-glass` is
/// disabled.
pub fn active_tab_flat_border(accent: Hsla, dark: bool) -> Hsla {
    accent.opacity(if dark { 0.50 } else { 0.30 })
}

/// Interactive hover fill in [`ColorSpace::Oklab`] for rows inside floating
/// glass menus (context menu, app menu, buffer switcher, tab popover).
pub fn interactive_row_hover_bg(dim: Hsla, dark: bool) -> Background {
    if dark {
        linear_gradient(
            135.,
            linear_color_stop(gpui::white().opacity(0.16), 0.),
            linear_color_stop(dim.opacity(0.14), 1.),
        )
        .color_space(ColorSpace::Oklab)
    } else {
        linear_gradient(
            135.,
            linear_color_stop(gpui::white().opacity(0.65), 0.),
            linear_color_stop(dim.opacity(0.14), 1.),
        )
        .color_space(ColorSpace::Oklab)
    }
}

/// Multi-layer Liquid Glass elevation, top specular catchlight, and soft
/// bottom bounce-light shadow stack for floating overlays.
pub fn floating_shadows(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            // Deep ambient float shadow.
            BoxShadow::new(px(0.), px(12.), gpui::black().opacity(0.52)).blur_radius(px(28.)),
            // Crisp contact shadow.
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.34)).blur_radius(px(6.)),
            // Soft inner luminous glass rim around all four edges.
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.13))
                .blur_radius(px(10.))
                .inset(),
            // Sharp specular top catchlight.
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.28))
                .blur_radius(px(1.))
                .inset(),
            // Soft bottom-edge bounce-light.
            BoxShadow::new(px(0.), px(-1.), gpui::white().opacity(0.08))
                .blur_radius(px(2.))
                .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(12.), gpui::black().opacity(0.16)).blur_radius(px(26.)),
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.08)).blur_radius(px(5.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.88))
                .blur_radius(px(9.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.98))
                .blur_radius(px(1.))
                .inset(),
            BoxShadow::new(px(0.), px(-1.), gpui::black().opacity(0.05))
                .blur_radius(px(2.))
                .inset(),
        ]
    }
}

/// Subtle Liquid Glass elevation & top specular catchlight for cards (Settings
/// cards and inset buffer cards).
pub fn card_shadows(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.30)).blur_radius(px(9.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.04))
                .blur_radius(px(5.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.08))
                .blur_radius(px(1.))
                .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.07)).blur_radius(px(8.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.55))
                .blur_radius(px(4.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.85))
                .blur_radius(px(1.))
                .inset(),
        ]
    }
}
