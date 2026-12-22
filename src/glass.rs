//! Cross-platform Liquid Glass design system for Macros.
//!
//! Combines `gpui-ce`'s cross-platform GPU backdrop blur (`backdrop_blur` /
//! `paint_backdrop_filter` on Metal, wgpu/Vulkan, and DirectX), Apple-style
//! continuous squircle corners (`rounded_smoothing_ios`), layered specular rim
//! highlights, and OS-native window backdrop translucency (macOS vibrancy,
//! Windows 11 Mica, Linux compositor transparency).
//!
//! Controlled live by the `liquid-glass` option (default `#t`), toggleable from
//! Settings → Appearance or `(set-option "liquid-glass" #f)` in `init.scm`.

use gpui::{
    Background, BoxShadow, ColorExt, Hsla, Pixels, Window, WindowBackgroundAppearance,
    WindowOptions, linear_color_stop, linear_gradient, px,
};

/// Blur radius (logical px) for floating overlays: dropdown menus, completion
/// popups, Helm panels, and transient menus.
pub const OVERLAY_BLUR: Pixels = px(20.);

/// Blur radius (logical px) for in-buffer canvas completion popups.
pub const POPUP_BLUR: Pixels = px(16.);

/// Apple continuous squircle corner smoothing (`0.6`, matching iOS/macOS).
pub const SQUIRCLE: f32 = 0.6;

/// Target OS-level [`WindowBackgroundAppearance`] when `liquid-glass` is `on`.
///
/// Note: `gpui_ce_macos 0.3.0`'s `MacosWindowBackground::Blurred` triggers a
/// non-unwinding `objc2` encoding panic in `blurred_view_update_layer` under
/// debug builds (`setBackgroundColor: NIL` passes `id` for `CGColorRef`). Keep
/// macOS windows `Opaque` and render our cross-platform Liquid Glass ambient
/// chrome + GPU `backdrop_blur` overlays inside GPUI so all OSes stay stable
/// and visually consistent.
pub fn window_background_appearance(glass: bool) -> WindowBackgroundAppearance {
    if !glass {
        return WindowBackgroundAppearance::Opaque;
    }
    #[cfg(target_os = "windows")]
    {
        WindowBackgroundAppearance::MicaBackdrop
    }
    #[cfg(not(target_os = "windows"))]
    {
        WindowBackgroundAppearance::Opaque
    }
}

/// Configure [`WindowOptions`] platform background fields at window creation
/// time so the first frame opens with the right backdrop appearance.
pub fn configure_window_options(opts: &mut WindowOptions, glass: bool) {
    #[cfg(target_os = "macos")]
    {
        let _ = glass;
        opts.macos_window_background = gpui::MacosWindowBackground::Opaque;
    }
    #[cfg(target_os = "windows")]
    {
        opts.windows_window_background = if glass {
            gpui::WindowsWindowBackground::MicaBackdrop
        } else {
            gpui::WindowsWindowBackground::Opaque
        };
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let _ = glass;
        opts.linux_window_background = gpui::LinuxWindowBackground::Opaque;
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

/// Apply the current `liquid-glass` backdrop mode live to an open [`Window`].
pub fn apply_window_background(window: &Window, glass: bool) {
    window.set_background_appearance(window_background_appearance(glass));
}

/// Whether `color` represents a dark theme surface.
pub fn is_dark(color: Hsla) -> bool {
    color.lightness < 0.5
}

/// Outer window chrome / title-bar fill.
///
/// On Windows 11, translucent alpha lets DWM Mica softly breathe through. On
/// macOS and Linux (opaque window surface), a gentle angled sheen gradient
/// creates ambient Liquid Glass depth behind the elevated buffer cards and
/// frosted floating overlays.
pub fn frame_fill(base: Hsla, glass: bool) -> Background {
    if !glass {
        return base.into();
    }
    let dark = is_dark(base);
    let alpha = if cfg!(target_os = "windows") {
        if dark { 0.74 } else { 0.78 }
    } else {
        1.0
    };
    let mut top = base.opacity(alpha);
    let mut bottom = base.opacity(alpha);
    if dark {
        top.lightness = (top.lightness + 0.032).min(1.0);
        bottom.lightness = (bottom.lightness - 0.018).max(0.0);
    } else {
        top.lightness = (top.lightness + 0.025).min(1.0);
        bottom.lightness = (bottom.lightness - 0.028).max(0.0);
    }
    linear_gradient(
        165.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

/// Outer window chrome / title-bar color (solid/translucent variant for color
/// calculations and Settings title bar).
pub fn frame_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let dark = is_dark(base);
    let mut c = base;
    if dark {
        c.lightness = (c.lightness + 0.02).min(1.0);
    } else {
        c.lightness = (c.lightness + 0.012).min(1.0);
    }
    if cfg!(target_os = "windows") {
        c.opacity(if dark { 0.74 } else { 0.78 })
    } else {
        c
    }
}

/// Translucent/sheened tint for the Settings sidebar.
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
    if cfg!(target_os = "windows") {
        c.opacity(if dark { 0.68 } else { 0.72 })
    } else {
        c
    }
}

/// Inset editor buffer card background: keeps code razor-sharp while allowing
/// a subtle hint of ambient depth behind the card.
pub fn buffer_card_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let alpha = if is_dark(base) { 0.94 } else { 0.95 };
    base.opacity(alpha)
}

/// Translucent fill color for floating overlays paired with `backdrop_blur`
/// (dropdown menus, Helm panel, transient popups, completion popups).
pub fn floating_bg(base: Hsla, glass: bool) -> Hsla {
    if !glass {
        return base;
    }
    let alpha = if is_dark(base) { 0.74 } else { 0.80 };
    base.opacity(alpha)
}

/// Specular vertical sheen gradient for floating frosted-glass surfaces.
pub fn floating_fill(base: Hsla, glass: bool) -> Background {
    if !glass {
        return base.into();
    }
    let dark = is_dark(base);
    let mut top = floating_bg(base, true);
    let mut bottom = floating_bg(base, true);
    if dark {
        top.lightness = (top.lightness + 0.045).min(1.0);
        bottom.lightness = (bottom.lightness - 0.015).max(0.0);
    } else {
        top.lightness = (top.lightness + 0.035).min(1.0);
        bottom.lightness = (bottom.lightness - 0.02).max(0.0);
    }
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

/// Translucent card surface fill for Settings section cards.
pub fn card_fill(base: Hsla, glass: bool) -> Background {
    if !glass {
        return base.into();
    }
    let dark = is_dark(base);
    let alpha = if dark { 0.76 } else { 0.82 };
    let mut top = base.opacity(alpha);
    let mut bottom = base.opacity(alpha);
    if dark {
        top.lightness = (top.lightness + 0.025).min(1.0);
        bottom.lightness = (bottom.lightness - 0.008).max(0.0);
    } else {
        top.lightness = (top.lightness + 0.02).min(1.0);
        bottom.lightness = (bottom.lightness - 0.01).max(0.0);
    }
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

/// Specular glass border for floating overlays and elevated panels.
pub fn floating_border(dark: bool, fallback: Hsla, glass: bool) -> Hsla {
    if !glass {
        return fallback;
    }
    if dark {
        gpui::white().opacity(0.20)
    } else {
        gpui::black().opacity(0.12)
    }
}

/// Multi-layer Liquid Glass elevation & specular rim shadow stack for floating
/// overlays (dropdowns, Helm panel, transient menus).
pub fn floating_shadows(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            // Deep ambient float shadow.
            BoxShadow::new(px(0.), px(10.), gpui::black().opacity(0.48)).blur_radius(px(26.)),
            // Crisp contact shadow.
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.32)).blur_radius(px(6.)),
            // Soft inner luminous glass rim around all four edges.
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.12))
                .blur_radius(px(9.))
                .inset(),
            // Sharp specular top catchlight.
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.22))
                .blur_radius(px(1.))
                .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(10.), gpui::black().opacity(0.14)).blur_radius(px(24.)),
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.07)).blur_radius(px(5.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.85))
                .blur_radius(px(8.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.95))
                .blur_radius(px(1.))
                .inset(),
        ]
    }
}

/// Subtle Liquid Glass elevation & top specular catchlight for cards (Settings
/// cards and inset buffer cards).
pub fn card_shadows(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.28)).blur_radius(px(8.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.07))
                .blur_radius(px(6.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.14))
                .blur_radius(px(1.))
                .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.06)).blur_radius(px(8.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.75))
                .blur_radius(px(5.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.95))
                .blur_radius(px(1.))
                .inset(),
        ]
    }
}

/// Capsule / pill sheen fill (shared by title-bar pills, Settings active nav
/// pills, and elevated interactive buttons).
pub fn pill_fill(base: Hsla, dark: bool) -> Background {
    let mut top = base;
    let mut bottom = base;
    if dark {
        top.lightness = (base.lightness + 0.04).min(1.0);
        bottom.lightness = (base.lightness - 0.015).max(0.0);
    } else {
        top.lightness = (base.lightness + 0.035).min(1.0);
        bottom.lightness = (base.lightness - 0.025).max(0.0);
    }
    linear_gradient(
        180.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

/// Capsule / pill specular rim & contact shadow stack.
pub fn pill_shadows(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.35)).blur_radius(px(4.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.14))
                .blur_radius(px(7.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.18))
                .blur_radius(px(1.))
                .inset(),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.08)).blur_radius(px(3.)),
            BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.78))
                .blur_radius(px(6.))
                .inset(),
            BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.92))
                .blur_radius(px(1.))
                .inset(),
        ]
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
        assert_eq!(frame_bg(base, false), base);
        assert_eq!(sidebar_bg(base, false), base);
        assert_eq!(buffer_card_bg(base, false), base);
        assert_eq!(floating_bg(base, false), base);
    }

    #[test]
    fn glass_enabled_applies_translucent_alphas_for_dark_and_light() {
        let dark = crate::theme::rgb(0x18181a);
        let light = crate::theme::rgb(0xfcfcfc);
        assert!(floating_bg(dark, true).alpha < 0.85);
        assert!(floating_bg(light, true).alpha < 0.85);
        assert!(buffer_card_bg(dark, true).alpha >= 0.90);
        assert!(!floating_shadows(true).is_empty());
        assert!(!floating_shadows(false).is_empty());
        assert!(!card_shadows(true).is_empty());
        assert!(!pill_shadows(true).is_empty());
        let _ = frame_fill(dark, true);
        let _ = frame_bg(light, true);
        let _ = sidebar_bg(dark, true);
    }
}
