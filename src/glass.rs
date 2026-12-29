//! Cross-platform Liquid Glass design system for Macros.
//!
//! Combines `gpui-ce`'s cross-platform GPU backdrop blur (`backdrop_blur` /
//! `paint_backdrop_filter` on Metal, wgpu/Vulkan, and DirectX), Apple-style
//! continuous squircle corners (`rounded_smoothing_ios`), diagonal 135° Oklab
//! Fresnel specular rims, tileable frosted micro-grain overlays, and OS-native
//! behind-the-window translucency (macOS 26+ `NSGlassEffectView` Liquid Glass /
//! `< 26` `NSVisualEffectView` vibrancy, Windows 11 Desktop Acrylic / Windows 10
//! Acrylic, Linux compositor blur).
//!
//! Controlled live by the `liquid-glass` option (default `#t`), toggleable from
//! Settings → Appearance or `(set-option "liquid-glass" #f)` in `init.scm`.

use std::sync::{Arc, OnceLock};

use gpui::{
    App, Background, Bounds, BoxShadow, ColorExt, ColorSpace, ContentMask, Corners, Div, Element,
    ElementId, GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement,
    Pixels, RenderImage, Style, Styled, Window, WindowBackgroundAppearance, WindowOptions, div,
    linear_color_stop, linear_gradient, point, px, relative, size,
};

/// Blur radius (logical px) for floating overlays: dropdown menus, context
/// menus, tab popovers, Helm panels, and transient menus.
pub const OVERLAY_BLUR: Pixels = px(32.);

/// Blur radius (logical px) for in-buffer canvas completion popups.
pub const POPUP_BLUR: Pixels = px(28.);

/// Blur radius (logical px) for overlaid frosted pane headers over scrolling
/// buffer content.
pub const HEADER_BLUR: Pixels = px(24.);

/// Blur radius (logical px) for pane drag-to-split drop-zone previews.
pub const DROP_ZONE_BLUR: Pixels = px(14.);

/// Height (logical px) of each buffer pane's header bar.
pub const PANE_HEADER_HEIGHT: f32 = 34.0;

/// Vertical bleed distance (logical px) above the editor text viewport so
/// scrolled buffer lines flow smoothly underneath the overlaid frosted pane
/// header (`34px` header + `6px` gap = `40px`).
pub const PANE_HEADER_BLEED: f32 = 40.0;

/// Apple continuous squircle corner smoothing (`0.6`, matching iOS/macOS).
pub const SQUIRCLE: f32 = 0.6;

/// Tile size (logical px) of the bundled frosted micro-grain texture.
const NOISE_TILE_PX: f32 = 64.0;

/// Seamless 64×64 monochrome high-pass micro-grain PNG layered over blurred
/// glass panels at ~2–2.5% opacity to break up flat gradient/blur banding.
const NOISE_PNG: &[u8] = include_bytes!("../assets/textures/glass-noise-64.png");

/// Specular rim highlight intensity for resting, hovered, and active/focused
/// Liquid Glass surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RimIntensity {
    Rest,
    Hover,
    Active,
}

/// Whether this target platform provides a real behind-the-window translucent
/// OS backdrop when `liquid-glass` is enabled.
pub const fn has_native_window_backdrop() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd"
    ))
}

/// Target OS-level [`WindowBackgroundAppearance`] when `liquid-glass` is `on`.
///
/// - On macOS we intentionally request [`WindowBackgroundAppearance::Transparent`]
///   rather than `Blurred` to bypass `gpui_ce_macos 0.3.0`'s built-in
///   `BlurredView` (whose `blurred_view_update_layer` triggers an `objc2` encoding
///   panic in `setBackgroundColor: NIL`), and attach our own native
///   `NSGlassEffectView` (macOS 26+) or `NSVisualEffectView` (`< 26`) behind
///   GPUI's Metal view in [`apply_window_background`].
/// - On Windows 11 22H2+ (build >= 22621) we request `MicaBackdrop` so
///   `gpui_ce_windows` clears the DirectComposition swapchain transparently
///   without calling the legacy `SetWindowCompositionAttribute` API, and then
///   extend the DWM frame into the client area and switch the window to native
///   Desktop Acrylic (`DWMSBT_TRANSIENTWINDOW`) with theme-synced dark mode in
///   [`apply_window_background`]. On Windows 10 / older Windows 11 we fall back
///   to `Blurred` (`SetWindowCompositionAttribute` Acrylic).
pub fn window_background_appearance(glass: bool) -> WindowBackgroundAppearance {
    if !glass {
        return WindowBackgroundAppearance::Opaque;
    }
    #[cfg(target_os = "macos")]
    {
        WindowBackgroundAppearance::Transparent
    }
    #[cfg(target_os = "windows")]
    {
        if windows::supports_dwm_system_backdrop() {
            WindowBackgroundAppearance::MicaBackdrop
        } else {
            WindowBackgroundAppearance::Blurred
        }
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        WindowBackgroundAppearance::Blurred
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    {
        WindowBackgroundAppearance::Opaque
    }
}

/// Configure [`WindowOptions`] platform background fields at window creation
/// time so the first frame opens with the right backdrop appearance.
pub fn configure_window_options(opts: &mut WindowOptions, glass: bool) {
    #[cfg(target_os = "macos")]
    {
        opts.macos_window_background = if glass {
            gpui::MacosWindowBackground::Transparent
        } else {
            gpui::MacosWindowBackground::Opaque
        };
    }
    #[cfg(target_os = "windows")]
    {
        opts.windows_window_background = if !glass {
            gpui::WindowsWindowBackground::Opaque
        } else if windows::supports_dwm_system_backdrop() {
            gpui::WindowsWindowBackground::MicaBackdrop
        } else {
            gpui::WindowsWindowBackground::Blurred
        };
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        opts.linux_window_background = if glass {
            gpui::LinuxWindowBackground::Blurred
        } else {
            gpui::LinuxWindowBackground::Opaque
        };
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    {
        let _ = (opts, glass);
    }
}

/// Apply the current `liquid-glass` backdrop mode (and dark/light appearance
/// polarity for native macOS Liquid Glass / vibrancy and Windows DWM Acrylic)
/// live to an open [`Window`].
pub fn apply_window_background(window: &Window, glass: bool, dark: bool) {
    window.set_background_appearance(window_background_appearance(glass));
    #[cfg(target_os = "macos")]
    {
        macos::sync_backdrop(window, glass, dark);
    }
    #[cfg(target_os = "windows")]
    {
        windows::sync_backdrop(window, glass, dark);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = dark;
    }
}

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

/// Decode and cache the 64×64 tileable monochrome micro-grain [`RenderImage`]
/// with subtle physical frosted-glass alpha (~2.5% dark / ~2.0% light).
pub fn noise_render_image(dark: bool) -> Option<Arc<RenderImage>> {
    static DARK_NOISE: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    static LIGHT_NOISE: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();

    let cell = if dark { &DARK_NOISE } else { &LIGHT_NOISE };
    cell.get_or_init(|| {
        let mut rgba = image::load_from_memory(NOISE_PNG).ok()?.to_rgba8();
        // ~2.5% alpha on dark surfaces, ~2.0% on light surfaces breaks up flat
        // blur/gradient banding without introducing visible grit.
        let alpha_u8: u8 = if dark { 7 } else { 5 };
        for px_rgba in rgba.pixels_mut() {
            // Monochrome: R == G == B, so BGRA byte order is identical to RGBA.
            px_rgba[3] = alpha_u8;
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
    })
    .clone()
}

/// Paint the cached 64×64 frosted micro-grain texture tiled 1:1 across
/// `bounds`, clipping outer corners cleanly to `corner_radii`.
pub fn paint_tiled_noise(
    bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    dark: bool,
    window: &mut Window,
) {
    let Some(img) = noise_render_image(dark) else {
        return;
    };
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let cols = (w / NOISE_TILE_PX).ceil() as usize;
    let rows = (h / NOISE_TILE_PX).ceil() as usize;
    let tile_sz = size(px(NOISE_TILE_PX), px(NOISE_TILE_PX));

    window.with_content_mask(
        Some(ContentMask {
            bounds,
            ..Default::default()
        }),
        |window| {
            for r in 0..rows {
                let y = bounds.top() + px(r as f32 * NOISE_TILE_PX);
                for c in 0..cols {
                    let x = bounds.left() + px(c as f32 * NOISE_TILE_PX);
                    let tile_bounds = Bounds::new(point(x, y), tile_sz);
                    let radii = Corners {
                        top_left: if r == 0 && c == 0 {
                            corner_radii.top_left
                        } else {
                            px(0.)
                        },
                        top_right: if r == 0 && c + 1 == cols {
                            corner_radii.top_right
                        } else {
                            px(0.)
                        },
                        bottom_right: if r + 1 == rows && c + 1 == cols {
                            corner_radii.bottom_right
                        } else {
                            px(0.)
                        },
                        bottom_left: if r + 1 == rows && c == 0 {
                            corner_radii.bottom_left
                        } else {
                            px(0.)
                        },
                    };
                    let _ = window.paint_image(
                        bounds,
                        tile_bounds,
                        radii,
                        SQUIRCLE,
                        img.clone(),
                        0,
                        false,
                    );
                }
            }
        },
    );
}

/// Custom non-interactive GPUI element that tiles the 64×64 frosted micro-grain
/// texture across its full bounds without stretching.
struct NoiseOverlayElement {
    dark: bool,
    corners: Corners<Pixels>,
}

impl IntoElement for NoiseOverlayElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for NoiseOverlayElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        paint_tiled_noise(bounds, self.corners, self.dark, window);
    }
}

/// Absolute full-bleed micro-grain overlay layer for frosted glass panels with
/// uniform corner radius `radius`. Insert before panel content so the grain
/// textures the glass fill while text stays razor-sharp above it.
pub fn noise_overlay(dark: bool, radius: Pixels) -> Div {
    noise_overlay_corners(dark, Corners::all(radius))
}

/// Absolute full-bleed micro-grain overlay layer with per-corner radii (e.g.
/// rounded top corners matching a beveled card and square bottom edge for an
/// overlaid frosted pane header).
pub fn noise_overlay_corners(dark: bool, corners: Corners<Pixels>) -> Div {
    div()
        .absolute()
        .inset_0()
        .child(NoiseOverlayElement { dark, corners })
}

/// Wrap `body` in a complete Liquid Glass floating panel:
/// - 1px-padded outer squircle painted with a 135° Oklab Fresnel specular rim
/// - [`OVERLAY_BLUR`] GPU backdrop blur behind the entire rim + fill
/// - multi-layer [`floating_shadows`] (ambient float + contact + inner rim +
///   top catchlight + bottom bounce-light)
/// - translucent [`floating_fill`] Oklab top-sheen surface
/// - 1:1 tiled 64×64 frosted micro-grain texture overlay behind `body`
pub fn floating_glass_panel(
    body: impl IntoElement,
    base_bg: Hsla,
    radius: Pixels,
    dark: bool,
) -> Div {
    let inner = div()
        .relative()
        .flex()
        .flex_col()
        .rounded(radius)
        .rounded_smoothing_ios()
        .overflow_hidden()
        .bg(floating_fill(base_bg, true))
        .child(noise_overlay(dark, radius))
        .child(body);

    div()
        .flex()
        .flex_col()
        .p(px(1.))
        .rounded(radius + px(1.))
        .rounded_smoothing_ios()
        .backdrop_blur(OVERLAY_BLUR)
        .bg(specular_rim_gradient(dark, RimIntensity::Rest))
        .shadow(floating_shadows(dark))
        .child(inner)
}

/// Wrap `body` in the standard double-beveled card used by buffer panes, Helm,
/// and transient popups when `buffer-bevel` is enabled.
///
/// Shares one exact frame everywhere: outer groove (`bevel_outer`, 11px radius),
/// inner 1px specular catchlight ring (135° Oklab Fresnel gradient in Liquid
/// Glass mode, brightening on the focused pane; flat `bevel_inner` otherwise),
/// subtle top-lip highlight, and subtle card shadow.
#[allow(clippy::too_many_arguments)]
pub fn beveled_card(
    body: impl IntoElement,
    card_bg: Hsla,
    bevel_outer: Hsla,
    bevel_inner: Hsla,
    dark: bool,
    selected: bool,
    glass: bool,
) -> Div {
    let shadow_alpha = if dark { 0.35 } else { 0.07 };
    // Subtle white top highlight along the upper lip of the beveled card —
    // slightly brighter on the focused pane.
    let mut top_highlight = if dark {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(18.))
            .max_h_full()
            .rounded_t(px(9.))
            .border_t_1()
            .border_color(gpui::white().opacity(if selected { 0.10 } else { 0.04 }))
            .bg(linear_gradient(
                180.,
                linear_color_stop(
                    gpui::white().opacity(if selected { 0.04 } else { 0.015 }),
                    0.,
                ),
                linear_color_stop(gpui::transparent_black(), 6. / 18.),
            )
            .color_space(ColorSpace::Oklab))
    } else {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(18.))
            .max_h_full()
            .rounded_t(px(9.))
            .border_t_1()
            .border_color(gpui::white().opacity(if selected { 0.96 } else { 0.65 }))
    };
    if glass {
        top_highlight = top_highlight.rounded_smoothing_ios();
    }

    if glass {
        let rim = card_rim_gradient(
            dark,
            if selected {
                RimIntensity::Active
            } else {
                RimIntensity::Rest
            },
        );
        let content = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(9.))
            .rounded_smoothing_ios()
            .bg(card_bg)
            .overflow_hidden()
            .child(top_highlight)
            .child(body);
        let rim_ring = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .p(px(1.))
            .rounded(px(10.))
            .rounded_smoothing_ios()
            .bg(rim)
            .child(content);
        div()
            .flex()
            .flex_col()
            .rounded(px(11.))
            .rounded_smoothing_ios()
            .border_1()
            .border_color(card_outer_border(dark))
            .shadow(card_shadows(dark))
            .child(rim_ring)
    } else {
        let inner = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(10.))
            .border_1()
            .border_color(bevel_inner)
            .bg(card_bg)
            .overflow_hidden()
            .child(top_highlight)
            .child(body);
        div()
            .flex()
            .flex_col()
            .rounded(px(11.))
            .border_1()
            .border_color(bevel_outer)
            .shadow(vec![BoxShadow {
                color: gpui::black().opacity(shadow_alpha).into(),
                blur_radius: px(4.),
                spread_radius: px(0.),
                offset: gpui::point(px(0.), px(1.)),
                inset: false,
            }])
            .child(inner)
    }
}

/// Floating frosted-glass variant of [`beveled_card`] used when Helm or
/// Transient panels float over the live editor buffer in Liquid Glass mode.
/// Preserves the exact 2px-per-side double-bevel geometry while adding
/// [`OVERLAY_BLUR`], translucent [`floating_fill`], diagonal specular rim,
/// micro-grain noise, and floating elevation shadows.
#[allow(clippy::too_many_arguments)]
pub fn floating_beveled_card(
    body: impl IntoElement,
    base_bg: Hsla,
    _bevel_outer: Hsla,
    dark: bool,
    selected: bool,
) -> Div {
    let rim = card_rim_gradient(
        dark,
        if selected {
            RimIntensity::Active
        } else {
            RimIntensity::Rest
        },
    );
    let content = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .relative()
        .rounded(px(9.))
        .rounded_smoothing_ios()
        .bg(floating_fill(base_bg, true))
        .overflow_hidden()
        .child(noise_overlay(dark, px(9.)))
        .child(body);
    let rim_ring = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .p(px(1.))
        .rounded(px(10.))
        .rounded_smoothing_ios()
        .bg(rim)
        .child(content);
    div()
        .flex()
        .flex_col()
        .rounded(px(11.))
        .rounded_smoothing_ios()
        .border_1()
        .border_color(card_outer_border(dark))
        .backdrop_blur(OVERLAY_BLUR)
        .shadow(floating_shadows(dark))
        .child(rim_ring)
}

#[cfg(target_os = "macos")]
mod macos {
    use gpui::Window;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, Bool};
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        NSAutoresizingMaskOptions, NSUserInterfaceItemIdentification, NSView,
        NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindowOrderingMode,
    };
    use objc2_foundation::{NSRect, ns_string};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const BACKDROP_VIEW_ID: &str = "com.macros.glass-backdrop";

    /// Attach, update, or remove our native macOS behind-the-window backdrop
    /// view directly behind GPUI's `CAMetalLayer` view.
    ///
    /// - macOS 26+ (Tahoe): instantiates `NSGlassEffectView` dynamically via
    ///   `AnyClass::get(c"NSGlassEffectView")` for true Apple Liquid Glass
    ///   refraction, lensing, specular edges, and wallpaper vibrancy.
    /// - macOS < 26: falls back to a standard `NSVisualEffectView` with
    ///   `BehindWindow` blending and `UnderWindowBackground` material (keeping
    ///   Apple's `CAChameleonLayer` + saturation boost and avoiding
    ///   `gpui_ce_macos`'s panicking `BlurredView`).
    pub(super) fn sync_backdrop(window: &Window, glass: bool, dark: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };

        // SAFETY: `gpui_ce_macos` implements `HasWindowHandle` by returning the
        // live `GPUIView` (`NSView` subclass) pointer for the open window, and
        // `MainThreadMarker::new()` guarantees we are on the AppKit main thread.
        let gpui_view: &NSView = unsafe { &*appkit.ns_view.as_ptr().cast::<NSView>() };
        // SAFETY: `gpui_view` is a live view on the main thread; its superview
        // is the window's `contentView` when attached.
        let Some(content_view) = (unsafe { gpui_view.superview() }) else {
            return;
        };

        let existing = find_backdrop_view(&content_view);
        if !glass {
            if let Some(view) = existing {
                view.removeFromSuperview();
            }
            return;
        }

        let backdrop = match existing {
            Some(view) => view,
            None => {
                let bounds = content_view.bounds();
                let view = create_native_backdrop_view(bounds, mtm);
                view.setAutoresizingMask(
                    NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewHeightSizable,
                );
                view.setIdentifier(Some(ns_string!("com.macros.glass-backdrop")));
                content_view.addSubview_positioned_relativeTo(
                    &view,
                    NSWindowOrderingMode::Below,
                    Some(gpui_view),
                );
                view
            }
        };

        // Match the native glass/vibrancy polarity to the active Macros theme
        // (dark vs light) so a dark theme on Light macOS never washes out.
        let appearance_name = unsafe {
            // SAFETY: `NSAppearanceNameDarkAqua` and `NSAppearanceNameAqua` are
            // immutable AppKit string constants available since macOS 10.14.
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        if let Some(appearance) = NSAppearance::appearanceNamed(appearance_name) {
            backdrop.setAppearance(Some(&appearance));
        }
    }

    fn find_backdrop_view(content_view: &NSView) -> Option<Retained<NSView>> {
        let subviews = content_view.subviews();
        for view in subviews {
            if let Some(id) = view.identifier()
                && id.to_string() == BACKDROP_VIEW_ID
            {
                return Some(view);
            }
        }
        None
    }

    fn create_native_backdrop_view(bounds: NSRect, mtm: MainThreadMarker) -> Retained<NSView> {
        if let Some(glass_cls) = AnyClass::get(c"NSGlassEffectView") {
            // SAFETY: `NSGlassEffectView` is an AppKit `NSView` subclass
            // introduced in macOS 26 (Tahoe). We are on the main thread, allocate
            // and initialize it with `initWithFrame:`, and configure its public
            // `style` (`NSGlassEffectViewStyleRegular = 0`) and `cornerRadius`
            // (`0.0` so the window's native `NSThemeFrame` mask clips all four
            // corners seamlessly) only when the view responds to each selector.
            let view: Option<Retained<NSView>> = unsafe {
                let allocated: *mut NSView = msg_send![glass_cls, alloc];
                let initialized: *mut NSView = msg_send![allocated, initWithFrame: bounds];
                Retained::from_raw(initialized)
            };
            if let Some(view) = view {
                // SAFETY: Selector checks guard every property setter on the
                // dynamically discovered `NSGlassEffectView` instance.
                unsafe {
                    let has_style: Bool = msg_send![&*view, respondsToSelector: sel!(setStyle:)];
                    if has_style.as_bool() {
                        let regular_style: isize = 0; // NSGlassEffectViewStyleRegular
                        let _: () = msg_send![&*view, setStyle: regular_style];
                    }
                    let has_radius: Bool =
                        msg_send![&*view, respondsToSelector: sel!(setCornerRadius:)];
                    if has_radius.as_bool() {
                        let _: () = msg_send![&*view, setCornerRadius: 0.0_f64];
                    }
                }
                return view;
            }
        }

        // Fallback for macOS < 26: standard `NSVisualEffectView` keeping
        // Apple's built-in `CAChameleonLayer` and saturation boost intact.
        let effect = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
        effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        effect.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
        effect.setState(NSVisualEffectState::FollowsWindowActiveState);
        Retained::into_super(effect)
    }
}

/// Compute the Win32 `GWL_STYLE` bits needed when synchronizing a Windows 11
/// DWM extended-frame backdrop.
///
/// When `DwmExtendFrameIntoClientArea` extends the non-client frame across the
/// client area (`MARGINS { -1 }`), Windows 11 DWM renders native minimize,
/// maximize, and close glyphs whenever both `WS_CAPTION` and `WS_SYSMENU` are
/// set. Those glyphs sit at the standard 31px caption height behind our
/// DirectComposition swapchain and bleed through translucent title bars as
/// ghost/shadow icons behind our custom SVG caption buttons.
///
/// Clearing `WS_SYSMENU` while the extended frame is active suppresses DWM's
/// native glyphs while keeping `WS_CAPTION`, `WS_THICKFRAME`, rounded corners,
/// drop shadows, taskbar-aware maximization, Aero Snap, and GPUI's direct
/// `HT*BUTTON` handling intact. Fullscreen windows (which lack `WS_CAPTION`)
/// are left untouched.
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn windows_backdrop_window_style(
    style: u32,
    glass: bool,
    ws_caption: u32,
    ws_sysmenu: u32,
) -> u32 {
    if (style & ws_caption) == 0 {
        return style;
    }
    if glass {
        style & !ws_sysmenu
    } else {
        style | ws_sysmenu
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::sync::OnceLock;

    use gpui::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    };
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::UI::Controls::MARGINS;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOREPOSITION, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
        WINDOW_LONG_PTR_INDEX, WS_CAPTION, WS_SYSMENU,
    };
    #[cfg(target_pointer_width = "64")]
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, SetWindowLongPtrW};
    #[cfg(target_pointer_width = "32")]
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, SetWindowLongW};
    use windows::core::BOOL;

    /// Windows 11 22H2 (build 22621) introduced `DWMWA_SYSTEMBACKDROP_TYPE`
    /// (`DWMSBT_TRANSIENTWINDOW` = Desktop Acrylic).
    const WIN11_22H2_BUILD: u32 = 22621;

    /// Whether the running Windows build supports `DWMWA_SYSTEMBACKDROP_TYPE`.
    pub(super) fn supports_dwm_system_backdrop() -> bool {
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        *SUPPORTED.get_or_init(|| {
            let mut info = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            // SAFETY: `info` is a properly sized, initialized `OSVERSIONINFOW`
            // buffer on the stack; `RtlGetVersion` writes OS build fields into
            // it without retaining the pointer.
            let status = unsafe { RtlGetVersion(&mut info) };
            status.is_ok() && info.dwBuildNumber >= WIN11_22H2_BUILD
        })
    }

    fn get_window_long(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize {
        #[cfg(target_pointer_width = "64")]
        {
            // SAFETY: `hwnd` is a live Win32 window handle returned by GPUI.
            unsafe { GetWindowLongPtrW(hwnd, index) }
        }
        #[cfg(target_pointer_width = "32")]
        {
            // SAFETY: `hwnd` is a live Win32 window handle returned by GPUI.
            unsafe { GetWindowLongW(hwnd, index) as isize }
        }
    }

    fn set_window_long(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
        #[cfg(target_pointer_width = "64")]
        {
            // SAFETY: `hwnd` is a live Win32 window handle returned by GPUI.
            unsafe { SetWindowLongPtrW(hwnd, index, value) }
        }
        #[cfg(target_pointer_width = "32")]
        {
            // SAFETY: `hwnd` is a live Win32 window handle returned by GPUI.
            unsafe { SetWindowLongW(hwnd, index, value as i32) as isize }
        }
    }

    /// Update `WS_SYSMENU` on `hwnd` so Windows 11 DWM does not render native
    /// caption glyphs behind our custom translucent title bar when the DWM
    /// frame is extended across the client area.
    fn sync_caption_glyph_suppression(hwnd: HWND, glass: bool) {
        let style = get_window_long(hwnd, GWL_STYLE) as u32;
        let updated =
            super::windows_backdrop_window_style(style, glass, WS_CAPTION.0, WS_SYSMENU.0);
        if updated == style {
            return;
        }
        set_window_long(hwnd, GWL_STYLE, updated as isize);
        // SAFETY: `hwnd` is a live Win32 window handle returned by GPUI;
        // `SWP_FRAMECHANGED` flushes the updated style bit to DWM without
        // moving, resizing, activating, or reordering the window.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOACTIVATE
                    | SWP_NOCOPYBITS
                    | SWP_NOMOVE
                    | SWP_NOOWNERZORDER
                    | SWP_NOREPOSITION
                    | SWP_NOSENDCHANGING
                    | SWP_NOSIZE
                    | SWP_NOZORDER,
            )
        };
    }

    /// Synchronize the Win32 DWM dark-mode frame polarity, client-area frame
    /// extension, and Desktop Acrylic system backdrop with Macros's active
    /// `liquid-glass` setting and dark/light theme.
    ///
    /// `gpui_ce_windows 0.3.0` collapses the non-client top caption in
    /// `WM_NCCALCSIZE` without calling `DwmExtendFrameIntoClientArea`, and
    /// derives `DWMWA_USE_IMMERSIVE_DARK_MODE` strictly from the Windows OS
    /// theme rather than the app theme. Extending the frame into the client
    /// area (`-1` margins), syncing `DWMWA_USE_IMMERSIVE_DARK_MODE` to `dark`,
    /// and selecting `DWMSBT_TRANSIENTWINDOW` (Desktop Acrylic) gives smooth,
    /// theme-accurate behind-the-window translucency matching macOS. We clear
    /// `WS_SYSMENU` before extending the frame so DWM does not composite its
    /// own native minimize/maximize/close glyphs behind our custom title-bar
    /// buttons.
    pub(super) fn sync_backdrop(window: &Window, glass: bool, dark: bool) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(win32.hwnd.get() as *mut std::ffi::c_void);

        let dark_mode = BOOL::from(dark);
        // SAFETY: `hwnd` is the live Win32 window handle returned by GPUI for
        // this open window, and `dark_mode` is a stack `BOOL` whose size matches
        // `DWMWA_USE_IMMERSIVE_DARK_MODE`.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_mode).cast(),
                std::mem::size_of::<BOOL>() as u32,
            )
        };

        if !supports_dwm_system_backdrop() {
            return;
        }

        if glass {
            // Strip `WS_SYSMENU` before extending the frame so DWM never paints
            // native caption glyphs behind our translucent title bar.
            sync_caption_glyph_suppression(hwnd, true);
        }

        let margins = if glass {
            MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            }
        } else {
            MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            }
        };
        // SAFETY: `hwnd` is a valid open window handle and `margins` is a valid
        // stack `MARGINS` struct read synchronously by DWM.
        let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };

        let backdrop: DWM_SYSTEMBACKDROP_TYPE = if glass {
            DWMSBT_TRANSIENTWINDOW
        } else {
            DWMSBT_NONE
        };
        // SAFETY: `hwnd` is a valid open window handle and `backdrop` is a
        // stack `DWM_SYSTEMBACKDROP_TYPE` matching `DWMWA_SYSTEMBACKDROP_TYPE`.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const backdrop).cast(),
                std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            )
        };

        if !glass {
            // Restore `WS_SYSMENU` once the extended frame is collapsed back to
            // zero so opaque windows keep the full Win32 system menu.
            sync_caption_glyph_suppression(hwnd, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_disabled_preserves_opaque_colors_and_appearance() {
        let base = crate::theme::rgb(0x18181a);
        assert_eq!(
            window_background_appearance(false),
            WindowBackgroundAppearance::Opaque
        );
        assert!(!uses_window_backdrop(false, None));
        assert!(!uses_window_backdrop(false, Some(1.0)));
        assert!(uses_window_backdrop(false, Some(0.5)));
        assert!(uses_window_backdrop(true, None));
        assert!(uses_window_backdrop(true, Some(1.0)));
        assert_eq!(frame_bg(base, false, None), base);
        assert_eq!(frame_bg(base, false, Some(1.0)), base);
        assert_eq!(sidebar_bg(base, false), base);
        assert_eq!(buffer_card_bg(base, false), base);
        assert_eq!(floating_bg(base, false), base);
    }

    #[test]
    fn glass_enabled_uses_platform_native_window_backdrop() {
        let appearance = window_background_appearance(true);
        #[cfg(target_os = "macos")]
        assert_eq!(appearance, WindowBackgroundAppearance::Transparent);
        #[cfg(target_os = "windows")]
        assert!(matches!(
            appearance,
            WindowBackgroundAppearance::MicaBackdrop | WindowBackgroundAppearance::Blurred
        ));
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        assert_eq!(appearance, WindowBackgroundAppearance::Blurred);
    }

    #[test]
    fn glass_enabled_applies_translucent_alphas_oklab_gradients_and_noise() {
        let dark = crate::theme::rgb(0x18181a);
        let light = crate::theme::rgb(0xfcfcfc);

        assert!(floating_bg(dark, true).alpha <= 0.64);
        assert!(floating_bg(dark, true).alpha >= 0.56);
        assert!(floating_bg(light, true).alpha <= 0.72);
        assert!(floating_bg(light, true).alpha >= 0.66);
        assert!(buffer_card_bg(dark, true).alpha >= 0.90);
        if has_native_window_backdrop() {
            assert!(frame_bg(dark, true, None).alpha < 1.0);
            assert!(frame_bg(light, true, None).alpha < 1.0);
            assert!(sidebar_bg(dark, true).alpha < 1.0);
        }
        #[cfg(target_os = "macos")]
        {
            assert!((frame_bg(dark, true, None).alpha - 0.62).abs() < 1e-5);
            assert!((frame_bg(light, true, None).alpha - 0.66).abs() < 1e-5);
        }
        #[cfg(target_os = "windows")]
        {
            assert!((frame_bg(dark, true, None).alpha - 0.62).abs() < 1e-5);
            assert!((frame_bg(light, true, None).alpha - 0.66).abs() < 1e-5);
            assert!(frame_bg(dark, true, None).lightness <= dark.lightness + 0.01);
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            assert!(
                frame_bg(dark, true, None).alpha >= 0.84 && frame_bg(dark, true, None).alpha < 0.93
            );
            assert!(
                frame_bg(light, true, None).alpha >= 0.86
                    && frame_bg(light, true, None).alpha < 0.95
            );
        }

        assert_eq!(
            frame_fill(dark, true, None).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            floating_fill(dark, true).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            pane_header_fill(dark, true).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            specular_rim_gradient(true, RimIntensity::Rest).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            specular_rim_gradient(true, RimIntensity::Hover).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            card_rim_gradient(true, RimIntensity::Active).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            card_rim_gradient(false, RimIntensity::Active).interpolation_space(),
            ColorSpace::Oklab
        );
        assert!(card_outer_border(true).alpha > 0.0 && card_outer_border(true).alpha < 1.0);
        assert!(card_outer_border(false).alpha > 0.0 && card_outer_border(false).alpha < 0.25);
        assert_eq!(
            pill_fill(dark, true, RimIntensity::Hover).interpolation_space(),
            ColorSpace::Oklab
        );
        let dark_accent = crate::theme::rgb(0x87c3ff);
        let light_accent = crate::theme::rgb(0x5c6370);
        let light_pill = crate::theme::rgb(0xf5f5f7);
        let dark_pill = crate::theme::rgb(0x3c3c40);
        assert_eq!(
            active_tab_fill(dark_pill, dark_accent, true, false).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            active_tab_fill(light_pill, light_accent, false, true).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            active_tab_rim_gradient(dark_accent, true, false).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            active_tab_rim_gradient(light_accent, false, true).interpolation_space(),
            ColorSpace::Oklab
        );
        assert_eq!(
            inactive_tab_hover_fill(dark_pill, true).interpolation_space(),
            ColorSpace::Oklab
        );
        assert!(!active_tab_shadows(dark_accent, true).is_empty());
        assert!(!active_tab_shadows(light_accent, false).is_empty());
        // Light-mode active tab surface is subtly cooler/tinted off pure white
        // so white-backed squircle icons retain crisp edge separation.
        let light_flat = active_tab_flat_bg(light_pill, light_accent, false);
        assert!(light_flat.lightness < light_pill.lightness - 0.02);
        assert!(light_flat.saturation > 0.05);
        // Dark-mode active tab surface picks up subtle accent saturation while
        // staying dark enough for light foreground text.
        let dark_flat = active_tab_flat_bg(dark_pill, dark_accent, true);
        assert!(dark_flat.saturation > 0.10);
        assert!(dark_flat.lightness < 0.45);
        assert!(active_tab_flat_border(light_accent, false).alpha > 0.25);
        assert!(active_tab_flat_border(dark_accent, true).alpha > 0.35);
        assert_eq!(
            interactive_row_hover_bg(dark, true).interpolation_space(),
            ColorSpace::Oklab
        );

        assert!(OVERLAY_BLUR >= px(28.));
        assert!(POPUP_BLUR >= px(28.));
        assert!(!floating_shadows(true).is_empty());
        assert!(!floating_shadows(false).is_empty());
        assert!(!card_shadows(true).is_empty());

        assert!(noise_render_image(true).is_some());
        assert!(noise_render_image(false).is_some());
    }

    #[test]
    fn title_bar_opacity_override_covers_full_range_with_and_without_glass() {
        let dark = crate::theme::rgb(0x242426);
        let light = crate::theme::rgb(0xececee);

        // With liquid-glass enabled, explicit override spans the full 0.0..=1.0
        // range (both below and above the platform default).
        assert!((frame_bg(dark, true, Some(0.0)).alpha - 0.0).abs() < 1e-5);
        assert!((frame_bg(dark, true, Some(0.35)).alpha - 0.35).abs() < 1e-5);
        assert!((frame_bg(dark, true, Some(0.92)).alpha - 0.92).abs() < 1e-5);
        assert!((frame_bg(dark, true, Some(1.0)).alpha - 1.0).abs() < 1e-5);
        assert!((frame_bg(light, true, Some(0.95)).alpha - 0.95).abs() < 1e-5);
        assert_eq!(
            frame_fill(dark, true, Some(0.85)).interpolation_space(),
            ColorSpace::Oklab
        );

        // Out-of-range overrides clamp safely to 0.0..=1.0.
        assert!((frame_bg(dark, true, Some(-0.5)).alpha - 0.0).abs() < 1e-5);
        assert!((frame_bg(dark, true, Some(1.5)).alpha - 1.0).abs() < 1e-5);

        // With liquid-glass disabled, < 1.0 applies flat translucency when the
        // platform has a native window backdrop; >= 1.0 stays fully opaque.
        if has_native_window_backdrop() {
            assert!((frame_bg(dark, false, Some(0.4)).alpha - 0.4).abs() < 1e-5);
            assert!((frame_bg(dark, false, Some(0.0)).alpha - 0.0).abs() < 1e-5);
        }
        assert!((frame_bg(dark, false, Some(1.0)).alpha - 1.0).abs() < 1e-5);
        assert_eq!(frame_bg(dark, false, None), dark);
    }

    #[test]
    fn windows_backdrop_window_style_suppresses_sysmenu_only_while_extended() {
        const WS_CAPTION: u32 = 0x00C0_0000;
        const WS_SYSMENU: u32 = 0x0008_0000;
        const WS_THICKFRAME: u32 = 0x0004_0000;
        const WS_MINIMIZEBOX: u32 = 0x0002_0000;
        const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;

        let normal =
            WS_VISIBLE | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;

        // Extended DWM frame (glass = true): clears WS_SYSMENU so DWM does not
        // draw native caption glyphs behind our custom title bar, while keeping
        // WS_CAPTION, WS_THICKFRAME, and min/max box flags intact.
        let glass_style = windows_backdrop_window_style(normal, true, WS_CAPTION, WS_SYSMENU);
        assert_eq!(glass_style & WS_SYSMENU, 0);
        assert_eq!(
            glass_style,
            WS_VISIBLE | WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
        );
        // Idempotent when already suppressed.
        assert_eq!(
            windows_backdrop_window_style(glass_style, true, WS_CAPTION, WS_SYSMENU),
            glass_style
        );

        // Opaque mode (glass = false): restores WS_SYSMENU cleanly.
        assert_eq!(
            windows_backdrop_window_style(glass_style, false, WS_CAPTION, WS_SYSMENU),
            normal
        );

        // Fullscreen windows have WS_CAPTION stripped by GPUI and must never
        // have WS_SYSMENU modified or re-added.
        let fullscreen = WS_VISIBLE;
        assert_eq!(
            windows_backdrop_window_style(fullscreen, true, WS_CAPTION, WS_SYSMENU),
            fullscreen
        );
        assert_eq!(
            windows_backdrop_window_style(fullscreen, false, WS_CAPTION, WS_SYSMENU),
            fullscreen
        );
    }

    #[gpui::test]
    fn liquid_glass_panels_and_scrolled_header_render_cleanly(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            crate::workspace::Workspace::new(editor, cx)
        });
        vcx.run_until_parked();

        // Insert enough lines and jump to EOF so the buffer scrolls past line 1
        // and exercises the overlaid frosted pane header bleed path.
        let editor = ws.read_with(vcx, |w, _| w.editor());
        editor.update(vcx, |ed, cx| {
            let text: String = (1..=120).map(|i| format!("line {i}\\n")).collect();
            ed.run_script_blocking(&format!("(insert \"{text}\")"), cx);
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Exercise floating frosted Helm overlay over the live scrolled editor.
        editor.update(vcx, |ed, cx| {
            ed.run_scheme_command("execute-extended-command", cx);
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Toggle liquid-glass off and back on live without panicking.
        vcx.update(|_, cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "liquid-glass".into(),
                crate::settings::OptionValue::Bool(false),
            );
        });
        vcx.refresh().unwrap();
        vcx.update(|_, cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "liquid-glass".into(),
                crate::settings::OptionValue::Bool(true),
            );
        });
        // Exercise live title-bar-opacity changes (both with liquid-glass on and off).
        vcx.update(|_, cx| {
            let s = cx.global_mut::<crate::settings::Settings>();
            s.set(
                "title-bar-opacity".into(),
                crate::settings::OptionValue::Float(0.9),
            );
        });
        vcx.refresh().unwrap();
        vcx.update(|_, cx| {
            let s = cx.global_mut::<crate::settings::Settings>();
            s.set(
                "liquid-glass".into(),
                crate::settings::OptionValue::Bool(false),
            );
            s.set(
                "title-bar-opacity".into(),
                crate::settings::OptionValue::Float(0.5),
            );
        });
        vcx.refresh().unwrap();
        vcx.update(|_, cx| {
            let s = cx.global_mut::<crate::settings::Settings>();
            s.set(
                "liquid-glass".into(),
                crate::settings::OptionValue::Bool(true),
            );
            s.set(
                "title-bar-opacity".into(),
                crate::settings::OptionValue::Bool(false),
            );
        });
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Scheme round-trip: `(set-option "title-bar-opacity" …)` drives live
        // rendering and resets cleanly via `#f` / `"auto"`.
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(set-option \"title-bar-opacity\" 0.85)", cx);
        });
        vcx.refresh().unwrap();
        vcx.update(|_, cx| {
            let opacity = cx.global::<crate::settings::Settings>().title_bar_opacity();
            assert!((opacity.unwrap() - 0.85).abs() < 1e-5);
        });
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(set-option \"title-bar-opacity\" #f)", cx);
        });
        vcx.refresh().unwrap();
        vcx.update(|_, cx| {
            assert_eq!(
                cx.global::<crate::settings::Settings>().title_bar_opacity(),
                None
            );
        });
    }
}
