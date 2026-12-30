//! BackItUp desktop front end.
//!
//! This crate owns the egui UI, tray icon, Windows notifications and the
//! controlled single-window startup path. The `backitup` executable links it
//! together with the CLI so users install and run one program; the service,
//! engine, store and connector crates remain independent libraries.

mod app;
mod icons;
pub mod notifications;
mod platform;
mod theme;
mod widgets;

use app::BackitupApp;
use backitup_service::{maintenance, AppService};
use eframe::egui;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use platform::hide_private_console;
pub use platform::set_process_app_user_model_id;

/// Open the desktop app for the selected data directory (or the default one).
/// The caller is responsible for the package-specific single-instance guard
/// and for hiding a console window created by the console-subsystem binary.
pub fn run_gui_for_data_dir(data_dir: Option<&Path>) -> u8 {
    set_process_app_user_model_id(notifications::APP_USER_MODEL_ID);
    let open = || match data_dir {
        Some(dir) => AppService::with_data_dir(dir),
        None => AppService::open_default(),
    };
    let mut service = open();
    if let Err(err) = &service {
        let dir = data_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(backitup_service::default_data_dir);
        maintenance::append_error(&dir, "startup", &err.to_string());
        if offer_fresh_database(&err.to_string()) {
            match maintenance::set_database_aside(&dir) {
                Ok(_) => service = open(),
                Err(err) => show_error_dialog("BackItUp could not reset", &err.to_string()),
            }
        }
    }
    let service = match service {
        Ok(service) => service,
        Err(err) => {
            show_error_dialog(
                "BackItUp could not start",
                &format!(
                    "The local data store could not be opened.\n\n{err}\n\nTry the same data directory from the CLI with `backitup status --data-dir ...` for details."
                ),
            );
            return 1;
        }
    };
    run_gui(service)
}

/// Run the scheduled backup in the app, hidden in the tray. Returns the exit
/// code, or `None` when the app could not start and the caller should run the
/// backup without it.
pub fn run_scheduled_backup(data_dir: &Path) -> Option<u8> {
    set_process_app_user_model_id(notifications::APP_USER_MODEL_ID);
    let service = AppService::with_data_dir(data_dir).ok()?;
    let failed = Arc::new(AtomicBool::new(false));
    run_window(service, Some(Arc::clone(&failed))).ok()?;
    Some(u8::from(failed.load(Ordering::SeqCst)))
}

/// Open the window using an already-opened service. Kept public so other
/// embedding front ends can reuse the same UI without duplicating startup.
pub fn run_gui(service: AppService) -> u8 {
    match run_window(service, None) {
        Ok(()) => 0,
        Err(err) => {
            show_error_dialog(
                "BackItUp could not open its window",
                &format!(
                    "The desktop renderer could not start.\n\n{err}\n\nAll backup features remain available from the same executable: run `backitup --help` in a terminal."
                ),
            );
            1
        }
    }
}

fn run_window(
    service: AppService,
    scheduled: Option<Arc<AtomicBool>>,
) -> Result<(), eframe::Error> {
    let power_saving = service
        .load_config()
        .is_ok_and(|config| config.general.power_saving);
    let log = service.data_dir().to_path_buf();
    // OpenGL can show the desktop through the window; DirectX draws on the
    // built-in chip and needs no graphics driver. Each backs up the other.
    let (first, second) = if power_saving {
        (eframe::Renderer::Wgpu, eframe::Renderer::Glow)
    } else {
        (eframe::Renderer::Glow, eframe::Renderer::Wgpu)
    };
    let opened = Arc::new(AtomicBool::new(false));
    let result = open_window(first, service.clone(), scheduled.clone(), &opened);
    match result {
        // Only when the window never came up.
        Err(err) if !opened.load(Ordering::SeqCst) => {
            maintenance::append_error(&log, "window", &err.to_string());
            open_window(second, service, scheduled, &opened)
        }
        result => result,
    }
}

fn open_window(
    renderer: eframe::Renderer,
    service: AppService,
    scheduled: Option<Arc<AtomicBool>>,
    opened: &Arc<AtomicBool>,
) -> Result<(), eframe::Error> {
    let opened = Arc::clone(opened);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("BackItUp")
        .with_inner_size([1240.0, 800.0])
        .with_min_inner_size([1030.0, 690.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(true);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        renderer,
        wgpu_options: directx_options(),
        ..Default::default()
    };
    eframe::run_native(
        "BackItUp",
        options,
        Box::new(move |cc| {
            opened.store(true, Ordering::SeqCst);
            let mut app = BackitupApp::new(cc, service);
            if let Some(failed) = scheduled {
                app.start_in_background(failed);
            }
            Ok(Box::new(app))
        }),
    )
}

fn directx_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(WgpuSetupCreateNew {
            instance_descriptor: wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12,
                ..Default::default()
            },
            power_preference: wgpu::PowerPreference::LowPower,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The old app's Retry/Reset recovery, without deleting anything.
fn offer_fresh_database(error: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title("BackItUp could not open its data")
        .set_description(format!(
            "{error}\n\nStart with a new, empty database? The old file is renamed and kept, not deleted."
        ))
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}

pub fn show_error_dialog(title: &str, message: &str) {
    let _ = rfd::MessageDialog::new()
        .set_title(title)
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
}
