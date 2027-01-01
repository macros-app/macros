//! Native Windows DWM Desktop Acrylic window backdrop.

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
    let updated = super::windows_backdrop_window_style(style, glass, WS_CAPTION.0, WS_SYSMENU.0);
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
