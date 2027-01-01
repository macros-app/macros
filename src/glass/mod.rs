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

mod cards;
#[cfg(target_os = "macos")]
mod macos;
mod noise;
mod style;
#[cfg(target_os = "windows")]
mod windows;

pub use cards::*;
pub use noise::*;
pub use style::*;

use gpui::{Pixels, Window, WindowBackgroundAppearance, WindowOptions, px};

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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::ColorSpace;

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
