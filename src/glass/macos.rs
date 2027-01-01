//! Native macOS Liquid Glass / vibrancy window backdrop.

use gpui::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, Bool};
use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSUserInterfaceItemIdentification, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowOrderingMode,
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
