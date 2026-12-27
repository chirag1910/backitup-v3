//! Windows-specific window integration.
//!
//! The three appearance materials are implemented with DWM system backdrops
//! where Windows offers them. When Windows rejects a backdrop (for example an
//! older Windows 10 build), the caller falls back to the opaque Solid palette
//! instead of showing an unblurred transparent window.

use backitup_core::WindowMaterial;

/// Apply the requested material to the running window and return the material
/// that was actually accepted. Called only when the requested material or
/// light/dark mode changes, not every frame.
pub fn apply_window_material(
    frame: &eframe::Frame,
    material: WindowMaterial,
    dark: bool,
) -> WindowMaterial {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = frame.window_handle() else {
            return WindowMaterial::Solid;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return WindowMaterial::Solid;
        };
        apply_dwm_material(win32.hwnd.get(), material, dark)
    }
    #[cfg(not(windows))]
    {
        let _ = (frame, dark);
        // Keep the palette choice for non-Windows development; the translucent
        // DWM surface itself is only available on Windows.
        material
    }
}

#[cfg(windows)]
fn apply_dwm_material(hwnd: isize, material: WindowMaterial, dark: bool) -> WindowMaterial {
    use std::ffi::c_void;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            attribute: u32,
            value: *const c_void,
            size: u32,
        ) -> i32;
    }

    fn set(hwnd: isize, attribute: u32, value: u32) -> bool {
        // SAFETY: `value` points to a valid u32 for the duration of the call,
        // and DWM copies the attribute value synchronously.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&value as *const u32).cast::<std::ffi::c_void>(),
                std::mem::size_of::<u32>() as u32,
            ) == 0
        }
    }

    // DWMWA_USE_IMMERSIVE_DARK_MODE. Older Windows 10 builds used attribute
    // 19; failure here is harmless because our own UI paints its own colors.
    let _ = set(hwnd, 20, u32::from(dark));
    // Rounded window corners where supported (Windows 11).
    let _ = set(hwnd, 33, 2);

    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMSBT_NONE: u32 = 1;
    const DWMSBT_TRANSIENTWINDOW: u32 = 3;
    const DWMSBT_TABBEDWINDOW: u32 = 4;

    let backdrop = match material {
        WindowMaterial::Solid => DWMSBT_NONE,
        WindowMaterial::MicaAlt => DWMSBT_TABBEDWINDOW,
        WindowMaterial::Glass => DWMSBT_TRANSIENTWINDOW,
    };
    if set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop) {
        material
    } else if material != WindowMaterial::Solid {
        let _ = set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE);
        WindowMaterial::Solid
    } else {
        WindowMaterial::Solid
    }
}

/// Hide the console that Windows creates for a console-subsystem executable
/// when it is launched from a shortcut/Explorer rather than from a terminal.
///
/// `GetConsoleProcessList` returns one entry when this process owns its own
/// console and two or more when it shares the terminal's console. We only hide
/// the former, so running `backitup` from a terminal keeps its output.
pub fn hide_private_console() {
    #[cfg(windows)]
    {
        use std::ffi::c_void;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleProcessList(process_list: *mut u32, count: u32) -> u32;
            fn GetConsoleWindow() -> *mut c_void;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn ShowWindow(hwnd: *mut c_void, command: i32) -> i32;
        }
        const SW_HIDE: i32 = 0;
        let mut processes = [0u32; 2];
        // SAFETY: the buffer holds two entries, the documented minimum needed
        // to distinguish a private console from a shared terminal console.
        let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) };
        if count == 1 {
            let window = unsafe { GetConsoleWindow() };
            if !window.is_null() {
                unsafe {
                    ShowWindow(window, SW_HIDE);
                }
            }
        }
    }
}

/// Give Windows a stable application identity for toast notifications and
/// taskbar grouping. The installer creates a Start Menu shortcut carrying the
/// same AppUserModelID, which Windows requires for reliable toast attribution.
pub fn set_process_app_user_model_id(app_id: &str) {
    #[cfg(windows)]
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
        }

        ONCE.call_once(|| {
            let wide: Vec<u16> = app_id.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a valid NUL-terminated UTF-16 string for the
            // duration of the call. Failure only affects notification
            // attribution, never backup behaviour.
            unsafe {
                let _ = SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = app_id;
    }
}
