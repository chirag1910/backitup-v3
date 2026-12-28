//! The progress window's notification-area icon: up only while a job runs, and
//! showing that kind of job. It lives on a thread of its own, because its menu
//! runs a message loop of Windows' own while open, which left the window's
//! thread spinning when it shared one, so Exit was never seen.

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
    Job,
    Show,
    Exit,
}

/// Which picture the icon has, or none to take it down, and what it says.
type Status = (Option<usize>, String);

/// In the order of the app's job pictures.
const PICTURES: [&[u8]; 4] = [
    include_bytes!("../assets/job-archive.png"),
    include_bytes!("../assets/job-upload.png"),
    include_bytes!("../assets/job-extract.png"),
    include_bytes!("../assets/icon.png"),
];

pub(crate) struct Tray {
    asked: Receiver<Asked>,
    /// Set once the window has taken in the last Exit.
    heard: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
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
                let _ = tx_click.send(Asked::Job);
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

        let status = Arc::new(Mutex::new(Status::default()));
        let shown = Arc::clone(&status);
        std::thread::Builder::new()
            .name("backitup-tray".into())
            .spawn(move || {
                // Make one now to learn whether it can be done, then take it
                // away: a hidden icon still holds its place with Windows.
                let works = create_icon().is_some();
                let _ = ready.send(works.then(current_thread));
                if works {
                    let mut icon: Option<TrayIcon> = None;
                    let mut drawn = None;
                    run_messages(|| {
                        let (job, text) = shown.lock().map(|now| now.clone()).unwrap_or_default();
                        let Some(job) = job else {
                            icon = None;
                            return;
                        };
                        if icon.is_none() {
                            icon = create_icon();
                            drawn = None;
                        }
                        if let Some(icon) = &icon {
                            if drawn != Some(job) {
                                drawn = Some(job);
                                let _ = icon.set_icon(picture(PICTURES[job]));
                            }
                            let _ = icon.set_tooltip(Some(text));
                        }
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

    /// `job` is the picture to show, or `None` when nothing is running.
    pub(crate) fn set_status(&self, job: Option<usize>, text: String) {
        let new = (job, text);
        match self.status.lock() {
            Ok(mut status) if *status != new => *status = new,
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

fn picture(png: &[u8]) -> Option<tray_icon::Icon> {
    let source = image::load_from_memory(png).ok()?.to_rgba8();
    let resized = image::imageops::resize(&source, 32, 32, image::imageops::FilterType::Lanczos3);
    tray_icon::Icon::from_rgba(resized.into_raw(), 32, 32).ok()
}

fn create_icon() -> Option<TrayIcon> {
    let menu = Menu::new();
    let show = MenuItem::with_id("backitup-show", "Open BackItUp", true, None);
    let separator = PredefinedMenuItem::separator();
    let exit = MenuItem::with_id("backitup-exit", "Exit", true, None);
    menu.append_items(&[&show, &separator, &exit]).ok()?;

    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("BackItUp")
        .with_icon(picture(PICTURES[0])?)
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
