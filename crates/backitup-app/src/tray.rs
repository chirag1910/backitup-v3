//! The notification-area icon, on a thread of its own. Its menu runs a message
//! loop of Windows' own while it is open, which left the window's thread
//! spinning when it shared one, so Exit was never seen.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::Context;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// How long the window has to react to Exit before the program ends anyway.
const EXIT_PATIENCE: Duration = Duration::from_secs(5);

pub(crate) enum Asked {
    /// The icon was clicked.
    Toggle,
    Show,
    Exit,
}

pub(crate) struct Tray {
    asked: Receiver<Asked>,
    /// Set once the window has taken in the last Exit.
    heard: Arc<AtomicBool>,
    /// What the icon says when pointed at.
    status: Arc<Mutex<String>>,
    thread: u32,
}

impl Tray {
    pub(crate) fn start(ctx: &Context) -> Option<Self> {
        let (tx, asked) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let heard = Arc::new(AtomicBool::new(true));

        let ctx_click = ctx.clone();
        let tx_click = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tx_click.send(Asked::Toggle);
                ctx_click.request_repaint();
            }
        }));
        let ctx_menu = ctx.clone();
        let heard_menu = Arc::clone(&heard);
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let asked = match event.id.0.as_str() {
                "backitup-show" => Asked::Show,
                "backitup-exit" => {
                    end_if_unheard(Arc::clone(&heard_menu));
                    Asked::Exit
                }
                _ => return,
            };
            let _ = tx.send(asked);
            ctx_menu.request_repaint();
        })));

        let status = Arc::new(Mutex::new(String::new()));
        let shown = Arc::clone(&status);
        std::thread::Builder::new()
            .name("backitup-tray".into())
            .spawn(move || {
                let icon = create_icon();
                let _ = ready.send(icon.is_some().then(current_thread));
                if let Some(icon) = icon {
                    run_messages(|| {
                        let text = shown.lock().map(|text| text.clone()).unwrap_or_default();
                        let _ = icon.set_tooltip(Some(text));
                    });
                }
            })
            .ok()?;
        let thread = started.recv().ok()??;
        Some(Self {
            asked,
            heard,
            status,
            thread,
        })
    }

    pub(crate) fn set_status(&self, text: String) {
        match self.status.lock() {
            Ok(mut status) if *status != text => *status = text,
            _ => return,
        }
        wake(self.thread);
    }

    pub(crate) fn next(&self) -> Option<Asked> {
        let asked = self.asked.try_recv().ok()?;
        if matches!(asked, Asked::Exit) {
            self.heard.store(true, Ordering::SeqCst);
        }
        Some(asked)
    }
}

impl Drop for Tray {
    /// Ask the thread to take the icon away, and give it a moment to.
    fn drop(&mut self) {
        stop_messages(self.thread);
    }
}

/// A stuck window must not keep the program running after Exit.
fn end_if_unheard(heard: Arc<AtomicBool>) {
    heard.store(false, Ordering::SeqCst);
    std::thread::spawn(move || {
        std::thread::sleep(EXIT_PATIENCE);
        if !heard.load(Ordering::SeqCst) {
            std::process::exit(0);
        }
    });
}

fn create_icon() -> Option<TrayIcon> {
    let menu = Menu::new();
    let show = MenuItem::with_id("backitup-show", "Open BackItUp", true, None);
    let separator = PredefinedMenuItem::separator();
    let exit = MenuItem::with_id("backitup-exit", "Exit", true, None);
    menu.append_items(&[&show, &separator, &exit]).ok()?;

    let source = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .ok()?
        .to_rgba8();
    let resized = image::imageops::resize(&source, 32, 32, image::imageops::FilterType::Lanczos3);
    let icon = tray_icon::Icon::from_rgba(resized.into_raw(), 32, 32).ok()?;
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("BackItUp")
        .with_icon(icon)
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

#[cfg(windows)]
#[repr(C)]
struct Message {
    window: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: [i32; 2],
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetMessageW(message: *mut Message, window: isize, first: u32, last: u32) -> i32;
    fn TranslateMessage(message: *const Message) -> i32;
    fn DispatchMessageW(message: *const Message) -> isize;
    fn PostThreadMessageW(thread: u32, message: u32, wparam: usize, lparam: isize) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

fn current_thread() -> u32 {
    #[cfg(windows)]
    // SAFETY: takes no arguments.
    unsafe {
        GetCurrentThreadId()
    }
    #[cfg(not(windows))]
    0
}

/// Serve the icon until asked to stop. Returning drops it. `woken` runs when
/// there is something new for the icon to show.
fn run_messages(mut woken: impl FnMut()) {
    #[cfg(windows)]
    {
        // SAFETY: a zeroed MSG is valid, and each one is filled before use.
        unsafe {
            let mut message: Message = std::mem::zeroed();
            while GetMessageW(&mut message, 0, 0, 0) > 0 {
                if message.window == 0 && message.message == WM_WAKE {
                    woken();
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    #[cfg(not(windows))]
    loop {
        woken();
        std::thread::park();
    }
}

#[cfg(windows)]
const WM_WAKE: u32 = 0x8001;

fn wake(thread: u32) {
    #[cfg(windows)]
    // SAFETY: posting to a thread id has no memory requirements.
    unsafe {
        PostThreadMessageW(thread, WM_WAKE, 0, 0);
    }
    #[cfg(not(windows))]
    let _ = thread;
}

fn stop_messages(thread: u32) {
    #[cfg(windows)]
    {
        const WM_QUIT: u32 = 0x12;
        // SAFETY: posting to a thread id has no memory requirements.
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
        std::thread::sleep(Duration::from_millis(100));
    }
    #[cfg(not(windows))]
    let _ = thread;
}
