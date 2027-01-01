//! Windows-specific window integration.
//!
//! The three appearance materials are DWM system backdrops. When Windows has
//! none (before Windows 11 22H2) the window is painted opaque instead of
//! showing an unblurred transparent window.

use crate::theme::Accent;
use backitup_core::WindowMaterial;
use eframe::egui::Color32;

/// Ask Windows for the backdrop and report whether it was accepted. Called only
/// when the requested material or light/dark mode changes, not every frame.
pub fn apply_window_material(frame: &eframe::Frame, material: WindowMaterial, dark: bool) -> bool {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = frame.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return false;
        };
        apply_dwm_material(win32.hwnd.get(), material, dark)
    }
    #[cfg(not(windows))]
    {
        let _ = (frame, material, dark);
        false
    }
}

#[cfg(windows)]
fn apply_dwm_material(hwnd: isize, material: WindowMaterial, dark: bool) -> bool {
    use std::ffi::c_void;

    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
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
    const DWMSBT_MAINWINDOW: u32 = 2;
    const DWMSBT_TRANSIENTWINDOW: u32 = 3;

    let backdrop = match material {
        // No backdrop to show: the app paints the whole window itself.
        WindowMaterial::Solid => {
            let _ = set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE);
            return false;
        }
        WindowMaterial::Mica => DWMSBT_MAINWINDOW,
        WindowMaterial::Acrylic | WindowMaterial::Glass => DWMSBT_TRANSIENTWINDOW,
    };
    if !set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop) {
        return false;
    }
    // The window has no system frame, so the backdrop only fills it once the
    // frame is extended over the whole client area.
    let margins = Margins {
        left: -1,
        right: -1,
        top: -1,
        bottom: -1,
    };
    // SAFETY: `margins` outlives the synchronous call.
    unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) == 0 }
}

/// Extending the frame for the backdrop also makes Windows draw its own caption
/// buttons behind ours. Dropping the system menu style removes them. The window
/// library puts the style back after some state changes, so check every frame.
pub fn hide_system_buttons(frame: &eframe::Frame) {
    if let Some(hwnd) = window_of(frame) {
        remove_system_menu(hwnd);
    }
}

fn remove_system_menu(hwnd: isize) {
    #[cfg(windows)]
    {
        const GWL_STYLE: i32 = -16;
        const WS_SYSMENU: isize = 0x0008_0000;
        // SAFETY: `hwnd` is a live window of this process.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            if style & WS_SYSMENU != 0 {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !WS_SYSMENU);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
    }
}

/// One of this program's smaller windows, found by its title. The window
/// library gives no handle for them.
pub fn own_window(title: &str) -> Option<isize> {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn FindWindowExW(
                parent: isize,
                after: isize,
                class: *const u16,
                title: *const u16,
            ) -> isize;
            fn GetWindowThreadProcessId(window: isize, process: *mut u32) -> u32;
        }
        let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let mut window = 0;
        loop {
            // SAFETY: the title is NUL-terminated and outlives both calls.
            let mut process = 0;
            unsafe {
                window = FindWindowExW(0, window, std::ptr::null(), title.as_ptr());
                if window == 0 {
                    return None;
                }
                GetWindowThreadProcessId(window, &mut process);
            }
            if process == std::process::id() {
                return Some(window);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        None
    }
}

/// The main window's corners and backdrop, for a smaller window.
pub fn style_small_window(hwnd: isize, material: WindowMaterial, dark: bool) {
    #[cfg(windows)]
    apply_dwm_material(hwnd, material, dark);
    #[cfg(not(windows))]
    let _ = (material, dark);
    remove_system_menu(hwnd);
}

/// Puts the window away in the notification area and brings it back.
///
/// A hidden window is never asked to redraw, so the app would stop: no tray
/// clicks, no job results. It is therefore moved off screen and taken out of
/// the taskbar instead.
#[derive(Default)]
pub struct Stash {
    #[cfg(windows)]
    saved: Option<([u32; 3], [i32; 8], isize)>,
    hidden: bool,
}

impl Stash {
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    pub fn hide(&mut self, frame: &eframe::Frame) {
        if self.hidden {
            return;
        }
        self.hidden = true;
        #[cfg(windows)]
        if let Some(hwnd) = window_of(frame) {
            // SAFETY: `hwnd` is the live window of this app, and the structures
            // match WINDOWPLACEMENT: length, flags, showCmd, two points, a rect.
            unsafe {
                let mut placement = Placement {
                    head: [std::mem::size_of::<Placement>() as u32, 0, 0],
                    body: [0; 8],
                };
                GetWindowPlacement(hwnd, &mut placement);
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                self.saved = Some((placement.head, placement.body, style));
                park(hwnd, style);
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
    }

    /// Windows that start out hidden are shown once their first frame is
    /// drawn, which puts the taskbar button back. Take it away again.
    pub fn keep_hidden(&mut self, frame: &eframe::Frame) {
        if !self.hidden {
            return;
        }
        #[cfg(windows)]
        if let Some(hwnd) = window_of(frame) {
            // SAFETY: `hwnd` is the live window of this app.
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                if IsWindowVisible(hwnd) != 0 && style & WS_EX_APPWINDOW != 0 {
                    if let Some(saved) = &mut self.saved {
                        saved.2 = style;
                    }
                    park(hwnd, style);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
    }

    pub fn show(&mut self, frame: &eframe::Frame) {
        #[cfg(windows)]
        if let Some(hwnd) = window_of(frame) {
            // SAFETY: as in `hide`; the values were read from this window.
            unsafe {
                if let Some((mut head, body, style)) = self.saved.take() {
                    // Minimized when put away: bring back the size it had.
                    if head[2] == SW_SHOWMINIMIZED {
                        head[2] = if head[1] & WPF_RESTORE_TO_MAXIMIZED != 0 {
                            SW_SHOWMAXIMIZED
                        } else {
                            SW_SHOWNORMAL
                        };
                    }
                    ShowWindow(hwnd, SW_HIDE);
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
                    SetWindowPlacement(hwnd, &Placement { head, body });
                }
                SetForegroundWindow(hwnd);
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
        self.hidden = false;
    }
}

/// Move a window off screen and out of the taskbar.
///
/// # Safety
/// `hwnd` must be a live window of this process.
#[cfg(windows)]
unsafe fn park(hwnd: isize, style: isize) {
    ShowWindow(hwnd, SW_HIDE);
    SetWindowLongPtrW(
        hwnd,
        GWL_EXSTYLE,
        (style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW,
    );
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    SetWindowPos(hwnd, 0, -32000, -32000, 0, 0, SWP_KEEP_SIZE_ORDER_FOCUS);
}

#[cfg(windows)]
#[repr(C)]
struct Placement {
    head: [u32; 3],
    body: [i32; 8],
}

#[cfg(windows)]
const GWL_EXSTYLE: i32 = -20;
#[cfg(windows)]
const WS_EX_TOOLWINDOW: isize = 0x80;
#[cfg(windows)]
const WS_EX_APPWINDOW: isize = 0x4_0000;
#[cfg(windows)]
const SW_HIDE: i32 = 0;
#[cfg(windows)]
const SW_SHOWNOACTIVATE: i32 = 4;
#[cfg(windows)]
const SW_SHOWNORMAL: u32 = 1;
#[cfg(windows)]
const SW_SHOWMINIMIZED: u32 = 2;
#[cfg(windows)]
const SW_SHOWMAXIMIZED: u32 = 3;
#[cfg(windows)]
const WPF_RESTORE_TO_MAXIMIZED: u32 = 2;
#[cfg(windows)]
const SWP_KEEP_SIZE_ORDER_FOCUS: u32 = 0x1 | 0x4 | 0x10;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn GetWindowPlacement(hwnd: isize, placement: *mut Placement) -> i32;
    fn SetWindowPlacement(hwnd: isize, placement: *const Placement) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32)
        -> i32;
    fn ShowWindow(hwnd: isize, command: i32) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
}

#[cfg(not(windows))]
pub fn window_of(_frame: &eframe::Frame) -> Option<isize> {
    None
}

#[cfg(windows)]
pub fn window_of(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Open a folder or file the way double-clicking it would.
pub fn open_path(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                verb: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show: i32,
            ) -> isize;
        }
        const SW_SHOWNORMAL: i32 = 1;
        let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
        let verb = wide("open".as_ref());
        // Windows wants backslashes here.
        let file = wide(path.display().to_string().replace('/', "\\").as_ref());
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let result = unsafe {
            ShellExecuteW(
                0,
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values of 32 and below are error codes.
        if result > 32 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(drop)
    }
}

/// The user's Windows accent colour, in the shades Windows itself uses on dark
/// and light surfaces.
pub fn accent_colors() -> Option<Accent> {
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn RegGetValueW(
                key: isize,
                subkey: *const u16,
                value: *const u16,
                flags: u32,
                kind: *mut u32,
                data: *mut u8,
                size: *mut u32,
            ) -> i32;
        }
        // Predefined handles are sign-extended 32-bit values.
        const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
        const RRF_RT_REG_BINARY: u32 = 0x08;
        let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
        let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent");
        let value = wide("AccentPalette");
        // Eight RGBA entries, lightest first.
        let mut data = [0u8; 32];
        let mut size = data.len() as u32;
        // SAFETY: the strings are NUL-terminated and `size` matches `data`.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_BINARY,
                std::ptr::null_mut(),
                data.as_mut_ptr(),
                &mut size,
            )
        };
        if status != 0 || size != 32 {
            return None;
        }
        let shade = |index: usize| {
            let at = index * 4;
            Color32::from_rgb(data[at], data[at + 1], data[at + 2])
        };
        Some(Accent {
            on_dark: shade(1),
            on_light: shade(4),
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Close the console that Windows creates for a console-subsystem executable
/// when it is launched from a shortcut/Explorer rather than from a terminal.
///
/// `GetConsoleProcessList` returns one entry when this process owns its own
/// console and two or more when it shares the terminal's console. We only hide
/// the former, so running `backitup` from a terminal keeps its output.
pub fn hide_private_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleProcessList(process_list: *mut u32, count: u32) -> u32;
            fn FreeConsole() -> i32;
            fn SetStdHandle(which: u32, handle: isize) -> i32;
        }
        let mut processes = [0u32; 2];
        // SAFETY: the buffer holds two entries, the documented minimum needed
        // to distinguish a private console from a shared terminal console.
        let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) };
        if count == 1 {
            // Letting go of the console closes its window. Hiding it is not
            // enough: Windows Terminal ignores that and stays on screen.
            // SAFETY: no arguments; output written afterwards is discarded.
            unsafe {
                FreeConsole();
                // The console's handles are dead now, and every program
                // started later would be handed them and fail to start.
                // Input, output, error.
                for which in [-10i32, -11, -12] {
                    SetStdHandle(which as u32, 0);
                }
            }
        }
    }
}

/// Whether a process with this id is still running.
pub fn process_running(id: u32) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, id: u32) -> isize;
            fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        const QUERY_LIMITED: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: the handle is checked before use and closed once.
        unsafe {
            let process = OpenProcess(QUERY_LIMITED, 0, id);
            if process == 0 {
                return false;
            }
            let mut code = 0;
            let running = GetExitCodeProcess(process, &mut code) != 0 && code == STILL_ACTIVE;
            CloseHandle(process);
            running
        }
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        true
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
