use crate::icons::{icon, paint_connector_icon, paint_icon, Icon};
use crate::theme::{self, Palette};
use crate::widgets::{
    badge, button, button_full, card_frame, divider, empty_state, icon_button, inset_frame,
    password_input, progress_bar, segmented, setting_label, small_button, soft_icon_tile,
    text_input, toggle_switch, ButtonKind,
};
use backitup_connectors::{CancelFlag, ConnectorIcon, TransferProgress};
use backitup_core::{
    format_bytes, format_duration, format_speed, ArchiveFormat, BackupConfig, CompressionLevel,
    DiskFullPolicy, HookConfig, ThemePreference, UploadConfig, WindowMaterial, MAX_KEEP_SNAPSHOTS,
};
use backitup_engine::{
    ArchiveInfo, BackupPhase, BackupProgress, ExtractOutcome, ExtractProgress, JobControl,
    PreloadConfig, VerifyProgress, VerifyReport,
};
use backitup_service::{
    maintenance::{self, UpdateStatus},
    normalize_source_path, AppService, AppSnapshot, BackupJobResult, ConnectorView, JobEvent,
    UploadJobResult,
};
use backitup_store::{ConnectorRecord, HistoryFilter, RunStatus};
use chrono::{DateTime, Local, Timelike};
use eframe::egui::{
    self, Align, Align2, CentralPanel, Color32, Context, CornerRadius, CursorIcon, Frame, Id,
    Layout, Margin, Order, PointerButton, Rect, RichText, ScrollArea, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, Vec2, ViewportCommand,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{
    MouseButton as TrayMouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

const HISTORY_LIMIT: usize = 250;
const TOAST_SECONDS: f32 = 4.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Home,
    Backup,
    Sources,
    Activity,
    Connectors,
    Archive,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Backup => "Backup plan",
            Self::Sources => "Sources",
            Self::Activity => "Activity",
            Self::Connectors => "Connectors",
            Self::Archive => "Archive tools",
            Self::Settings => "Settings",
        }
    }

    fn eyebrow(self) -> &'static str {
        match self {
            Self::Home => "OVERVIEW",
            Self::Backup => "BACKUP PLAN",
            Self::Sources => "WHAT GETS PROTECTED",
            Self::Activity => "HISTORY",
            Self::Connectors => "DESTINATIONS",
            Self::Archive => "COMPRESS, VERIFY & RESTORE",
            Self::Settings => "PREFERENCES",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityTab {
    Backups,
    Uploads,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastKind {
    Success,
    Error,
    Warning,
    Info,
}

struct Toast {
    message: String,
    kind: ToastKind,
    created: Instant,
}

#[derive(Clone, Debug)]
enum ConfirmAction {
    ClearHistory,
    ClearSources,
    ClearExclusions,
    Disconnect { id: String, name: String },
    ResetSettings,
}

#[derive(Clone, Debug)]
enum ActiveJobKind {
    Backup,
    Upload { connector_id: String },
    Verify,
    Extract,
    Connect { connector_id: String },
    Test { connector_id: String },
    Schedule,
}

struct ActiveJob {
    kind: ActiveJobKind,
    started: Instant,
    backup: Option<BackupProgress>,
    upload_connector: Option<String>,
    upload: Option<TransferProgress>,
    verify: Option<VerifyProgress>,
    extract: Option<ExtractProgress>,
    auth_message: Option<String>,
    paused: bool,
}

impl ActiveJob {
    fn new(kind: ActiveJobKind) -> Self {
        Self {
            kind,
            started: Instant::now(),
            backup: None,
            upload_connector: None,
            upload: None,
            verify: None,
            extract: None,
            auth_message: None,
            paused: false,
        }
    }
}

enum WorkerDone {
    Backup(std::result::Result<BackupJobResult, String>),
    Upload(std::result::Result<UploadJobResult, String>),
    Verify(std::result::Result<VerifyReport, String>),
    Extract(std::result::Result<ExtractOutcome, String>),
    Connect {
        connector_id: String,
        result: std::result::Result<ConnectorRecord, String>,
    },
    Test {
        connector_id: String,
        result: std::result::Result<String, String>,
    },
    Schedule(std::result::Result<String, String>),
    QuickArchive(std::result::Result<QuickResult, String>),
}

struct QuickResult {
    title: String,
    body: String,
    /// Folder holding the result.
    folder: Option<PathBuf>,
    /// False when part of the job failed, so the app stays open.
    clean: bool,
}

enum ArchiveOpResult {
    Verified(VerifyReport),
    Extracted(ExtractOutcome),
}

pub struct BackitupApp {
    service: AppService,
    snapshot: AppSnapshot,
    page: Page,
    logo: TextureHandle,
    applied_theme: ThemePreference,
    applied_material_request: Option<WindowMaterial>,
    applied_effective_material: Option<WindowMaterial>,
    effective_material: WindowMaterial,
    sidebar_collapsed: bool,

    backup_draft: BackupConfig,
    save_location_draft: String,
    upload_draft: UploadConfig,
    schedule_enabled_draft: bool,
    schedule_time_draft: String,
    schedule_status: Option<String>,

    selected_connector: Option<String>,
    local_dir_draft: String,
    local_verify_draft: bool,
    google_client_id_draft: String,
    google_secret_draft: String,
    google_folder_draft: String,
    archive_password_draft: String,
    new_exclusion_draft: String,

    archive_path_draft: String,
    restore_dest_draft: String,
    overwrite_restore: bool,
    archive_info: Option<ArchiveInfo>,
    archive_result: Option<ArchiveOpResult>,

    history_filter: HistoryFilter,
    activity_tab: ActivityTab,

    event_rx: Option<Receiver<JobEvent>>,
    done_rx: Option<Receiver<WorkerDone>>,
    active_job: Option<ActiveJob>,
    job_control: Option<Arc<JobControl>>,
    upload_cancel: Option<CancelFlag>,

    toasts: Vec<Toast>,
    confirm: Option<ConfirmAction>,
    tray_icon: Option<TrayIcon>,
    window_visible: bool,
    shell_queue: VecDeque<backitup_shell::ShellRequest>,
    compress_items: Vec<PathBuf>,
    last_compressed: Option<PathBuf>,
    update_rx: Option<Receiver<std::result::Result<UpdateStatus, String>>>,
    update_status: Option<std::result::Result<UpdateStatus, String>>,
    update_repo_draft: String,
}

impl BackitupApp {
    pub fn new(cc: &eframe::CreationContext<'_>, service: AppService) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install_fonts(ctx);
        let snapshot = service
            .snapshot(HistoryFilter::All, HISTORY_LIMIT)
            .unwrap_or_else(|_| AppSnapshot {
                config: Default::default(),
                sources: Vec::new(),
                exclusions: Vec::new(),
                connectors: Vec::new(),
                backups: Vec::new(),
                transfers: Vec::new(),
                data_dir: service.data_dir().to_path_buf(),
                db_path: service.db_path().to_path_buf(),
                archive_password_set: false,
            });
        let theme_preference = snapshot.config.general.theme;
        let palette = Palette::for_theme(theme_preference, WindowMaterial::Solid);
        theme::apply_theme(ctx, &palette, theme_preference == ThemePreference::Dark);
        let logo = load_logo(ctx);
        let backup_draft = snapshot.config.backup.clone();
        let save_location_draft = backup_draft.save_location.to_string_lossy().to_string();
        let upload_draft = snapshot.config.upload.clone();
        let schedule_enabled_draft = snapshot.config.schedule.enabled;
        let schedule_time_draft = format!(
            "{:02}:{:02}",
            snapshot.config.schedule.time_minutes / 60,
            snapshot.config.schedule.time_minutes % 60
        );
        let selected_connector = snapshot
            .connectors
            .iter()
            .find(|view| {
                view.descriptor.available
                    && (view.record.is_some() || view.descriptor.id == "local-folder")
            })
            .or_else(|| {
                snapshot
                    .connectors
                    .iter()
                    .find(|view| view.descriptor.available)
            })
            .map(|view| view.descriptor.id.to_string());
        let restore_dest = std::env::var("USERPROFILE")
            .map(|profile| {
                PathBuf::from(profile)
                    .join("Downloads")
                    .join("BackItUp Restored")
            })
            .unwrap_or_else(|_| PathBuf::from("BackItUp Restored"));
        let mut app = Self {
            service,
            snapshot,
            page: Page::Home,
            logo,
            applied_theme: theme_preference,
            applied_material_request: None,
            applied_effective_material: None,
            effective_material: WindowMaterial::Solid,
            sidebar_collapsed: false,
            backup_draft,
            save_location_draft,
            upload_draft,
            schedule_enabled_draft,
            schedule_time_draft,
            schedule_status: None,
            selected_connector,
            local_dir_draft: String::new(),
            local_verify_draft: false,
            google_client_id_draft: String::new(),
            google_secret_draft: String::new(),
            google_folder_draft: String::new(),
            archive_password_draft: String::new(),
            new_exclusion_draft: String::new(),
            archive_path_draft: String::new(),
            restore_dest_draft: restore_dest.to_string_lossy().to_string(),
            overwrite_restore: false,
            archive_info: None,
            archive_result: None,
            history_filter: HistoryFilter::All,
            activity_tab: ActivityTab::Backups,
            event_rx: None,
            done_rx: None,
            active_job: None,
            job_control: None,
            upload_cancel: None,
            toasts: Vec::new(),
            confirm: None,
            tray_icon: None,
            window_visible: true,
            shell_queue: VecDeque::new(),
            compress_items: Vec::new(),
            last_compressed: None,
            update_rx: None,
            update_status: None,
            update_repo_draft: String::new(),
        };
        app.update_repo_draft = app.snapshot.config.general.update_repo.clone();
        if app.snapshot.config.general.check_updates {
            app.start_update_check(ctx);
        }
        app.load_connector_draft();
        app.tray_icon = create_tray_icon();
        app
    }

    fn palette(&self) -> Palette {
        Palette::for_theme(self.snapshot.config.general.theme, self.effective_material)
    }

    fn backup_dirty(&self) -> bool {
        self.backup_draft != self.snapshot.config.backup
            || PathBuf::from(self.save_location_draft.trim())
                != self.snapshot.config.backup.save_location
    }

    fn upload_dirty(&self) -> bool {
        self.upload_draft != self.snapshot.config.upload
    }

    fn load_connector_draft(&mut self) {
        let Some(id) = self.selected_connector.as_deref() else {
            return;
        };
        let Some(view) = self
            .snapshot
            .connectors
            .iter()
            .find(|view| view.descriptor.id == id)
        else {
            return;
        };
        let settings = view
            .record
            .as_ref()
            .map(|record| record.settings.clone())
            .unwrap_or_else(|| json!({}));
        self.local_dir_draft = settings
            .get("destination_dir")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.local_verify_draft = settings
            .get("verify_copy")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.google_client_id_draft = settings
            .get("client_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.google_folder_draft = settings
            .get("folder_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.google_secret_draft.clear();
    }

    fn select_connector(&mut self, id: &str) {
        self.selected_connector = Some(id.to_string());
        self.load_connector_draft();
    }

    fn toast(&mut self, kind: ToastKind, message: impl Into<String>) {
        let message = message.into();
        if message.trim().is_empty() {
            return;
        }
        if kind == ToastKind::Error {
            self.service.log_error("app", &message);
        }
        self.toasts.push(Toast {
            message,
            kind,
            created: Instant::now(),
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    fn reload(&mut self) -> std::result::Result<(), String> {
        let snapshot = self
            .service
            .snapshot(self.history_filter, HISTORY_LIMIT)
            .map_err(|err| err.to_string())?;
        self.snapshot = snapshot;
        if self.selected_connector.is_none() {
            self.selected_connector = self
                .snapshot
                .connectors
                .iter()
                .find(|view| view.descriptor.available)
                .map(|view| view.descriptor.id.to_string());
            self.load_connector_draft();
        }
        Ok(())
    }

    fn sync_schedule_draft(&mut self) {
        self.schedule_enabled_draft = self.snapshot.config.schedule.enabled;
        self.schedule_time_draft = format!(
            "{:02}:{:02}",
            self.snapshot.config.schedule.time_minutes / 60,
            self.snapshot.config.schedule.time_minutes % 60
        );
    }

    fn save_backup_draft(&mut self) -> bool {
        let mut config = self.snapshot.config.clone();
        self.backup_draft.save_location = PathBuf::from(self.save_location_draft.trim());
        config.backup = self.backup_draft.clone();
        if let Err(err) = config.validate() {
            self.toast(ToastKind::Error, err.to_string());
            return false;
        }
        match self.service.save_config(&config) {
            Ok(()) => {
                self.snapshot.config = config;
                self.save_location_draft = self
                    .snapshot
                    .config
                    .backup
                    .save_location
                    .to_string_lossy()
                    .to_string();
                self.toast(ToastKind::Success, "Backup plan saved to SQLite.");
                true
            }
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not save backup plan: {err}"),
                );
                false
            }
        }
    }

    fn save_upload_draft(&mut self) -> bool {
        let mut config = self.snapshot.config.clone();
        config.upload = self.upload_draft.clone();
        if let Err(err) = config.validate() {
            self.toast(ToastKind::Error, err.to_string());
            return false;
        }
        match self.service.save_config(&config) {
            Ok(()) => {
                self.snapshot.config = config;
                self.toast(ToastKind::Success, "Upload settings saved to SQLite.");
                true
            }
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not save upload settings: {err}"),
                );
                false
            }
        }
    }

    fn flush_drafts(&mut self) -> bool {
        if self.backup_dirty() && !self.save_backup_draft() {
            return false;
        }
        if self.upload_dirty() && !self.save_upload_draft() {
            return false;
        }
        true
    }

    fn save_general_theme(&mut self, theme_preference: ThemePreference) {
        if self.snapshot.config.general.theme == theme_preference {
            return;
        }
        let mut config = self.snapshot.config.clone();
        config.general.theme = theme_preference;
        match self.service.save_config(&config) {
            Ok(()) => self.snapshot.config = config,
            Err(err) => self.toast(ToastKind::Error, format!("Could not save theme: {err}")),
        }
    }

    fn save_general_material(&mut self, material: WindowMaterial) {
        if self.snapshot.config.general.window_material == material {
            return;
        }
        let mut config = self.snapshot.config.clone();
        config.general.window_material = material;
        match self.service.save_config(&config) {
            Ok(()) => self.snapshot.config = config,
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not save window material: {err}"),
            ),
        }
    }

    fn save_general_notifications(&mut self, allow: bool) {
        if self.snapshot.config.general.allow_notifications == allow {
            return;
        }
        let mut config = self.snapshot.config.clone();
        config.general.allow_notifications = allow;
        match self.service.save_config(&config) {
            Ok(()) => self.snapshot.config = config,
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not save notification preference: {err}"),
            ),
        }
    }

    fn save_general(&mut self, change: impl FnOnce(&mut backitup_core::GeneralConfig)) {
        let mut config = self.snapshot.config.clone();
        change(&mut config.general);
        if config == self.snapshot.config {
            return;
        }
        match self.service.save_config(&config) {
            Ok(()) => self.snapshot.config = config,
            Err(err) => self.toast(ToastKind::Error, format!("Could not save setting: {err}")),
        }
    }

    /// Ask GitHub on a worker thread; does nothing without a release repository.
    fn start_update_check(&mut self, ctx: &Context) {
        let Some(repo) = maintenance::update_repo(&self.snapshot.config) else {
            return;
        };
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-update-check".into())
            .spawn(move || {
                let result = maintenance::check_for_update(&repo).map_err(|err| err.to_string());
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.update_rx = Some(rx);
        }
    }

    fn update_available(&self) -> bool {
        matches!(&self.update_status, Some(Ok(status)) if status.newer)
    }

    fn open_reporting(&mut self, path: &Path) {
        if let Err(err) = open_folder(path) {
            self.toast(ToastKind::Error, format!("Could not open it: {err}"));
        }
    }

    fn show_reporting(&mut self, file: &Path) {
        if let Err(err) = show_file(file) {
            self.toast(ToastKind::Error, format!("Could not show the file: {err}"));
        }
    }

    /// The old "close after zip/unzip" option: open the result and exit.
    fn close_after_task(&mut self, ctx: &Context, folder: &Path) {
        if self.snapshot.config.general.close_after_archive_task && self.shell_queue.is_empty() {
            self.open_reporting(folder);
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn is_busy(&self) -> bool {
        self.active_job.is_some()
    }

    fn spawn_backup(&mut self) {
        if self.is_busy() || !self.flush_drafts() {
            return;
        }
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-backup".into())
            .spawn(move || {
                let result = service
                    .run_backup(&event_tx, Some(worker_control))
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Backup(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Backup));
                self.send_notification(
                    "Backup started",
                    &format!(
                        "Preparing {} source{} for backup.",
                        self.snapshot.sources.len(),
                        if self.snapshot.sources.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ),
                );
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start backup worker: {err}"),
            ),
        }
    }

    fn spawn_upload(&mut self, connector_id: Option<String>) {
        if self.is_busy() || !self.flush_drafts() {
            return;
        }
        let connector = connector_id.or_else(|| self.snapshot.config.upload.connector_id.clone());
        let Some(connector) = connector else {
            self.toast(ToastKind::Warning, "Choose an upload connector first.");
            self.page = Page::Connectors;
            return;
        };
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let cancel = CancelFlag::new();
        let worker_cancel = cancel.clone();
        let worker_connector = connector.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-upload".into())
            .spawn(move || {
                let result = service
                    .run_upload_latest(Some(&worker_connector), &event_tx, worker_cancel)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Upload(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.upload_cancel = Some(cancel);
                self.job_control = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Upload {
                    connector_id: connector,
                }));
                self.send_notification(
                    "Upload started",
                    &format!(
                        "Sending the latest archive via {}.",
                        self.upload_draft
                            .connector_id
                            .as_deref()
                            .unwrap_or("the selected connector")
                    ),
                );
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start upload worker: {err}"),
            ),
        }
    }

    fn spawn_connect(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(id) = self.selected_connector.clone() else {
            return;
        };
        let Some(view) = self
            .snapshot
            .connectors
            .iter()
            .find(|view| view.descriptor.id == id)
        else {
            return;
        };
        if !view.descriptor.available {
            return;
        }
        let mut settings = view
            .record
            .as_ref()
            .map(|record| record.settings.clone())
            .unwrap_or_else(|| json!({}));
        if !settings.is_object() {
            settings = json!({});
        }
        if id == "local-folder" {
            settings["destination_dir"] = json!(self.local_dir_draft.trim());
            settings["verify_copy"] = json!(self.local_verify_draft);
        } else if id == "google-drive" {
            settings["client_id"] = json!(self.google_client_id_draft.trim());
            settings["folder_id"] = json!(self.google_folder_draft.trim());
            if !self.google_secret_draft.trim().is_empty() {
                settings["client_secret"] = json!(self.google_secret_draft.trim());
            }
        }
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let worker_id = id.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-connect".into())
            .spawn(move || {
                let result = service
                    .connect_connector(&worker_id, &settings, &event_tx)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Connect {
                    connector_id: worker_id,
                    result,
                });
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = None;
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Connect { connector_id: id }));
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start connector setup: {err}"),
            ),
        }
    }

    fn spawn_test(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(id) = self.selected_connector.clone() else {
            return;
        };
        let service = self.service.clone();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let worker_id = id.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-test".into())
            .spawn(move || {
                let result = service
                    .test_connector(&worker_id)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Test {
                    connector_id: worker_id,
                    result,
                });
            });
        match spawned {
            Ok(_) => {
                self.event_rx = None;
                self.done_rx = Some(done_rx);
                self.job_control = None;
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Test { connector_id: id }));
            }
            Err(err) => self.toast(ToastKind::Error, format!("Could not start test: {err}")),
        }
    }

    fn spawn_verify(&mut self) {
        if self.is_busy() {
            return;
        }
        let path = PathBuf::from(self.archive_path_draft.trim());
        if self.archive_path_draft.trim().is_empty() {
            self.toast(ToastKind::Error, "Choose an archive to verify.");
            return;
        }
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-verify".into())
            .spawn(move || {
                let result = service
                    .verify_archive(path, &event_tx, worker_control)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Verify(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Verify));
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start verification: {err}"),
            ),
        }
    }

    fn spawn_extract(&mut self) {
        if self.is_busy() {
            return;
        }
        if self.archive_path_draft.trim().is_empty() {
            self.toast(ToastKind::Error, "Choose an archive to extract.");
            return;
        }
        if self.restore_dest_draft.trim().is_empty() {
            self.toast(
                ToastKind::Error,
                "Choose a destination folder for restored files.",
            );
            return;
        }
        let archive = PathBuf::from(self.archive_path_draft.trim());
        let destination = PathBuf::from(self.restore_dest_draft.trim());
        let overwrite = self.overwrite_restore;
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-extract".into())
            .spawn(move || {
                let result = service
                    .extract_archive(archive, destination, overwrite, &event_tx, worker_control)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Extract(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Extract));
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start extraction: {err}"),
            ),
        }
    }

    fn spawn_schedule(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(minutes) = parse_time_input(&self.schedule_time_draft) else {
            self.toast(
                ToastKind::Error,
                "Enter the backup time as HH:MM (for example 02:30).",
            );
            return;
        };
        let enabled = self.schedule_enabled_draft;
        let executable = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not locate app executable: {err}"),
                );
                return;
            }
        };
        let service = self.service.clone();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let spawned = std::thread::Builder::new()
            .name("backitup-schedule".into())
            .spawn(move || {
                let result = service
                    .configure_schedule(enabled, minutes, &executable)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Schedule(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = None;
                self.done_rx = Some(done_rx);
                self.job_control = None;
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Schedule));
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not update schedule: {err}"),
            ),
        }
    }

    fn inspect_current_archive(&mut self) {
        let path = self.archive_path_draft.trim();
        if path.is_empty() {
            self.toast(ToastKind::Error, "Choose an archive first.");
            return;
        }
        match self.service.inspect_archive(path) {
            Ok(info) => {
                self.archive_info = Some(info);
                self.toast(ToastKind::Success, "Archive inspected.");
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not inspect archive: {err}"),
            ),
        }
    }

    fn toggle_pause(&mut self) {
        let Some(control) = &self.job_control else {
            return;
        };
        if control.is_paused() {
            control.resume();
            if let Some(job) = &mut self.active_job {
                job.paused = false;
            }
        } else {
            control.pause();
            if let Some(job) = &mut self.active_job {
                job.paused = true;
            }
        }
    }

    fn cancel_active(&mut self) {
        if let Some(control) = &self.job_control {
            control.cancel();
        }
        if let Some(cancel) = &self.upload_cancel {
            cancel.cancel();
        }
    }

    fn poll_workers(&mut self, ctx: &Context) {
        if self.active_job.is_none() && self.event_rx.is_none() && self.done_rx.is_none() {
            return;
        }
        let mut events = Vec::new();
        if let Some(rx) = &self.event_rx {
            for _ in 0..128 {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        }
        for event in events {
            self.handle_event(event);
        }
        let done = self.done_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(done) => Some(Ok(done)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(())),
        });
        if let Some(done) = done {
            self.event_rx = None;
            self.done_rx = None;
            self.job_control = None;
            self.upload_cancel = None;
            self.active_job = None;
            match done {
                Ok(done) => self.handle_done(done, ctx),
                Err(()) => {
                    self.toast(ToastKind::Error, "A background task stopped unexpectedly.");
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                }
            }
            ctx.request_repaint();
        } else if self.active_job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(45));
        }
    }

    fn send_notification(&self, title: &str, body: &str) {
        if self.snapshot.config.general.allow_notifications {
            crate::notifications::show(title, body);
        }
    }

    fn show_window(&mut self, ctx: &Context) {
        self.window_visible = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn hide_window(&mut self, ctx: &Context) {
        self.window_visible = false;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        ctx.request_repaint();
    }

    fn toggle_window(&mut self, ctx: &Context) {
        if !self.window_visible {
            self.show_window(ctx);
            return;
        }
        let minimized = ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        if minimized {
            self.show_window(ctx);
        } else {
            self.hide_window(ctx);
        }
    }

    /// Poll the tray icon, its menu and cross-process show requests. These are
    /// cheap channel/file checks, so they run on the UI thread without
    /// blocking; the timer keeps a hidden window capable of waking itself.
    fn poll_auxiliary_signals(&mut self, ctx: &Context) {
        let show_request = self.snapshot.data_dir.join("show-request");
        if show_request.is_file() {
            let _ = fs::remove_file(&show_request);
            self.show_window(ctx);
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: TrayMouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                self.toggle_window(ctx);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                "backitup-show" => self.toggle_window(ctx),
                "backitup-exit" => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ctx.request_repaint();
                }
                _ => {}
            }
        }
        let data_dir = self.snapshot.data_dir.clone();
        for request in backitup_shell::take_pending_requests(&data_dir) {
            self.shell_queue.push_back(request);
        }
        if !self.shell_queue.is_empty() && !self.is_busy() {
            self.show_window(ctx);
            self.process_shell_queue(ctx);
        }
    }

    fn process_shell_queue(&mut self, ctx: &Context) {
        while !self.is_busy() {
            let Some(request) = self.shell_queue.pop_front() else {
                break;
            };
            if request.paths.is_empty() {
                continue;
            }
            match request.action {
                backitup_shell::ShellAction::AddInclusion => {
                    self.shell_add_inclusion(&request.paths);
                }
                backitup_shell::ShellAction::AddExclusion => {
                    self.shell_add_exclusion(&request.paths);
                }
                backitup_shell::ShellAction::Compress => {
                    if self.spawn_quick_compress(&request.paths, ctx) {
                        break;
                    }
                }
                backitup_shell::ShellAction::Decompress => {
                    if self.spawn_quick_decompress(&request.paths) {
                        break;
                    }
                }
            }
        }
    }

    fn shell_add_inclusion(&mut self, paths: &[PathBuf]) {
        let mut added = 0usize;
        let mut already = 0usize;
        let mut failed = 0usize;
        for path in paths {
            match self.service.add_source(&path.to_string_lossy()) {
                Ok((_normalized, true)) => added += 1,
                Ok((_normalized, false)) => already += 1,
                Err(_) => failed += 1,
            }
        }
        if let Err(err) = self.reload() {
            self.toast(ToastKind::Error, err);
        }
        self.page = Page::Sources;
        let mut message = format!(
            "Inclusion list: added {added} path{}, {already} already present",
            if added == 1 { "" } else { "s" }
        );
        if failed > 0 {
            message.push_str(&format!(", {failed} could not be read"));
        }
        message.push('.');
        let kind = if failed > 0 {
            ToastKind::Warning
        } else {
            ToastKind::Success
        };
        self.toast(kind, message.clone());
        self.send_notification("Inclusion list updated", &message);
    }

    fn shell_add_exclusion(&mut self, paths: &[PathBuf]) {
        let mut added = 0usize;
        let mut already = 0usize;
        let mut failed = 0usize;
        for path in paths {
            match normalize_source_path(&path.to_string_lossy()) {
                Ok(pattern) => match self.service.add_exclusion(&pattern) {
                    Ok(true) => added += 1,
                    Ok(false) => already += 1,
                    Err(_) => failed += 1,
                },
                Err(_) => failed += 1,
            }
        }
        if let Err(err) = self.reload() {
            self.toast(ToastKind::Error, err);
        }
        self.page = Page::Sources;
        let mut message = format!(
            "Exclusion list: added {added} path{}, {already} already present",
            if added == 1 { "" } else { "s" }
        );
        if failed > 0 {
            message.push_str(&format!(", {failed} could not be resolved"));
        }
        message.push('.');
        let kind = if failed > 0 {
            ToastKind::Warning
        } else {
            ToastKind::Success
        };
        self.toast(kind, message.clone());
        self.send_notification("Exclusion list updated", &message);
    }

    fn spawn_quick_compress(&mut self, paths: &[PathBuf], _ctx: &Context) -> bool {
        if paths.is_empty() {
            return false;
        }
        let config = self.snapshot.config.clone();
        let format = config.backup.format;
        let compression = config.backup.compression;
        let encrypt = config.backup.encrypt;
        let extension = extension_for(format, encrypt);
        let base = if paths.len() == 1 {
            paths[0]
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "BackItUp Archive".into())
        } else {
            "BackItUp Selection".into()
        };
        let default_name = format!("{base}.{extension}");
        let mut dialog = rfd::FileDialog::new()
            .set_title("Compress the selected items with BackItUp")
            .set_file_name(&default_name);
        if let Some(parent) = paths[0].parent() {
            dialog = dialog.set_directory(parent);
        }
        let filter_extension = if encrypt { "age" } else { format.extension() };
        dialog = dialog.add_filter("BackItUp archive", &[filter_extension]);
        let Some(output) = dialog.save_file() else {
            self.toast(
                ToastKind::Info,
                "Compression cancelled. No archive was changed.",
            );
            return false;
        };
        let output = backitup_service::with_archive_suffix(output, format, encrypt);
        let worker_paths = paths.to_vec();
        let worker_output = output.clone();
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-quick-compress".into())
            .spawn(move || {
                let result = service
                    .quick_archive(
                        &worker_paths,
                        &worker_output,
                        format,
                        compression,
                        encrypt,
                        &event_tx,
                        worker_control,
                    )
                    .map(|outcome| QuickResult {
                        folder: outcome.archive_path.parent().map(Path::to_path_buf),
                        clean: true,
                        title: "Compression completed".into(),
                        body: format!(
                            "{} files compressed into {}.",
                            outcome.backed_up_files,
                            outcome.archive_path.display()
                        ),
                    })
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::QuickArchive(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Backup));
                self.archive_path_draft = output.to_string_lossy().to_string();
                self.send_notification(
                    "Compression started",
                    &format!(
                        "Building an archive from {} selected item{}.",
                        paths.len(),
                        if paths.len() == 1 { "" } else { "s" }
                    ),
                );
                true
            }
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not start compression: {err}"),
                );
                false
            }
        }
    }

    fn spawn_quick_decompress(&mut self, paths: &[PathBuf]) -> bool {
        let mut jobs: Vec<(PathBuf, PathBuf)> = Vec::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let Some(stem) = quick_archive_stem(path) else {
                continue;
            };
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let mut destination = parent.join(&stem);
            let mut suffix = 2u32;
            while jobs.iter().any(|(_, used)| used == &destination) {
                destination = parent.join(format!("{stem} ({suffix})"));
                suffix = suffix.saturating_add(1);
            }
            jobs.push((path.clone(), destination));
        }
        if jobs.is_empty() {
            self.toast(
                ToastKind::Warning,
                "No ZIP or TAR.ZST archives were selected. Nothing was extracted.",
            );
            return false;
        }
        let count = jobs.len();
        let first_destination = jobs[0].1.clone();
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-quick-decompress".into())
            .spawn(move || {
                let mut archives_done = 0usize;
                let mut files_done = 0u64;
                let mut skipped_existing = 0u64;
                let mut failures: Vec<String> = Vec::new();
                let mut cancelled = false;
                for (archive, destination) in jobs {
                    if worker_control.is_cancelled() {
                        cancelled = true;
                        break;
                    }
                    match service.extract_archive(
                        &archive,
                        &destination,
                        false,
                        &event_tx,
                        Arc::clone(&worker_control),
                    ) {
                        Ok(outcome) => {
                            archives_done += 1;
                            files_done = files_done.saturating_add(outcome.files_extracted);
                            skipped_existing =
                                skipped_existing.saturating_add(outcome.skipped_existing);
                        }
                        Err(err) => {
                            if worker_control.is_cancelled() {
                                cancelled = true;
                                break;
                            }
                            failures.push(format!("{}: {err}", archive.display()));
                        }
                    }
                }
                let result = if cancelled {
                    Err("Decompression cancelled. Completed files were kept.".into())
                } else if archives_done == 0 && !failures.is_empty() {
                    Err(failures.join("; "))
                } else {
                    let mut body = format!(
                        "Extracted {files_done} files from {archives_done} of {count} archives."
                    );
                    if skipped_existing > 0 {
                        body.push_str(&format!(
                            " {skipped_existing} existing files were preserved."
                        ));
                    }
                    if !failures.is_empty() {
                        body.push_str(&format!(" {} failed: {}", failures.len(), failures[0]));
                    }
                    Ok(QuickResult {
                        folder: if count == 1 {
                            Some(first_destination)
                        } else {
                            first_destination.parent().map(Path::to_path_buf)
                        },
                        clean: failures.is_empty(),
                        title: if failures.is_empty() {
                            "Decompression completed".into()
                        } else {
                            "Decompression finished with errors".into()
                        },
                        body,
                    })
                };
                let _ = done_tx.send(WorkerDone::QuickArchive(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Extract));
                self.send_notification(
                    "Decompression started",
                    &format!(
                        "Extracting {count} selected archive{}.",
                        if count == 1 { "" } else { "s" }
                    ),
                );
                true
            }
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not start decompression: {err}"),
                );
                false
            }
        }
    }

    fn handle_event(&mut self, event: JobEvent) {
        match event {
            JobEvent::Backup(progress) => {
                if let Some(job) = &mut self.active_job {
                    job.backup = Some(progress);
                }
            }
            JobEvent::Upload {
                connector_id,
                progress,
            } => {
                if let Some(job) = &mut self.active_job {
                    job.upload_connector = Some(connector_id);
                    job.upload = Some(progress);
                }
            }
            JobEvent::Auth { event, .. } => {
                if let Some(job) = &mut self.active_job {
                    job.auth_message = Some(event.message().to_string());
                }
            }
            JobEvent::Verify(progress) => {
                if let Some(job) = &mut self.active_job {
                    job.verify = Some(progress);
                }
            }
            JobEvent::Extract(progress) => {
                if let Some(job) = &mut self.active_job {
                    job.extract = Some(progress);
                }
            }
            JobEvent::Info(message) => self.toast(ToastKind::Info, message),
            JobEvent::BackupFinished { .. } | JobEvent::UploadFinished { .. } => {}
        }
    }

    fn handle_done(&mut self, done: WorkerDone, ctx: &Context) {
        match done {
            WorkerDone::Backup(result) => match result {
                Ok(result) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    match result.status {
                        RunStatus::Success => {
                            if let Some(error) = &result.upload_error {
                                self.toast(
                                    ToastKind::Warning,
                                    format!("Backup saved, but upload failed: {error}"),
                                );
                            } else if let Some(transfer) = &result.transfer {
                                self.toast(
                                    ToastKind::Success,
                                    format!(
                                        "Backup completed and uploaded to {} ({})",
                                        transfer.connector_id,
                                        format_bytes(transfer.bytes_sent)
                                    ),
                                );
                            } else {
                                let archive_size = result
                                    .outcome
                                    .as_ref()
                                    .map(|outcome| format_bytes(outcome.archive_bytes))
                                    .unwrap_or_default();
                                let preload = result
                                    .outcome
                                    .as_ref()
                                    .filter(|o| o.preload.enabled)
                                    .map(|o| {
                                        format!(" · {} files served from RAM", o.preload.hit_files)
                                    })
                                    .unwrap_or_default();
                                self.toast(
                                    ToastKind::Success,
                                    format!("Backup completed ({archive_size}){preload}."),
                                );
                            }
                            if let Some(path) = &result.archive_path {
                                self.archive_path_draft = path.to_string_lossy().to_string();
                                self.archive_info = self.service.inspect_archive(path).ok();
                            }
                            let summary = result
                                .outcome
                                .as_ref()
                                .map(|outcome| {
                                    format!(
                                        "{} files saved to {}.",
                                        outcome.backed_up_files,
                                        outcome.archive_path.display()
                                    )
                                })
                                .unwrap_or_else(|| "The local archive was saved.".into());
                            self.send_notification("Backup completed", &summary);
                            if let Some(error) = &result.upload_error {
                                self.send_notification("Upload failed", error);
                            }
                        }
                        RunStatus::Cancelled => {
                            self.toast(
                                ToastKind::Info,
                                "Backup cancelled. Any previous archive was preserved.",
                            );
                            self.send_notification(
                                "Backup cancelled",
                                "The previous archive was preserved.",
                            );
                        }
                        _ => {
                            let message = format!(
                                "Backup failed: {}",
                                result.error.as_deref().unwrap_or("unknown error")
                            );
                            self.toast(ToastKind::Error, message.clone());
                            self.send_notification(
                                "Backup failed",
                                result.error.as_deref().unwrap_or("Unknown error"),
                            );
                        }
                    }
                }
                Err(err) => {
                    if let Err(reload_err) = self.reload() {
                        self.toast(ToastKind::Error, reload_err);
                    }
                    self.toast(ToastKind::Error, format!("Backup could not run: {err}"));
                    self.send_notification("Backup failed", &err);
                }
            },
            WorkerDone::Upload(result) => match result {
                Ok(result) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    if result.status == RunStatus::Success {
                        self.toast(
                            ToastKind::Success,
                            format!(
                                "Upload completed — {} sent to {}.",
                                format_bytes(result.transfer.bytes_sent),
                                result.connector_id
                            ),
                        );
                        self.send_notification(
                            "Upload completed",
                            &format!(
                                "{} sent to {} as {}.",
                                format_bytes(result.transfer.bytes_sent),
                                result.connector_id,
                                result.transfer.remote_name
                            ),
                        );
                    } else if result.status == RunStatus::Cancelled {
                        self.toast(ToastKind::Info, "Upload cancelled.");
                        self.send_notification("Upload cancelled", "No remote file was changed.");
                    } else {
                        self.toast(
                            ToastKind::Error,
                            format!(
                                "Upload failed: {}",
                                result.error.as_deref().unwrap_or("unknown error")
                            ),
                        );
                        self.send_notification(
                            "Upload failed",
                            result.error.as_deref().unwrap_or("Unknown error"),
                        );
                    }
                }
                Err(err) => {
                    if let Err(reload_err) = self.reload() {
                        self.toast(ToastKind::Error, reload_err);
                    }
                    self.toast(ToastKind::Error, format!("Upload could not start: {err}"));
                    self.send_notification("Upload failed", &err);
                }
            },
            WorkerDone::Verify(result) => match result {
                Ok(report) => {
                    self.archive_info = Some(report.info.clone());
                    self.toast(
                        ToastKind::Success,
                        format!(
                            "Archive verified — {} of data checked in {}.",
                            format_bytes(report.bytes_checked),
                            format_duration(report.duration)
                        ),
                    );
                    self.archive_result = Some(ArchiveOpResult::Verified(report));
                }
                Err(err) => self.toast(ToastKind::Error, format!("Verification failed: {err}")),
            },
            WorkerDone::Extract(result) => match result {
                Ok(outcome) => {
                    self.toast(
                        ToastKind::Success,
                        format!(
                            "Restored {} files to {}.",
                            outcome.files_extracted,
                            outcome.destination.display()
                        ),
                    );
                    let folder = outcome.destination.clone();
                    self.archive_result = Some(ArchiveOpResult::Extracted(outcome));
                    self.close_after_task(ctx, &folder);
                }
                Err(err) => self.toast(ToastKind::Error, format!("Restore failed: {err}")),
            },
            WorkerDone::Connect {
                connector_id,
                result,
            } => match result {
                Ok(_record) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.load_connector_draft();
                    self.toast(
                        ToastKind::Success,
                        format!("{connector_id} is configured and ready."),
                    );
                }
                Err(err) => {
                    if let Err(reload_err) = self.reload() {
                        self.toast(ToastKind::Error, reload_err);
                    }
                    self.toast(ToastKind::Error, format!("Connection failed: {err}"));
                }
            },
            WorkerDone::Test {
                connector_id,
                result,
            } => match result {
                Ok(message) => self.toast(ToastKind::Success, format!("{connector_id}: {message}")),
                Err(err) => self.toast(ToastKind::Error, format!("Connection test failed: {err}")),
            },
            WorkerDone::Schedule(result) => match result {
                Ok(message) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.sync_schedule_draft();
                    self.schedule_status = Some(message.clone());
                    self.toast(ToastKind::Success, message);
                }
                Err(err) => {
                    self.sync_schedule_draft();
                    self.toast(ToastKind::Error, format!("Schedule update failed: {err}"));
                }
            },
            WorkerDone::QuickArchive(result) => match result {
                Ok(result) => {
                    self.toast(ToastKind::Success, result.body.clone());
                    self.send_notification(&result.title, &result.body);
                    if result.title.starts_with("Decompression") && result.clean {
                        self.compress_items.clear();
                    }
                    if result.title.starts_with("Compression") {
                        self.compress_items.clear();
                        self.last_compressed = Some(PathBuf::from(&self.archive_path_draft));
                    }
                    if let (true, Some(folder)) = (result.clean, &result.folder) {
                        self.close_after_task(ctx, folder);
                    }
                }
                Err(err) => {
                    self.toast(ToastKind::Error, format!("Archive operation failed: {err}"));
                    self.send_notification("Archive operation failed", &err);
                }
            },
        }
        ctx.request_repaint();
    }

    fn confirm_action(&mut self, ctx: &Context, action: ConfirmAction) {
        match action {
            ConfirmAction::ClearHistory => match self.service.clear_history() {
                Ok(()) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, "History cleared.");
                }
                Err(err) => self.toast(ToastKind::Error, format!("Could not clear history: {err}")),
            },
            ConfirmAction::ClearSources => match self.service.clear_sources() {
                Ok(()) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, "All sources removed.");
                }
                Err(err) => self.toast(ToastKind::Error, format!("Could not clear sources: {err}")),
            },
            ConfirmAction::ClearExclusions => match self.service.clear_exclusions() {
                Ok(()) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, "All exclusions removed.");
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not clear exclusions: {err}"),
                ),
            },
            ConfirmAction::Disconnect { id, name } => {
                match self.service.disconnect_connector(&id) {
                    Ok(()) => {
                        if let Err(err) = self.reload() {
                            self.toast(ToastKind::Error, err);
                        }
                        self.load_connector_draft();
                        self.toast(ToastKind::Success, format!("{name} disconnected."));
                    }
                    Err(err) => {
                        self.toast(ToastKind::Error, format!("Could not disconnect: {err}"))
                    }
                }
            }
            ConfirmAction::ResetSettings => match self.service.reset_settings() {
                Ok(()) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.backup_draft = self.snapshot.config.backup.clone();
                    self.save_location_draft = self
                        .backup_draft
                        .save_location
                        .to_string_lossy()
                        .to_string();
                    self.upload_draft = self.snapshot.config.upload.clone();
                    self.update_repo_draft = self.snapshot.config.general.update_repo.clone();
                    self.schedule_status = None;
                    self.sync_schedule_draft();
                    self.toast(ToastKind::Success, "Settings reset to defaults.");
                }
                Err(err) => {
                    self.toast(ToastKind::Error, format!("Could not reset settings: {err}"))
                }
            },
        }
        ctx.request_repaint();
    }
}

fn load_logo(ctx: &Context) -> TextureHandle {
    let bytes = include_bytes!("../assets/icon.png");
    let decoded = image::load_from_memory(bytes).expect("embedded application icon must decode");
    let rgba = decoded.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    ctx.load_texture("backitup-logo", pixels, TextureOptions::LINEAR)
}

fn parse_time_input(value: &str) -> Option<u16> {
    let (hour, minute) = value.trim().split_once(':')?;
    let hour: u16 = hour.trim().parse().ok()?;
    let minute: u16 = minute.trim().parse().ok()?;
    if hour >= 24 || minute >= 60 {
        None
    } else {
        Some(hour * 60 + minute)
    }
}

fn time_short(ms: i64) -> String {
    DateTime::<Local>::from(std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64))
        .format("%d %b · %H:%M")
        .to_string()
}

fn time_of_day() -> &'static str {
    let hour = Local::now().hour();
    match hour {
        0..=4 => "Good night",
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        _ => "Good evening",
    }
}

impl eframe::App for BackitupApp {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.poll_workers(ctx);
        self.poll_auxiliary_signals(ctx);
        if let Some(result) = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.update_rx = None;
            if matches!(&result, Ok(status) if status.newer) {
                self.toast(
                    ToastKind::Info,
                    "A newer BackItUp is available. See Settings.",
                );
            }
            self.update_status = Some(result);
        }
        let desired_theme = self.snapshot.config.general.theme;
        let requested_material = self.snapshot.config.general.window_material;
        if self.applied_material_request != Some(requested_material)
            || desired_theme != self.applied_theme
        {
            self.effective_material = crate::platform::apply_window_material(
                frame,
                requested_material,
                desired_theme == ThemePreference::Dark,
            );
            self.applied_material_request = Some(requested_material);
        }
        let palette = self.palette();
        if desired_theme != self.applied_theme
            || self.applied_effective_material != Some(self.effective_material)
        {
            theme::apply_theme(ctx, &palette, desired_theme == ThemePreference::Dark);
            self.applied_theme = desired_theme;
            self.applied_effective_material = Some(self.effective_material);
        }
        self.handle_window_edges(ctx);
        CentralPanel::default()
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                if palette.material == WindowMaterial::Solid {
                    paint_ambient(ui, &palette, full);
                }
                ui.allocate_ui_with_layout(
                    Vec2::new(full.width(), 46.0),
                    Layout::left_to_right(Align::Center),
                    |ui| self.titlebar(ui, &palette, ctx),
                );
                let available = ui.available_size();
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.horizontal(|ui| {
                        if !self.sidebar_collapsed {
                            ui.allocate_ui_with_layout(
                                Vec2::new(208.0, available.y),
                                Layout::top_down(Align::Min),
                                |ui| self.sidebar(ui, &palette),
                            );
                        }
                        let main_width = ui.available_width();
                        ui.allocate_ui_with_layout(
                            Vec2::new(main_width, available.y),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.add_space(4.0);
                                // Reserve the frame margins, the horizontal gutters and the
                                // scrollbar so the rounded panel and every card fit inside
                                // the window instead of running under the right edge.
                                let inner_height = (ui.available_height() - 48.0).max(180.0);
                                let inner_width = (ui.available_width() - 62.0).max(300.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(6.0);
                                    Frame::new()
                                        .fill(palette.panel)
                                        .stroke(Stroke::new(1.0_f32, palette.border))
                                        .corner_radius(CornerRadius::same(18))
                                        .inner_margin(Margin {
                                            left: 24,
                                            right: 16,
                                            top: 22,
                                            bottom: 10,
                                        })
                                        .show(ui, |ui| {
                                            ui.set_min_size(Vec2::new(inner_width, inner_height));
                                            ui.set_max_width(inner_width);
                                            ScrollArea::vertical()
                                                .id_salt(("backitup-scroll", self.page as u8))
                                                .auto_shrink([false, false])
                                                .max_height(inner_height)
                                                .show(ui, |ui| {
                                                    let content_width =
                                                        (inner_width - 12.0).max(200.0);
                                                    ui.set_width(content_width);
                                                    ui.visuals_mut().widgets.inactive.bg_fill =
                                                        palette.border_strong;
                                                    ui.visuals_mut().widgets.hovered.bg_fill =
                                                        palette.text_muted;
                                                    // The panel frame sits in a horizontal layout for the
                                                    // sidebar/main split, so explicitly give the scroll
                                                    // content its own top-down layout.
                                                    ui.vertical(|ui| {
                                                        ui.set_width(content_width);
                                                        self.page_content(ui, &palette, ctx);
                                                        ui.add_space(14.0);
                                                    });
                                                });
                                        });
                                    ui.add_space(16.0);
                                });
                            },
                        );
                    });
                });
            });
        self.show_toasts(ctx, &palette);
        self.show_confirm(ctx, &palette);
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        // Keep tray/menu/request polling alive while the main window is hidden
        // in the notification area and no user input is arriving.
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let color = self.palette().bg;
        let alpha = if self.effective_material == WindowMaterial::Solid {
            1.0
        } else {
            0.0
        };
        [
            color.r() as f32 / 255.0,
            color.g() as f32 / 255.0,
            color.b() as f32 / 255.0,
            alpha,
        ]
    }
}

impl BackitupApp {
    fn handle_window_edges(&self, ctx: &Context) {
        let Some(pointer) = ctx.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        let rect = ctx.screen_rect();
        let edge = 5.0;
        let left = pointer.x <= rect.left() + edge;
        let right = pointer.x >= rect.right() - edge;
        let top = pointer.y <= rect.top() + edge;
        let bottom = pointer.y >= rect.bottom() - edge;
        let (direction, cursor) = match (left, right, top, bottom) {
            (true, _, true, _) => (
                Some(egui::viewport::ResizeDirection::NorthWest),
                CursorIcon::ResizeNwSe,
            ),
            (_, true, true, _) => (
                Some(egui::viewport::ResizeDirection::NorthEast),
                CursorIcon::ResizeNeSw,
            ),
            (true, _, _, true) => (
                Some(egui::viewport::ResizeDirection::SouthWest),
                CursorIcon::ResizeNeSw,
            ),
            (_, true, _, true) => (
                Some(egui::viewport::ResizeDirection::SouthEast),
                CursorIcon::ResizeNwSe,
            ),
            (true, _, _, _) => (
                Some(egui::viewport::ResizeDirection::West),
                CursorIcon::ResizeHorizontal,
            ),
            (_, true, _, _) => (
                Some(egui::viewport::ResizeDirection::East),
                CursorIcon::ResizeHorizontal,
            ),
            (_, _, true, _) => (
                Some(egui::viewport::ResizeDirection::North),
                CursorIcon::ResizeVertical,
            ),
            (_, _, _, true) => (
                Some(egui::viewport::ResizeDirection::South),
                CursorIcon::ResizeVertical,
            ),
            _ => (None, CursorIcon::Default),
        };
        if let Some(direction) = direction {
            ctx.set_cursor_icon(cursor);
            if ctx.input(|input| input.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
        }
    }

    fn titlebar(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let (rect, drag_response) =
            ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter().clone();
        let center_y = rect.center().y;

        // Sidebar toggle
        let toggle_rect = Rect::from_center_size(
            egui::pos2(rect.left() + 30.0, center_y),
            Vec2::new(34.0, 30.0),
        );
        let toggle_response = ui.interact(
            toggle_rect,
            Id::new("backitup-title-sidebar-toggle"),
            Sense::click(),
        );
        if toggle_response.hovered() {
            painter.rect_filled(toggle_rect, CornerRadius::same(9), p.surface_hover);
        }
        paint_icon(
            &painter,
            Icon::Sidebar,
            Rect::from_center_size(toggle_rect.center(), Vec2::splat(18.0)),
            if toggle_response.hovered() {
                p.text
            } else {
                p.text_muted
            },
        );
        if toggle_response.clicked() {
            self.sidebar_collapsed = !self.sidebar_collapsed;
        }

        // Active-workspace pill, shaped like a compact RustyFiles-style tab.
        let title = self.page.title();
        let title_width = painter
            .layout_no_wrap(title.to_string(), theme::regular(12.5), p.text_muted)
            .size()
            .x;
        let tab_left = toggle_rect.right() + 8.0;
        let tab_rect = Rect::from_min_size(
            egui::pos2(tab_left, center_y - 15.0),
            Vec2::new(104.0 + title_width, 30.0),
        );
        painter.rect_filled(tab_rect, CornerRadius::same(10), p.surface);
        painter.rect_stroke(
            tab_rect,
            CornerRadius::same(10),
            Stroke::new(1.0_f32, p.border),
            egui::StrokeKind::Inside,
        );
        let logo_rect = Rect::from_min_size(
            egui::pos2(tab_rect.left() + 10.0, center_y - 9.0),
            Vec2::splat(18.0),
        );
        painter.image(
            self.logo.id(),
            logo_rect,
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let brand_pos = egui::pos2(logo_rect.right() + 8.0, center_y);
        let brand_rect = painter.text(
            brand_pos,
            Align2::LEFT_CENTER,
            "BackItUp",
            theme::semibold(13.5),
            p.text,
        );
        painter.text(
            egui::pos2(brand_rect.right() + 9.0, center_y),
            Align2::LEFT_CENTER,
            format!("›  {title}"),
            theme::regular(12.5),
            p.text_muted,
        );

        // Window controls
        let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        let button_width = 46.0;
        let mut cursor = rect.right();
        let close_rect = Rect::from_min_size(
            egui::pos2(cursor - button_width, rect.top()),
            Vec2::new(button_width, rect.height()),
        );
        let close_response =
            ui.interact(close_rect, Id::new("backitup-title-close"), Sense::click());
        if close_response.hovered() {
            painter.rect_filled(
                close_rect,
                CornerRadius::same(8),
                Color32::from_rgb(190, 45, 58),
            );
        }
        let close_color = if close_response.hovered() {
            Color32::WHITE
        } else {
            p.text_muted
        };
        paint_icon(
            &painter,
            Icon::X,
            Rect::from_center_size(close_rect.center(), Vec2::splat(15.0)),
            close_color,
        );

        cursor -= button_width;
        let max_rect = Rect::from_min_size(
            egui::pos2(cursor - button_width, rect.top()),
            Vec2::new(button_width, rect.height()),
        );
        let max_response =
            ui.interact(max_rect, Id::new("backitup-title-maximize"), Sense::click());
        if max_response.hovered() {
            painter.rect_filled(max_rect, CornerRadius::same(8), p.surface_hover);
        }
        let control_color = if max_response.hovered() {
            p.text
        } else {
            p.text_muted
        };
        let max_center = max_rect.center();
        if maximized {
            let back = Rect::from_center_size(max_center + Vec2::new(-2.0, 2.0), Vec2::splat(9.0));
            painter.rect_stroke(
                back,
                CornerRadius::same(1),
                Stroke::new(1.2_f32, control_color),
                egui::StrokeKind::Inside,
            );
            let front = Rect::from_center_size(max_center + Vec2::new(2.0, -2.0), Vec2::splat(9.0));
            painter.rect_filled(front, CornerRadius::same(1), p.bg);
            painter.rect_stroke(
                front,
                CornerRadius::same(1),
                Stroke::new(1.2_f32, control_color),
                egui::StrokeKind::Inside,
            );
        } else {
            let square = Rect::from_center_size(max_center, Vec2::splat(10.0));
            painter.rect_stroke(
                square,
                CornerRadius::same(1),
                Stroke::new(1.2_f32, control_color),
                egui::StrokeKind::Inside,
            );
        }

        cursor -= button_width;
        let min_rect = Rect::from_min_size(
            egui::pos2(cursor - button_width, rect.top()),
            Vec2::new(button_width, rect.height()),
        );
        let min_response =
            ui.interact(min_rect, Id::new("backitup-title-minimize"), Sense::click());
        if min_response.hovered() {
            painter.rect_filled(min_rect, CornerRadius::same(8), p.surface_hover);
        }
        let min_color = if min_response.hovered() {
            p.text
        } else {
            p.text_muted
        };
        painter.line_segment(
            [
                min_rect.center() + Vec2::new(-5.5, 3.0),
                min_rect.center() + Vec2::new(5.5, 3.0),
            ],
            Stroke::new(1.3_f32, min_color),
        );

        if close_response.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if max_response.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if min_response.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        } else if drag_response.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        } else if drag_response.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, p: &Palette) {
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 46.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(18.0);
                let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                ui.painter().image(
                    self.logo.id(),
                    logo_rect,
                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(
                        RichText::new("BackItUp")
                            .font(theme::semibold(17.5))
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new("Fast. Local. Yours.")
                            .font(theme::regular(11.0))
                            .color(p.text_faint),
                    );
                });
            },
        );
        ui.add_space(12.0);
        sidebar_section_label(ui, p, "WORKSPACE");
        let items = [
            (Page::Home, "Home", Icon::Home),
            (Page::Backup, "Backup plan", Icon::Drive),
            (Page::Sources, "Sources", Icon::Folder),
            (Page::Activity, "Activity", Icon::Activity),
        ];
        for (page, label, icon_value) in items {
            if sidebar_item(ui, p, 208.0, label, icon_value, self.page == page, None) {
                self.page = page;
            }
        }
        ui.add_space(10.0);
        sidebar_section_label(ui, p, "DESTINATIONS & TOOLS");
        let ready_count = self
            .snapshot
            .connectors
            .iter()
            .filter(|view| view.status.connected)
            .count();
        if sidebar_item(
            ui,
            p,
            208.0,
            "Connectors",
            Icon::Cloud,
            self.page == Page::Connectors,
            (ready_count > 0).then(|| ready_count.to_string()),
        ) {
            self.page = Page::Connectors;
        }
        if sidebar_item(
            ui,
            p,
            208.0,
            "Archive tools",
            Icon::Archive,
            self.page == Page::Archive,
            None,
        ) {
            self.page = Page::Archive;
        }

        let reserve = 94.0;
        let gap = (ui.available_height() - reserve).max(8.0);
        ui.add_space(gap);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(184.0, 1.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
        });
        ui.add_space(8.0);
        if sidebar_item(
            ui,
            p,
            208.0,
            "Settings",
            Icon::Settings,
            self.page == Page::Settings,
            self.update_available().then(|| "NEW".to_string()),
        ) {
            self.page = Page::Settings;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            ui.label(
                RichText::new(format!("v{} · SQLite storage", env!("CARGO_PKG_VERSION")))
                    .font(theme::regular(10.5))
                    .color(p.text_faint),
            );
        });
    }

    fn page_content(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        if self.active_job.is_some() {
            self.job_banner(ui, p);
            ui.add_space(16.0);
        }
        match self.page {
            Page::Home => self.page_home(ui, p),
            Page::Backup => self.page_backup(ui, p),
            Page::Sources => self.page_sources(ui, p),
            Page::Activity => self.page_activity(ui, p),
            Page::Connectors => self.page_connectors(ui, p),
            Page::Archive => self.page_archive(ui, p, ctx),
            Page::Settings => self.page_settings(ui, p, ctx),
        }
    }

    fn job_banner(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(job) = &self.active_job else {
            return;
        };
        let kind = job.kind.clone();
        let backup = job.backup.clone();
        let upload = job.upload.clone();
        let upload_connector = job.upload_connector.clone();
        let verify = job.verify.clone();
        let extract = job.extract.clone();
        let auth_message = job.auth_message.clone();
        let paused = job.paused;
        let elapsed = job.started.elapsed();
        Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.border_strong))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                let mut pause_clicked = false;
                let mut cancel_clicked = false;
                let (title, detail, fraction, show_bar, color) = match &kind {
                    ActiveJobKind::Backup => {
                        if let Some(progress) = &upload {
                            let connector = upload_connector.as_deref().unwrap_or("connector");
                            (
                                format!("Uploading to {connector}"),
                                format!(
                                    "{:.0}%  ·  {} / {}  ·  {}",
                                    progress.fraction() * 100.0,
                                    format_bytes(progress.bytes_done),
                                    format_bytes(progress.bytes_total),
                                    progress.phase
                                ),
                                progress.fraction(),
                                true,
                                p.lavender,
                            )
                        } else if let Some(progress) = &backup {
                            let label = match progress.phase {
                                BackupPhase::Scanning => "Scanning sources",
                                BackupPhase::Compressing => "Building archive",
                                BackupPhase::Finalizing => "Finalizing archive",
                                BackupPhase::Completed => "Backup complete",
                                BackupPhase::Failed => "Backup failed",
                                BackupPhase::Cancelled => "Backup cancelled",
                            };
                            let title = if paused {
                                "Backup paused".to_string()
                            } else {
                                format!("Backing up · {label}")
                            };
                            let detail = if progress.phase == BackupPhase::Scanning {
                                format!(
                                    "{} files found · {} discovered",
                                    progress.files_done,
                                    format_bytes(progress.bytes_done)
                                )
                            } else {
                                format!(
                                    "{:.0}%  ·  {} / {}  ·  {}/{} files  ·  {}",
                                    progress.fraction() * 100.0,
                                    format_bytes(progress.bytes_done),
                                    format_bytes(progress.bytes_total),
                                    progress.files_done,
                                    progress.files_total,
                                    format_speed(progress.speed_bytes_per_sec)
                                )
                            };
                            let color = if paused { p.warning } else { p.orange };
                            (
                                title,
                                detail,
                                progress.fraction(),
                                progress.phase != BackupPhase::Scanning,
                                color,
                            )
                        } else {
                            (
                                "Preparing backup…".to_string(),
                                "Reading sources and planning the archive.".to_string(),
                                0.0,
                                false,
                                p.orange,
                            )
                        }
                    }
                    ActiveJobKind::Upload { connector_id } => {
                        if let Some(progress) = &upload {
                            (
                                format!("Uploading to {connector_id}"),
                                format!(
                                    "{:.0}%  ·  {} / {}  ·  {}",
                                    progress.fraction() * 100.0,
                                    format_bytes(progress.bytes_done),
                                    format_bytes(progress.bytes_total),
                                    progress.phase
                                ),
                                progress.fraction(),
                                true,
                                p.lavender,
                            )
                        } else {
                            (
                                format!("Uploading to {connector_id}…"),
                                "Preparing the resumable upload.".to_string(),
                                0.0,
                                false,
                                p.lavender,
                            )
                        }
                    }
                    ActiveJobKind::Verify => {
                        if let Some(progress) = &verify {
                            let fraction = if progress.bytes_total > 0 {
                                progress.bytes_done as f32 / progress.bytes_total as f32
                            } else if progress.entries_total > 0 {
                                progress.entries_done as f32 / progress.entries_total as f32
                            } else {
                                0.0
                            };
                            (
                                "Verifying archive".to_string(),
                                format!(
                                    "{:.0}%  ·  {} / {}  ·  {} entries",
                                    fraction * 100.0,
                                    format_bytes(progress.bytes_done),
                                    format_bytes(progress.bytes_total),
                                    progress.entries_done
                                ),
                                fraction,
                                true,
                                p.lavender,
                            )
                        } else {
                            (
                                "Verifying archive…".to_string(),
                                "Opening the archive.".to_string(),
                                0.0,
                                false,
                                p.lavender,
                            )
                        }
                    }
                    ActiveJobKind::Extract => {
                        if paused {
                            (
                                "Restore paused".to_string(),
                                "Choose Resume to continue.".to_string(),
                                extract
                                    .as_ref()
                                    .map(|e| e.bytes_done as f32 / e.bytes_total.max(1) as f32)
                                    .unwrap_or(0.0),
                                true,
                                p.warning,
                            )
                        } else if let Some(progress) = &extract {
                            let fraction = if progress.bytes_total > 0 {
                                progress.bytes_done as f32 / progress.bytes_total as f32
                            } else if progress.files_total > 0 {
                                progress.files_done as f32 / progress.files_total as f32
                            } else {
                                0.0
                            };
                            (
                                "Restoring files".to_string(),
                                format!(
                                    "{:.0}%  ·  {} files  ·  {} / {}",
                                    fraction * 100.0,
                                    progress.files_done,
                                    format_bytes(progress.bytes_done),
                                    format_bytes(progress.bytes_total)
                                ),
                                fraction,
                                true,
                                p.success,
                            )
                        } else {
                            (
                                "Restoring files…".to_string(),
                                "Validating archive paths.".to_string(),
                                0.0,
                                false,
                                p.success,
                            )
                        }
                    }
                    ActiveJobKind::Connect { connector_id } => {
                        let message = auth_message
                            .clone()
                            .unwrap_or_else(|| "Preparing the authorization request…".to_string());
                        (
                            format!("Connecting {connector_id}"),
                            message,
                            0.0,
                            false,
                            p.lavender,
                        )
                    }
                    ActiveJobKind::Test { connector_id } => (
                        format!("Testing {connector_id}"),
                        "Checking configuration and reachability.".to_string(),
                        0.0,
                        false,
                        p.lavender,
                    ),
                    ActiveJobKind::Schedule => (
                        "Updating Windows Task Scheduler".to_string(),
                        "Registering the unattended daily backup.".to_string(),
                        0.0,
                        false,
                        p.lavender,
                    ),
                };
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            RichText::new(title)
                                .font(theme::semibold(14.5))
                                .color(p.text),
                        );
                        ui.label(
                            RichText::new(detail)
                                .font(theme::regular(12.5))
                                .color(p.text_muted),
                        );
                        if show_bar {
                            ui.add_space(2.0);
                            progress_bar(ui, p, fraction, 7.0, color);
                        }
                    });
                    right_panel(ui, 32_f32, Align::Center, |ui| {
                        let cancellable = matches!(kind, ActiveJobKind::Upload { .. })
                            || (matches!(kind, ActiveJobKind::Backup) && upload.is_none())
                            || matches!(kind, ActiveJobKind::Verify | ActiveJobKind::Extract);
                        if cancellable {
                            if ui
                                .add_enabled_ui(true, |ui| {
                                    small_button(
                                        ui,
                                        p,
                                        "Cancel",
                                        Some(Icon::Stop),
                                        ButtonKind::Ghost,
                                        true,
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                cancel_clicked = true;
                            }
                        }
                        if matches!(kind, ActiveJobKind::Extract)
                            || (matches!(kind, ActiveJobKind::Backup) && upload.is_none())
                        {
                            let label = if paused { "Resume" } else { "Pause" };
                            let icon_value = if paused { Icon::Play } else { Icon::Pause };
                            if small_button(
                                ui,
                                p,
                                label,
                                Some(icon_value),
                                ButtonKind::Secondary,
                                true,
                            )
                            .clicked()
                            {
                                pause_clicked = true;
                            }
                        }
                        if !matches!(
                            kind,
                            ActiveJobKind::Backup
                                | ActiveJobKind::Upload { .. }
                                | ActiveJobKind::Verify
                                | ActiveJobKind::Extract
                        ) && elapsed.as_secs() >= 3
                        {
                            ui.label(
                                RichText::new("This may take up to 3 minutes")
                                    .font(theme::regular(11.0))
                                    .color(p.text_faint),
                            );
                        }
                    });
                });
                if pause_clicked {
                    self.toggle_pause();
                }
                if cancel_clicked {
                    self.cancel_active();
                }
            });
    }

    fn show_toasts(&mut self, ctx: &Context, p: &Palette) {
        let now = Instant::now();
        self.toasts
            .retain(|toast| now.duration_since(toast.created).as_secs_f32() < TOAST_SECONDS);
        if self.toasts.is_empty() {
            return;
        }
        let toasts: Vec<(String, ToastKind, f32)> = self
            .toasts
            .iter()
            .rev()
            .take(4)
            .map(|toast| {
                (
                    toast.message.clone(),
                    toast.kind,
                    now.duration_since(toast.created).as_secs_f32(),
                )
            })
            .collect();
        egui::Area::new(Id::new("backitup-toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-22.0, -20.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(400.0);
                ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
                    for (message, kind, age) in toasts {
                        let (accent, soft, icon_value) = match kind {
                            ToastKind::Success => (p.success, p.success_soft, Icon::Check),
                            ToastKind::Error => (p.danger, p.danger_soft, Icon::Alert),
                            ToastKind::Warning => (p.warning, p.warning_soft, Icon::Alert),
                            ToastKind::Info => (p.lavender, p.lavender_soft, Icon::Info),
                        };
                        let fade = ((TOAST_SECONDS - age) / 0.45).clamp(0.0, 1.0);
                        Frame::new()
                            .fill(p.surface)
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    (140.0 * fade) as u8,
                                ),
                            ))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(14, 11))
                            .shadow(p.shadow)
                            .show(ui, |ui| {
                                ui.set_max_width(370.0);
                                ui.horizontal(|ui| {
                                    soft_icon_tile(ui, p, icon_value, accent, soft, 26.0);
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(message)
                                                .font(theme::regular(12.5))
                                                .color(p.text),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                        ui.add_space(8.0);
                    }
                });
            });
    }

    fn show_confirm(&mut self, ctx: &Context, p: &Palette) {
        let Some(action) = self.confirm.clone() else {
            return;
        };
        let (title, message, confirm_label) = match &action {
            ConfirmAction::ClearHistory => (
                "Clear all activity?",
                "This permanently removes backup and upload history from SQLite. Your archives and settings stay untouched.".to_string(),
                "Clear history",
            ),
            ConfirmAction::ClearSources => (
                "Remove every source?",
                "BackItUp will have nothing selected to protect until you add a file or folder again.".to_string(),
                "Clear sources",
            ),
            ConfirmAction::ClearExclusions => (
                "Remove every exclusion?",
                "Excluded files and folders will be included again on the next backup.".to_string(),
                "Clear exclusions",
            ),
            ConfirmAction::Disconnect { name, .. } => (
                "Disconnect this connector?",
                format!("{name} will stop receiving uploads. Non-secret settings are kept and can be reconnected later."),
                "Disconnect",
            ),
            ConfirmAction::ResetSettings => (
                "Reset all settings?",
                "Backup plan, appearance, schedule and upload defaults return to their defaults, and the daily task is removed. Sources, exclusions, connectors, history, archives and the stored password stay.".to_string(),
                "Reset settings",
            ),
        };
        egui::Area::new(Id::new("backitup-confirm-scrim"))
            .order(Order::Foreground)
            .fixed_pos(ctx.screen_rect().min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(ctx.screen_rect().size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(150));
            });
        let mut close = false;
        let mut confirm = false;
        egui::Area::new(Id::new("backitup-confirm"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border_strong))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(22))
                    .shadow(p.shadow)
                    .show(ui, |ui| {
                        ui.set_width(400.0);
                        ui.spacing_mut().item_spacing.y = 10.0;
                        ui.label(
                            RichText::new(title)
                                .font(theme::semibold(19.0))
                                .color(p.text),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(message)
                                    .font(theme::regular(13.0))
                                    .color(p.text_muted),
                            )
                            .wrap(),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            right_panel(ui, 36_f32, Align::Center, |ui| {
                                if button(ui, p, confirm_label, None, ButtonKind::Danger, true)
                                    .clicked()
                                {
                                    confirm = true;
                                }
                                if button(ui, p, "Keep it", None, ButtonKind::Secondary, true)
                                    .clicked()
                                {
                                    close = true;
                                }
                            });
                        });
                    });
            });
        if confirm {
            self.confirm = None;
            self.confirm_action(ctx, action);
        } else if close || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.confirm = None;
        }
    }

    fn page_home(&mut self, ui: &mut Ui, p: &Palette) {
        let width = ui.available_width();
        let mut run_backup = false;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new((width - 210.0).max(300.0), 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    page_heading(
                        ui,
                        p,
                        Page::Home,
                        "One calm place to see what is protected, where it lives, and what happened last.",
                    );
                },
            );
            right_panel(ui, 36_f32, Align::TOP, |ui| {
                if button(ui, p, "Run backup now", Some(Icon::Bolt), ButtonKind::Primary, !self.is_busy()).clicked() {
                    run_backup = true;
                }
            });
        });
        start_new_row(ui);
        if run_backup {
            self.spawn_backup();
        }
        ui.add_space(18.0);

        let active = self.active_job.as_ref();
        let last_success = self
            .snapshot
            .backups
            .iter()
            .find(|run| run.status == RunStatus::Success)
            .cloned();
        let plan = &self.snapshot.config.backup;
        let mut go_backup = false;
        let mut go_activity = false;
        card_frame(p).show(ui, |ui| {
            let hero_width = ui.available_width();
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new((hero_width - 116.0).max(280.0), 1.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.horizontal(|ui| {
                            badge(ui, p, "ACTIVE PLAN", p.lavender, p.lavender_soft);
                            if active.is_some() {
                                badge(ui, p, "Working", p.orange, p.orange_soft);
                            }
                        });
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(self.snapshot.config.archive_file_name())
                                .font(theme::semibold(25.0))
                                .color(p.text),
                        );
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            icon(ui, Icon::Folder, 14.0, p.text_faint);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.snapshot.config.archive_path().to_string_lossy())
                                        .font(theme::regular(12.5))
                                        .color(p.text_muted),
                                )
                                .truncate(),
                            );
                        });
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                            badge(ui, p, plan.format.label(), p.text_muted, p.surface_active);
                            badge(
                                ui,
                                p,
                                &format!("{} compression", plan.compression.label()),
                                p.text_muted,
                                p.surface_active,
                            );
                            if plan.allow_file_preload {
                                badge(ui, p, "RAM preload on", p.orange, p.orange_soft);
                            } else {
                                badge(ui, p, "RAM preload off", p.text_faint, p.surface_alt);
                            }
                            if self.snapshot.config.upload.auto_upload {
                                let target = self
                                    .snapshot
                                    .config
                                    .upload
                                    .connector_id
                                    .as_deref()
                                    .unwrap_or("no connector");
                                badge(ui, p, &format!("Auto-upload › {target}"), p.lavender, p.lavender_soft);
                            }
                        });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            match &last_success {
                                Some(run) => {
                                    badge(ui, p, "LAST SUCCESS", p.success, p.success_soft);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  ·  {} files  ·  {} in {}",
                                            time_short(run.started_at),
                                            run.backed_up_files,
                                            format_bytes(run.archive_bytes),
                                            format_duration(Duration::from_millis(run.duration_ms))
                                        ))
                                        .font(theme::regular(12.5))
                                        .color(p.text_muted),
                                    );
                                }
                                None => {
                                    ui.label(
                                        RichText::new("No backup has run yet. Add sources, then start your first backup.")
                                            .font(theme::regular(12.5))
                                            .color(p.text_muted),
                                    );
                                }
                            }
                        });
                    },
                );
                right_panel(ui, 82_f32, Align::Center, |ui| {
                    let (tile, _) = ui.allocate_exact_size(Vec2::splat(82.0), Sense::hover());
                    ui.painter().rect_filled(tile, CornerRadius::same(24), p.orange_soft);
                    ui.painter().circle_stroke(tile.center(), 31.0, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(p.orange.r(), p.orange.g(), p.orange.b(), 80)));
                    paint_icon(ui.painter(), Icon::Drive, Rect::from_center_size(tile.center(), Vec2::splat(38.0)), p.orange);
                });
            });
            start_new_row(ui);
            ui.add_space(8.0);
            divider(ui, p);
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if small_button(ui, p, "Tune backup plan", Some(Icon::Settings), ButtonKind::Ghost, true).clicked() {
                    go_backup = true;
                }
                if small_button(ui, p, "Manage sources", Some(Icon::Folder), ButtonKind::Ghost, true).clicked() {
                    self.page = Page::Sources;
                }
                if small_button(ui, p, "Open archive tools", Some(Icon::Archive), ButtonKind::Ghost, true).clicked() {
                    self.page = Page::Archive;
                }
            });
        });
        if go_backup {
            self.page = Page::Backup;
        }
        ui.add_space(14.0);

        let ready_connectors: Vec<String> = self
            .snapshot
            .connectors
            .iter()
            .filter(|view| view.status.connected)
            .map(|view| view.descriptor.name.to_string())
            .collect();
        let source_count = self.snapshot.sources.len();
        let destination_detail = if ready_connectors.is_empty() {
            "Add a local, NAS or cloud copy".to_string()
        } else {
            ready_connectors.join(" · ")
        };
        let preload_detail = if plan.allow_file_preload {
            format!(
                "{} budget · {} served from memory",
                format_bytes((plan.preload_cache_gb.max(0.0) * 1024.0 * 1024.0 * 1024.0) as u64),
                last_success
                    .as_ref()
                    .map(|run| format_bytes(run.preload_hit_bytes))
                    .unwrap_or_else(|| "—".into())
            )
        } else {
            "Turn on for faster small-file backups".to_string()
        };
        ui.columns(4, |columns| {
            stat_card(
                &mut columns[0],
                p,
                Icon::Clock,
                "LAST BACKUP",
                &last_success
                    .as_ref()
                    .map(|run| time_short(run.started_at))
                    .unwrap_or_else(|| "Not yet".into()),
                &last_success
                    .as_ref()
                    .map(|run| {
                        format!(
                            "{} of {} files in {}",
                            run.backed_up_files,
                            run.total_files,
                            format_duration(Duration::from_millis(run.duration_ms))
                        )
                    })
                    .unwrap_or_else(|| "Run your first backup".into()),
                p.orange,
                p.orange_soft,
            );
            stat_card(
                &mut columns[1],
                p,
                Icon::Archive,
                "LATEST ARCHIVE",
                &last_success
                    .as_ref()
                    .map(|run| format_bytes(run.archive_bytes))
                    .unwrap_or_else(|| "—".into()),
                &last_success
                    .as_ref()
                    .map(|run| {
                        format!(
                            "{} files protected in the last archive",
                            run.backed_up_files
                        )
                    })
                    .unwrap_or_else(|| "Nothing archived yet".into()),
                p.lavender,
                p.lavender_soft,
            );
            let preload_value = match (&last_success, plan.allow_file_preload) {
                (Some(run), true) if run.preload_hit_files > 0 => {
                    format!("{} files", run.preload_hit_files)
                }
                (_, true) => "Armed".into(),
                (_, false) => "Off".into(),
            };
            stat_card(
                &mut columns[2],
                p,
                Icon::Bolt,
                "RAM PRELOAD",
                &preload_value,
                &preload_detail,
                p.success,
                p.success_soft,
            );
            stat_card(
                &mut columns[3],
                p,
                Icon::Cloud,
                "DESTINATIONS",
                &format!("{} ready", ready_connectors.len()),
                &destination_detail,
                p.orange,
                p.orange_soft,
            );
        });
        ui.add_space(16.0);

        let lower_width = ui.available_width();
        let left_width = ((lower_width - 14.0) * 0.54).max(320.0);
        let right_width = (lower_width - 14.0 - left_width).max(260.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left_width, 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        card_title(ui, p, Icon::Spark, "Plan at a glance", "The settings that shape the next archive.");
                        ui.add_space(8.0);
                        key_value_row(ui, p, Icon::Folder, "Sources", &format!("{} selected path{}", source_count, if source_count == 1 { "" } else { "s" }), "files & folders");
                        key_value_row(ui, p, Icon::Shield, "Exclusions", &format!("{} rule{}", self.snapshot.exclusions.len(), if self.snapshot.exclusions.len() == 1 { "" } else { "s" }), "substrings or globs");
                        key_value_row(ui, p, Icon::Archive, "Format", plan.format.label(), plan.format.description());
                        key_value_row(ui, p, Icon::Bolt, "Compression", plan.compression.label(), match plan.compression {
                            CompressionLevel::None => "Stored for maximum speed",
                            CompressionLevel::Fast => "Light compression, quick writes",
                            CompressionLevel::Normal => "Balanced size and speed",
                            CompressionLevel::High => "Smallest archive, slower",
                        });
                        key_value_row(ui, p, Icon::Bolt, "RAM preload", if plan.allow_file_preload { "On" } else { "Off" }, if plan.allow_file_preload { "Small files overlap reads with archive writes" } else { "No extra memory used" });
                        key_value_row(ui, p, Icon::Shield, "Snapshots", &format!("Keep {}", plan.keep_snapshots), plan.on_disk_full.label());
                        key_value_row(ui, p, Icon::Folder, "Git rules", if plan.respect_gitignore { "Honor .gitignore" } else { "Off" }, "Repository ignores are applied to folder sources");
                        key_value_row(ui, p, Icon::Shield, "Encryption", if plan.encrypt { "On" } else { "Off" }, "Password-protected age container");
                        key_value_row(ui, p, Icon::Cloud, "Auto-upload", if self.snapshot.config.upload.auto_upload { "After every successful backup" } else { "Off" }, &format!("Remote name: {}", self.snapshot.config.remote_file_name()));
                    });
                },
            );
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(
                Vec2::new(right_width, 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                card_title(ui, p, Icon::Activity, "Recent activity", "Runs recorded in your local SQLite history.");
                            });
                            right_panel(ui, 30_f32, Align::TOP, |ui| {
                                if small_button(ui, p, "View all", None, ButtonKind::Link, true).clicked() {
                                    go_activity = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        if self.snapshot.backups.is_empty() {
                            empty_state(ui, p, Icon::Activity, "No runs yet", "Your first backup will appear here with its files, size and duration.");
                        } else {
                            for run in self.snapshot.backups.iter().take(5) {
                                activity_mini_row(ui, p, run);
                            }
                        }
                    });
                },
            );
        });
        if go_activity {
            self.page = Page::Activity;
        }
        ui.add_space(16.0);

        card_frame(p).show(ui, |ui| {
            card_title(ui, p, Icon::Bolt, "The fast path stays fast", "Rust, bounded memory and a single archive pass — no Electron, no index rebuild, no redundant disk reads for preloaded files.");
            ui.add_space(8.0);
            ui.columns(3, |columns| {
                performance_step(&mut columns[0], p, "01", "Scan once", "A deterministic walk builds the file tree once, pruning exclusions and never following junctions.");
                performance_step(&mut columns[1], p, "02", "Preload in RAM", "Small files are read ahead in parallel inside a strict byte budget. The writer consumes shared buffers without copying.");
                performance_step(&mut columns[2], p, "03", "Stream & swap", "One-megabyte buffers feed ZIP or TAR.ZST while checks pause/resume stay responsive. A finished archive atomically replaces the old one.");
            });
        });
    }
    fn page_backup(&mut self, ui: &mut Ui, p: &Palette) {
        let width = ui.available_width();
        let dirty = self.backup_dirty();
        let mut save_clicked = false;
        let mut run_clicked = false;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new((width - 310.0).max(300.0), 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    page_heading(
                        ui,
                        p,
                        Page::Backup,
                        "Tune the archive name, location, compression and RAM preload. Defaults favour speed; everything is stored in SQLite.",
                    );
                },
            );
            right_panel(ui, 36_f32, Align::TOP, |ui| {
                if button(ui, p, "Run backup", Some(Icon::Bolt), ButtonKind::Secondary, !self.is_busy()).clicked() {
                    run_clicked = true;
                }
                if button(
                    ui,
                    p,
                    if dirty { "Save changes" } else { "Saved" },
                    if dirty { Some(Icon::Check) } else { None },
                    ButtonKind::Primary,
                    dirty,
                )
                .clicked()
                {
                    save_clicked = true;
                }
            });
        });
        start_new_row(ui);
        if save_clicked && !self.save_backup_draft() {
            return;
        }
        if run_clicked {
            self.spawn_backup();
        }
        if self.backup_dirty() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                badge(ui, p, "UNSAVED", p.warning, p.warning_soft);
                ui.label(
                    RichText::new(
                        "Your draft differs from the saved plan. “Run backup” saves it first.",
                    )
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
                );
            });
        }
        ui.add_space(16.0);
        let mut browse_output = false;
        let mut local_format_changed = false;
        let mut local_compression_changed = false;
        ui.columns(2, |columns| {
            // Left: destination and archive encoding.
            columns[0].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Folder, "Destination", "Where the finished archive is written.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Save backups to", "A local folder, another drive or a mapped network share.");
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let input_width = (ui.available_width() - 94.0).max(160.0);
                        text_input(ui, p, &mut self.save_location_draft, r"C:\Users\you\Downloads", input_width);
                        if button(ui, p, "Browse", Some(Icon::Folder), ButtonKind::Secondary, true).clicked() {
                            browse_output = true;
                        }
                    });
                    ui.add_space(10.0);
                    setting_label(ui, p, "Archive name", "The extension is added automatically. Known extensions are replaced, not duplicated.");
                    ui.add_space(2.0);
                    text_input(ui, p, &mut self.backup_draft.archive_name, "BackItUp Backup", ui.available_width());
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if small_button(ui, p, "Default name", Some(Icon::Clock), ButtonKind::Ghost, true).clicked() {
                            self.backup_draft.archive_name = backitup_core::DEFAULT_ARCHIVE_NAME.into();
                        }
                        if small_button(ui, p, "Open save folder", Some(Icon::External), ButtonKind::Ghost, true).clicked() {
                            let folder = PathBuf::from(self.save_location_draft.trim());
                            self.open_reporting(&folder);
                        }
                        if small_button(ui, p, "Show backup file", Some(Icon::Search), ButtonKind::Ghost, true).clicked() {
                            let latest = self
                                .snapshot
                                .backups
                                .iter()
                                .filter(|run| run.status == RunStatus::Success)
                                .filter_map(|run| run.archive_path.as_deref().map(PathBuf::from))
                                .find(|path| path.is_file());
                            match latest {
                                Some(path) => self.show_reporting(&path),
                                None => self.toast(ToastKind::Warning, "No finished backup file was found."),
                            }
                        }
                    });
                    ui.add_space(8.0);
                    inset_frame(p).show(ui, |ui| {
                        ui.label(RichText::new("OUTPUT").font(theme::semibold(10.0)).color(p.text_faint));
                        let extension = if self.backup_draft.encrypt {
                            format!("{}.age", self.backup_draft.format.extension())
                        } else {
                            self.backup_draft.format.extension().to_string()
                        };
                        ui.label(
                            RichText::new(format!(
                                "{}.{}",
                                backitup_core::strip_archive_extensions(self.backup_draft.archive_name.trim()),
                                extension
                            ))
                            .font(theme::medium(12.5))
                            .color(p.text),
                        );
                    });
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Archive, "Format & compression", "Both formats stream directly to disk and support safe restore.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Archive format", "");
                    ui.add_space(2.0);
                    let mut selected = if self.backup_draft.format == ArchiveFormat::Zip { 0 } else { 1 };
                    if segmented(ui, p, &["ZIP", "TAR.ZST"], &mut selected, true) {
                        self.backup_draft.format = if selected == 0 { ArchiveFormat::Zip } else { ArchiveFormat::TarZst };
                        local_format_changed = true;
                    }
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(self.backup_draft.format.description())
                                .font(theme::regular(12.0))
                                .color(p.text_muted),
                        )
                        .wrap(),
                    );
                    ui.add_space(12.0);
                    setting_label(ui, p, "Compression", "");
                    ui.add_space(2.0);
                    let mut level = match self.backup_draft.compression {
                        CompressionLevel::None => 0usize,
                        CompressionLevel::Fast => 1,
                        CompressionLevel::Normal => 2,
                        CompressionLevel::High => 3,
                    };
                    if segmented(ui, p, &["None", "Fast", "Normal", "High"], &mut level, true) {
                        self.backup_draft.compression = match level {
                            0 => CompressionLevel::None,
                            1 => CompressionLevel::Fast,
                            2 => CompressionLevel::Normal,
                            _ => CompressionLevel::High,
                        };
                        local_compression_changed = true;
                    }
                    ui.add_space(4.0);
                    let note = match (self.backup_draft.format, self.backup_draft.compression) {
                        (ArchiveFormat::Zip, CompressionLevel::None) => "ZIP entries are stored without deflate — the fastest option and easiest to inspect.",
                        (ArchiveFormat::Zip, CompressionLevel::Fast) => "ZIP deflate at level 1: a light squeeze with little CPU cost.",
                        (ArchiveFormat::Zip, CompressionLevel::Normal) => "ZIP deflate at level 6: balanced size and CPU time.",
                        (ArchiveFormat::Zip, CompressionLevel::High) => "ZIP deflate at level 9: smallest ZIP, noticeably more CPU.",
                        (ArchiveFormat::TarZst, CompressionLevel::None) => "TAR.ZST always compresses; None uses Zstandard's fastest negative level.",
                        (ArchiveFormat::TarZst, CompressionLevel::Fast) => "TAR.ZST at Zstandard level 2: quick, compact archives.",
                        (ArchiveFormat::TarZst, CompressionLevel::Normal) => "TAR.ZST at Zstandard level 7: a strong default for large backups.",
                        (ArchiveFormat::TarZst, CompressionLevel::High) => "TAR.ZST at Zstandard level 22: smallest archives, slowest writes.",
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(note)
                                .font(theme::regular(12.0))
                                .color(p.text_muted),
                        )
                        .wrap(),
                    );
                });
            });
            // Right: performance and readiness.
            columns[1].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Bolt, "Performance path", "Keep small-file backups moving without letting memory grow unbounded.");
                    ui.add_space(12.0);
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("RAM preload").font(theme::medium(13.5)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Read small files ahead in parallel and serve them to the archive writer from memory.")
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.backup_draft.allow_file_preload, true);
                        },
                    );
                    ui.add_space(10.0);
                    ui.add_enabled_ui(self.backup_draft.allow_file_preload, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Cache budget").font(theme::regular(12.5)).color(p.text_muted));
                            right_panel(ui, 20_f32, Align::Center, |ui| {
                                ui.label(
                                    RichText::new(format!("{:.2} GB", self.backup_draft.preload_cache_gb))
                                        .font(theme::semibold(13.0))
                                        .color(if self.backup_draft.allow_file_preload { p.orange } else { p.text_faint }),
                                );
                            });
                        });
                        ui.add(
                            egui::Slider::new(&mut self.backup_draft.preload_cache_gb, 0.25..=16.0)
                                .step_by(0.25)
                                .show_value(false),
                        );
                        let config = PreloadConfig::from_gb(self.backup_draft.preload_cache_gb);
                        ui.horizontal_wrapped(|ui| {
                            badge(ui, p, &format!("up to {} per file", format_bytes(config.max_file_bytes)), p.orange, p.orange_soft);
                            badge(ui, p, &format!("{} background readers", config.workers), p.text_muted, p.surface_active);
                            badge(ui, p, &format!("cache cap {}", format_bytes(config.capacity_bytes)), p.text_muted, p.surface_active);
                        });
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new("Preload is a speed boost, not a requirement. Larger files and any failed prefetch fall back to direct streaming. On a slow spinning disk, leaving it off avoids read-head contention.")
                                    .font(theme::regular(11.5))
                                    .color(p.text_faint),
                            )
                            .wrap(),
                        );
                    });
                    if let Some(run) = self.snapshot.backups.iter().find(|run| run.status == RunStatus::Success) {
                        if run.preload_hit_files > 0 {
                            ui.add_space(8.0);
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Last run: {} served from RAM across {} files.",
                                    format_bytes(run.preload_hit_bytes),
                                    run.preload_hit_files
                                ))
                                .font(theme::regular(11.5))
                                .color(p.text_faint),
                            );
                        }
                    }
                    ui.add_space(12.0);
                    divider(ui, p);
                    ui.add_space(6.0);
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Skip unreadable files").font(theme::medium(13.5)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Continue when a file is locked or disappears, and list it as skipped in history. Off means the backup fails instead.")
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.backup_draft.skip_files_on_error, true);
                        },
                    );
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Archive, "Snapshots, Git rules & security", "Keep history without losing control of disk space.");
                    ui.add_space(10.0);
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Respect .gitignore").font(theme::medium(13.0)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("For Git repositories, also skip files ignored by .gitignore files and .git/info/exclude. Hidden files that Git would keep remain included.")
                                        .font(theme::regular(11.5))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.backup_draft.respect_gitignore, true);
                        },
                    );
                    ui.add_space(10.0);
                    split_row(
                        ui,
                        86.0,
                        24.0,
                        Align::Center,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Snapshots to keep").font(theme::medium(13.0)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("1 keeps the current fixed filename and overwrites it. 2 or more writes timestamped archives and keeps only the newest N for this name in this folder.")
                                        .font(theme::regular(11.5))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.backup_draft.keep_snapshots)
                                    .range(1..=MAX_KEEP_SNAPSHOTS)
                                    .speed(1),
                            );
                        },
                    );
                    ui.add_space(10.0);
                    setting_label(ui, p, "If storage runs out", "The action only happens after a real storage-full failure while writing. Existing archives are never deleted pre-emptively.");
                    ui.add_space(2.0);
                    let mut policy = if self.backup_draft.on_disk_full == DiskFullPolicy::Fail {
                        0usize
                    } else {
                        1usize
                    };
                    if segmented(ui, p, &["Fail current backup", "Delete oldest snapshot"], &mut policy, true) {
                        self.backup_draft.on_disk_full = if policy == 0 {
                            DiskFullPolicy::Fail
                        } else {
                            DiskFullPolicy::DeleteOldest
                        };
                    }
                    ui.add_space(10.0);
                    divider(ui, p);
                    ui.add_space(6.0);
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Encrypt archives").font(theme::medium(13.0)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Wraps ZIP or TAR.ZST in a password-protected age container (.age). Manage the stored password in Settings › Archive encryption.")
                                        .font(theme::regular(11.5))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.backup_draft.encrypt, true);
                        },
                    );
                    if self.backup_draft.encrypt && !self.snapshot.archive_password_set {
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            badge(ui, p, "PASSWORD NEEDED", p.warning, p.warning_soft);
                            ui.label(RichText::new("Set the archive password in Settings before running this plan.").font(theme::regular(11.5)).color(p.text_muted));
                        });
                    }
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Spark, "Ready when you are", "Running a backup saves pending plan changes first.");
                    ui.add_space(10.0);
                    ui.label(RichText::new("On disk, the archive is built as a hidden sibling temporary file. Only after it is complete and flushed does it atomically replace the previous archive.").font(theme::regular(12.0)).color(p.text_muted));
                    ui.add_space(12.0);
                    if button_full(ui, p, "Run backup now", Some(Icon::Bolt), ButtonKind::Primary, !self.is_busy()).clicked() {
                        run_clicked = true;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Prefer automation? Everything here is also available through `backitup settings set` and `backitup backup`.")
                            .font(theme::regular(11.5))
                            .color(p.text_faint),
                    );
                });
            });
        });
        let _ = (local_format_changed, local_compression_changed);
        if browse_output {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Choose where finished archives are saved")
                .pick_folder()
            {
                self.save_location_draft = folder.to_string_lossy().to_string();
                self.backup_draft.save_location = folder;
            }
        }
        ui.add_space(14.0);
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(ui, p, Icon::Spark, "Run commands after backup", "Optional. Programs start detached when the backup finishes or fails; arguments use shell-style quoting.");
            ui.add_space(10.0);
            hook_editor(ui, p, "After a successful backup", &mut self.backup_draft.on_success);
            ui.add_space(8.0);
            hook_editor(ui, p, "After a failed or cancelled backup", &mut self.backup_draft.on_failure);
        });
        if run_clicked {
            self.spawn_backup();
        }
    }
    fn page_sources(&mut self, ui: &mut Ui, p: &Palette) {
        let width = ui.available_width();
        let mut add_folder = false;
        let mut add_files = false;
        let mut request_clear = false;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new((width - 320.0).max(300.0), 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    page_heading(
                        ui,
                        p,
                        Page::Sources,
                        "Add files and whole folders. BackItUp archives each source under its own name and keeps empty folders.",
                    );
                },
            );
            right_panel(ui, 36_f32, Align::TOP, |ui| {
                if button(ui, p, "Add folder", Some(Icon::Plus), ButtonKind::Primary, !self.is_busy()).clicked() {
                    add_folder = true;
                }
                if button(ui, p, "Add files", Some(Icon::File), ButtonKind::Secondary, !self.is_busy()).clicked() {
                    add_files = true;
                }
                if !self.snapshot.sources.is_empty()
                    && button(ui, p, "Clear all", Some(Icon::Trash), ButtonKind::Ghost, !self.is_busy()).clicked()
                {
                    request_clear = true;
                }
            });
        });
        start_new_row(ui);
        if add_folder {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Choose a folder to protect")
                .pick_folder()
            {
                match self.service.add_source(&folder.to_string_lossy()) {
                    Ok((path, added)) => {
                        if let Err(err) = self.reload() {
                            self.toast(ToastKind::Error, err);
                        }
                        self.toast(
                            if added {
                                ToastKind::Success
                            } else {
                                ToastKind::Info
                            },
                            if added {
                                format!("Added {path}")
                            } else {
                                format!("Already included: {path}")
                            },
                        );
                    }
                    Err(err) => {
                        self.toast(ToastKind::Error, format!("Could not add folder: {err}"))
                    }
                }
            }
        }
        if add_files {
            let picked = rfd::FileDialog::new()
                .set_title("Choose files to protect")
                .pick_files()
                .unwrap_or_default();
            let mut added_count = 0usize;
            let mut errors = Vec::new();
            for file in picked {
                match self.service.add_source(&file.to_string_lossy()) {
                    Ok((_, true)) => added_count += 1,
                    Ok((_, false)) => {}
                    Err(err) => errors.push(format!("{}: {err}", file.display())),
                }
            }
            if added_count > 0 {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
            }
            if !errors.is_empty() {
                self.toast(ToastKind::Error, errors.join(" · "));
            } else if added_count > 0 {
                self.toast(
                    ToastKind::Success,
                    format!(
                        "Added {added_count} file{}.",
                        if added_count == 1 { "" } else { "s" }
                    ),
                );
            }
        }
        if request_clear {
            self.confirm = Some(ConfirmAction::ClearSources);
        }
        ui.add_space(16.0);
        let mut remove_source: Option<String> = None;
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    card_title(ui, p, Icon::Folder, "Included files & folders", "Everything here is scanned on each backup; nothing is copied until you run one.");
                });
                right_panel(ui, 24_f32, Align::Center, |ui| {
                    badge(ui, p, &format!("{} SOURCES", self.snapshot.sources.len()), p.text_muted, p.surface_active);
                });
            });
            ui.add_space(12.0);
            if self.snapshot.sources.is_empty() {
                empty_state(
                    ui,
                    p,
                    Icon::Folder,
                    "Nothing is selected yet",
                    "Add a folder for documents, photos or projects, or pick individual files. The CLI equivalent is `backitup sources add <PATH>`.",
                );
            } else {
                for source in &self.snapshot.sources {
                    let path = Path::new(source);
                    let name = path
                        .file_name()
                        .map(|value| value.to_string_lossy().to_string())
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| source.clone());
                    let parent = path
                        .parent()
                        .map(|value| value.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let is_dir = path.is_dir();
                    Frame::new()
                        .fill(p.surface_alt)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(11))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                soft_icon_tile(
                                    ui,
                                    p,
                                    if is_dir { Icon::Folder } else { Icon::File },
                                    if is_dir { p.orange } else { p.lavender },
                                    if is_dir { p.orange_soft } else { p.lavender_soft },
                                    32.0,
                                );
                                ui.add_space(4.0);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(RichText::new(name).font(theme::medium(13.5)).color(p.text));
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(if parent.is_empty() { source.clone() } else { parent })
                                                .font(theme::regular(11.0))
                                                .color(p.text_faint),
                                        )
                                        .truncate(),
                                    );
                                });
                                right_panel(ui, 32_f32, Align::Center, |ui| {
                                    if icon_button(ui, p, Icon::Trash, "Remove this source").clicked() {
                                        remove_source = Some(source.clone());
                                    }
                                    badge(ui, p, if is_dir { "FOLDER" } else { "FILE" }, p.text_faint, p.surface_active);
                                });
                            });
                        });
                    ui.add_space(6.0);
                }
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Tip: avoid adding a folder and one of its children separately. Symbolic links and junctions are skipped to prevent loops.")
                        .font(theme::regular(11.5))
                        .color(p.text_faint),
                );
            }
        });
        if let Some(source) = remove_source {
            match self.service.remove_source(&source) {
                Ok(_) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, format!("Removed {source}"));
                }
                Err(err) => self.toast(ToastKind::Error, format!("Could not remove source: {err}")),
            }
        }
        ui.add_space(14.0);

        let mut add_exclusion = false;
        let mut request_clear_exclusions = false;
        let mut remove_exclusion: Option<String> = None;
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    card_title(ui, p, Icon::Shield, "Exclusions", "Skip noise before it is scanned. Plain text matches anywhere in a path; globs match names and folders.");
                });
                right_panel(ui, 30_f32, Align::Center, |ui| {
                    if !self.snapshot.exclusions.is_empty()
                        && small_button(ui, p, "Clear all", Some(Icon::Trash), ButtonKind::Ghost, !self.is_busy()).clicked()
                    {
                        request_clear_exclusions = true;
                    }
                });
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let input_width = (ui.available_width() - 104.0).max(160.0);
                let response = text_input(
                    ui,
                    p,
                    &mut self.new_exclusion_draft,
                    r"e.g. node_modules, *.tmp or cache/**",
                    input_width,
                );
                let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if button(ui, p, "Add", Some(Icon::Plus), ButtonKind::Secondary, !self.new_exclusion_draft.trim().is_empty() && !self.is_busy()).clicked() || enter {
                    add_exclusion = true;
                }
            });
            ui.add_space(10.0);
            if self.snapshot.exclusions.is_empty() {
                inset_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new("No exclusions. Temporary files, build caches and node_modules will be archived if they live inside a source.")
                            .font(theme::regular(12.0))
                            .color(p.text_muted),
                    );
                });
            } else {
                for pattern in &self.snapshot.exclusions {
                    Frame::new()
                        .fill(p.surface_alt)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                icon(ui, Icon::Shield, 16.0, p.lavender);
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(pattern)
                                        .font(theme::medium(12.5))
                                        .color(p.text),
                                );
                                right_panel(ui, 32_f32, Align::Center, |ui| {
                                    if icon_button(ui, p, Icon::X, "Remove exclusion").clicked() {
                                        remove_exclusion = Some(pattern.clone());
                                    }
                                    badge(ui, p, if pattern.contains(['*', '?', '[', '{']) { "GLOB" } else { "SUBSTRING" }, p.text_faint, p.surface_active);
                                });
                            });
                        });
                    ui.add_space(6.0);
                }
            }
        });
        if request_clear_exclusions {
            self.confirm = Some(ConfirmAction::ClearExclusions);
        }
        if add_exclusion {
            let pattern = self.new_exclusion_draft.trim().to_string();
            match self.service.add_exclusion(&pattern) {
                Ok(_) => {
                    self.new_exclusion_draft.clear();
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, format!("Exclusion added: {pattern}"));
                }
                Err(err) => self.toast(ToastKind::Error, format!("Could not add exclusion: {err}")),
            }
        }
        if let Some(pattern) = remove_exclusion {
            match self.service.remove_exclusion(&pattern) {
                Ok(_) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.toast(ToastKind::Success, format!("Exclusion removed: {pattern}"));
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not remove exclusion: {err}"),
                ),
            }
        }
    }
    fn page_activity(&mut self, ui: &mut Ui, p: &Palette) {
        let width = ui.available_width();
        let mut clear_requested = false;
        let has_history = !self.snapshot.backups.is_empty() || !self.snapshot.transfers.is_empty();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new((width - 210.0).max(300.0), 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    page_heading(
                        ui,
                        p,
                        Page::Activity,
                        "Backup runs and uploads are recorded in SQLite with files, sizes, timings, skipped paths and errors.",
                    );
                },
            );
            right_panel(ui, 36_f32, Align::TOP, |ui| {
                if has_history
                    && button(ui, p, "Clear history", Some(Icon::Trash), ButtonKind::Danger, !self.is_busy()).clicked()
                {
                    clear_requested = true;
                }
            });
        });
        start_new_row(ui);
        if clear_requested {
            self.confirm = Some(ConfirmAction::ClearHistory);
        }
        ui.add_space(16.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(260.0, 36.0),
                Layout::top_down(Align::Min),
                |ui| {
                    let mut tab = if self.activity_tab == ActivityTab::Backups {
                        0
                    } else {
                        1
                    };
                    if segmented(ui, p, &["Backup runs", "Uploads"], &mut tab, true) {
                        self.activity_tab = if tab == 0 {
                            ActivityTab::Backups
                        } else {
                            ActivityTab::Uploads
                        };
                    }
                },
            );
            right_panel(ui, 36_f32, Align::Center, |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(188.0, 36.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        let mut filter = match self.history_filter {
                            HistoryFilter::All => 0,
                            HistoryFilter::Success => 1,
                            HistoryFilter::Failed => 2,
                        };
                        if segmented(ui, p, &["All", "Success", "Failed"], &mut filter, true) {
                            let next = match filter {
                                0 => HistoryFilter::All,
                                1 => HistoryFilter::Success,
                                _ => HistoryFilter::Failed,
                            };
                            self.history_filter = next;
                            if let Err(err) = self.reload() {
                                self.toast(ToastKind::Error, err);
                            }
                        }
                    },
                );
            });
        });
        ui.add_space(12.0);
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            match self.activity_tab {
                ActivityTab::Backups => {
                    if self.snapshot.backups.is_empty() {
                        empty_state(
                            ui,
                            p,
                            Icon::Activity,
                            "No backup runs to show",
                            "Once a backup starts, its progress and outcome are saved here automatically.",
                        );
                    } else {
                        let fixed = 88.0 + 150.0 + 72.0 + 88.0 + 80.0 + 18.0;
                        let detail_width = (ui.available_width() - fixed).max(140.0);
                        ui.horizontal(|ui| {
                            table_text(ui, 88.0, "STATUS", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 150.0, "STARTED", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 72.0, "FILES", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 88.0, "ARCHIVE", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 80.0, "TIME", p.text_faint, theme::semibold(10.0));
                            table_text(ui, detail_width, "DETAIL", p.text_faint, theme::semibold(10.0));
                        });
                        ui.add_space(6.0);
                        divider(ui, p);
                        for run in &self.snapshot.backups {
                            let (color, soft, label) = run_status_colors(p, run.status);
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(Vec2::new(88.0, 24.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.set_min_width(88.0);
                                    badge(ui, p, label, color, soft);
                                });
                                table_text(ui, 150.0, &time_short(run.started_at), p.text, theme::regular(12.5));
                                table_text(ui, 72.0, &format!("{}/{}", run.backed_up_files, run.total_files), p.text, theme::regular(12.5));
                                table_text(ui, 88.0, &format_bytes(run.archive_bytes), p.text, theme::regular(12.5));
                                table_text(ui, 80.0, &format_duration(Duration::from_millis(run.duration_ms)), p.text_muted, theme::regular(12.0));
                                let detail = if run.status == RunStatus::Success {
                                    run.archive_path.clone().unwrap_or_default()
                                } else {
                                    run.error.clone().unwrap_or_else(|| "No error message recorded.".into())
                                };
                                ui.allocate_ui_with_layout(Vec2::new(detail_width, 24.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(detail)
                                                .font(theme::regular(12.0))
                                                .color(if run.status == RunStatus::Success { p.text_muted } else { p.danger }),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                            if run.skipped_files_count > 0 {
                                let names = run
                                    .skipped
                                    .iter()
                                    .take(2)
                                    .map(|skipped| skipped.path.clone())
                                    .collect::<Vec<_>>()
                                    .join("  ·  ");
                                ui.horizontal(|ui| {
                                    ui.add_space(96.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} skipped{}",
                                                run.skipped_files_count,
                                                if names.is_empty() { String::new() } else { format!(": {names}") }
                                            ))
                                            .font(theme::regular(11.0))
                                            .color(p.warning),
                                        )
                                        .truncate(),
                                    );
                                });
                            }
                            if run.preload_hit_files > 0 {
                                ui.horizontal(|ui| {
                                    ui.add_space(96.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "RAM preload served {} ({} files)",
                                            format_bytes(run.preload_hit_bytes),
                                            run.preload_hit_files
                                        ))
                                        .font(theme::regular(11.0))
                                        .color(p.orange),
                                    );
                                });
                            }
                            ui.add_space(6.0);
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
                            ui.add_space(6.0);
                        }
                    }
                }
                ActivityTab::Uploads => {
                    if self.snapshot.transfers.is_empty() {
                        empty_state(
                            ui,
                            p,
                            Icon::Cloud,
                            "No uploads yet",
                            "Configure a local, NAS or cloud connector and BackItUp will record each transfer here.",
                        );
                    } else {
                        let fixed = 88.0 + 150.0 + 112.0 + 86.0 + 78.0 + 18.0;
                        let file_width = (ui.available_width() - fixed).max(140.0);
                        ui.horizontal(|ui| {
                            table_text(ui, 88.0, "STATUS", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 150.0, "STARTED", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 112.0, "CONNECTOR", p.text_faint, theme::semibold(10.0));
                            table_text(ui, file_width, "REMOTE FILE", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 86.0, "SENT", p.text_faint, theme::semibold(10.0));
                            table_text(ui, 78.0, "TIME", p.text_faint, theme::semibold(10.0));
                        });
                        ui.add_space(6.0);
                        divider(ui, p);
                        for transfer in &self.snapshot.transfers {
                            let (color, soft, label) = run_status_colors(p, transfer.status);
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(Vec2::new(88.0, 24.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.set_min_width(88.0);
                                    badge(ui, p, label, color, soft);
                                });
                                table_text(ui, 150.0, &time_short(transfer.started_at), p.text, theme::regular(12.5));
                                table_text(ui, 112.0, &transfer.connector_id, p.text, theme::regular(12.5));
                                ui.allocate_ui_with_layout(Vec2::new(file_width, 24.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&transfer.remote_name)
                                                .font(theme::regular(12.5))
                                                .color(p.text),
                                        )
                                        .truncate(),
                                    );
                                });
                                table_text(ui, 86.0, &format_bytes(transfer.bytes_sent), p.text, theme::regular(12.5));
                                table_text(ui, 78.0, &format_duration(Duration::from_millis(transfer.duration_ms)), p.text_muted, theme::regular(12.0));
                            });
                            let mut detail = transfer
                                .error
                                .clone()
                                .or_else(|| transfer.remote_url.clone())
                                .or_else(|| transfer.remote_id.clone())
                                .unwrap_or_default();
                            if let Some(account) = &transfer.account {
                                detail = format!("{account}  {detail}");
                            }
                            if !detail.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.add_space(96.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(detail)
                                                .font(theme::regular(11.0))
                                                .color(if transfer.error.is_some() { p.danger } else { p.text_faint }),
                                        )
                                        .truncate(),
                                    );
                                });
                            }
                            ui.add_space(6.0);
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
                            ui.add_space(6.0);
                        }
                    }
                }
            }
        });
    }
    fn page_connectors(&mut self, ui: &mut Ui, p: &Palette) {
        let width = ui.available_width();
        page_heading(
            ui,
            p,
            Page::Connectors,
            "Local copies, network shares and cloud providers share one connector interface. Secrets go to Windows Credential Manager; SQLite stores only non-secret settings and history.",
        );
        ui.add_space(16.0);
        let views = self.snapshot.connectors.clone();
        let selected_id = self.selected_connector.clone();
        let left_width = 286.0;
        let right_width = (width - left_width - 14.0).max(360.0);
        let mut select: Option<String> = None;
        let mut connect_clicked = false;
        let mut test_clicked = false;
        let mut upload_clicked = false;
        let mut disconnect_clicked = false;
        let mut local_browse = false;
        let mut import_google = false;
        let mut save_upload = false;
        let mut active_change: Option<(String, bool)> = None;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left_width, 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(RichText::new("DESTINATIONS").font(theme::semibold(10.0)).color(p.text_faint));
                        ui.add_space(4.0);
                        for view in &views {
                            let selected = selected_id.as_deref() == Some(view.descriptor.id);
                            if connector_list_item(ui, p, view, selected) {
                                select = Some(view.descriptor.id.to_string());
                            }
                            ui.add_space(6.0);
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("One trait, any provider. Adding OneDrive or Dropbox means implementing the connector and registering it; the job engine, CLI and this screen stay unchanged.")
                                .font(theme::regular(11.5))
                                .color(p.text_faint),
                        );
                    });
                },
            );
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(
                Vec2::new(right_width, 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    let Some(view) = views
                        .iter()
                        .find(|view| selected_id.as_deref() == Some(view.descriptor.id))
                    else {
                        card_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            empty_state(ui, p, Icon::Cloud, "Choose a destination", "Pick a connector from the list to configure it.");
                        });
                        return;
                    };
                    let id = view.descriptor.id;
                    let (accent, soft) = connector_colors(p, view.descriptor.icon);
                    let (status_text, status_color, status_soft) = if !view.descriptor.available {
                        ("PLANNED", p.text_faint, p.surface_active)
                    } else if view.status.connected {
                        ("READY", p.success, p.success_soft)
                    } else if view.status.configured {
                        ("ACTION NEEDED", p.warning, p.warning_soft)
                    } else {
                        ("NOT SET UP", p.orange, p.orange_soft)
                    };
                    card_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (tile, _) = ui.allocate_exact_size(Vec2::splat(58.0), Sense::hover());
                            ui.painter().rect_filled(tile, CornerRadius::same(16), soft);
                            paint_connector_icon(ui.painter(), view.descriptor.icon, Rect::from_center_size(tile.center(), Vec2::splat(31.0)), accent);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(RichText::new(view.descriptor.name).font(theme::semibold(21.0)).color(p.text));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(view.descriptor.tagline)
                                            .font(theme::regular(12.5))
                                            .color(p.text_muted),
                                    )
                                    .wrap(),
                                );
                            });
                            right_panel(ui, 24_f32, Align::TOP, |ui| {
                                badge(ui, p, status_text, status_color, status_soft);
                            });
                        });
                        ui.add_space(10.0);
                        ui.label(RichText::new(view.descriptor.description).font(theme::regular(12.5)).color(p.text_muted));
                        ui.add_space(12.0);
                        if let Some(record) = &view.record {
                            let mut active = record.enabled;
                            let original_active = active;
                            let active_controls = !self.is_busy();
                            split_row(
                                ui,
                                52.0,
                                24.0,
                                Align::TOP,
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.label(RichText::new("Active for uploads").font(theme::medium(13.0)).color(p.text));
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Turn off to keep the saved configuration but block manual and automatic uploads to this connector.")
                                                .font(theme::regular(11.5))
                                                .color(p.text_muted),
                                        )
                                        .wrap(),
                                    );
                                },
                                |ui| {
                                    toggle_switch(ui, p, &mut active, active_controls);
                                },
                            );
                            if active != original_active {
                                active_change = Some((id.to_string(), active));
                            }
                            ui.add_space(10.0);
                        }
                        if !view.descriptor.available {
                            inset_frame(p).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    icon(ui, Icon::Info, 18.0, p.lavender);
                                    ui.label(RichText::new(format!("{} is a planned connector. The registry already shows it, but no upload implementation is attached yet.", view.descriptor.name)).font(theme::regular(12.5)).color(p.text));
                                });
                                ui.add_space(4.0);
                                ui.label(RichText::new("To add it: implement `Connector` (descriptor, status, connect/test, upload, disconnect), register it in `ConnectorRegistry::with_builtins`, and add an integration test against a mock endpoint. See docs/ADDING_CONNECTORS.md.").font(theme::regular(12.0)).color(p.text_muted));
                            });
                            return;
                        }

                        if id == "local-folder" {
                            setting_label(ui, p, "Destination folder", "A second internal disk, external drive, mapped NAS share or UNC path. The folder is created if it does not exist.");
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                let input_width = (ui.available_width() - 102.0).max(160.0);
                                text_input(ui, p, &mut self.local_dir_draft, r"D:\Backups or \\nas\backups", input_width);
                                if button(ui, p, "Browse", Some(Icon::Folder), ButtonKind::Secondary, true).clicked() {
                                    local_browse = true;
                                }
                            });
                            ui.add_space(10.0);
                            split_row(
                                ui,
                                52.0,
                                24.0,
                                Align::TOP,
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.label(RichText::new("Verify each copy").font(theme::medium(13.5)).color(p.text));
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Read the finished temporary file back and compare SHA-256 with the source before replacing the previous remote copy.")
                                                .font(theme::regular(12.0))
                                                .color(p.text_muted),
                                        )
                                        .wrap(),
                                    );
                                },
                                |ui| {
                                    toggle_switch(ui, p, &mut self.local_verify_draft, true);
                                },
                            );
                            if view.record.is_some() {
                                ui.add_space(10.0);
                                inset_frame(p).show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(RichText::new(view.status.detail.clone()).font(theme::regular(12.0)).color(if view.status.connected { p.success } else { p.warning }));
                                });
                            }
                            ui.add_space(12.0);
                            ui.horizontal_wrapped(|ui| {
                                if button(ui, p, "Save & test", Some(Icon::Check), ButtonKind::Primary, !self.is_busy()).clicked() {
                                    connect_clicked = true;
                                }
                                if view.record.is_some()
                                    && button(ui, p, "Test", Some(Icon::Refresh), ButtonKind::Secondary, !self.is_busy()).clicked()
                                {
                                    test_clicked = true;
                                }
                                if view.status.connected
                                    && button(ui, p, "Upload latest", Some(Icon::Upload), ButtonKind::Secondary, !self.is_busy()).clicked()
                                {
                                    upload_clicked = true;
                                }
                            });
                        } else if id == "google-drive" {
                            inset_frame(p).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    icon(ui, Icon::Info, 18.0, p.lavender);
                                    ui.label(RichText::new("Bring your own Google OAuth desktop client. No secret is bundled in BackItUp.").font(theme::medium(12.5)).color(p.text));
                                });
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("In Google Cloud Console: enable the Google Drive API, configure the OAuth consent screen (add your account as a test user while the app is in Testing), then create an OAuth client ID for a Desktop app and download its JSON. Import it below or paste the client ID and secret. Authorization uses PKCE, a loopback redirect and a 3-minute timeout.")
                                            .font(theme::regular(12.0))
                                            .color(p.text_muted),
                                    )
                                    .wrap(),
                                );
                            });
                            ui.add_space(12.0);
                            setting_label(ui, p, "OAuth client ID", "From the downloaded desktop client JSON.");
                            ui.add_space(2.0);
                            text_input(ui, p, &mut self.google_client_id_draft, "1234567890-xxxx.apps.googleusercontent.com", ui.available_width());
                            ui.add_space(10.0);
                            setting_label(
                                ui,
                                p,
                                "OAuth client secret",
                                if view.record.is_some() {
                                    "A secret is already stored in Windows Credential Manager. Leave blank to keep it."
                                } else {
                                    "Required for the first connection. It is saved only in Windows Credential Manager."
                                },
                            );
                            ui.add_space(2.0);
                            password_input(
                                ui,
                                p,
                                &mut self.google_secret_draft,
                                if view.record.is_some() { "••••••••  leave blank to keep stored secret" } else { "Paste the client secret" },
                                ui.available_width(),
                            );
                            ui.add_space(10.0);
                            setting_label(ui, p, "Drive folder ID (optional)", "Leave empty to use an app-managed folder named “BackItUp” at the root of My Drive. A folder ID targets a specific folder instead.");
                            ui.add_space(2.0);
                            text_input(ui, p, &mut self.google_folder_draft, "Leave blank for the BackItUp folder", ui.available_width());
                            if let Some(email) = view.status.connected.then(|| view.status.detail.clone()) {
                                ui.add_space(10.0);
                                inset_frame(p).show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        icon(ui, Icon::Check, 16.0, p.success);
                                        ui.label(RichText::new(email).font(theme::regular(12.0)).color(p.success));
                                    });
                                });
                            }
                            ui.add_space(12.0);
                            ui.horizontal_wrapped(|ui| {
                                if button(
                                    ui,
                                    p,
                                    if view.status.connected { "Reconnect Google Drive" } else { "Connect Google Drive" },
                                    Some(Icon::Cloud),
                                    ButtonKind::Primary,
                                    !self.is_busy(),
                                )
                                .clicked()
                                {
                                    connect_clicked = true;
                                }
                                if button(ui, p, "Import OAuth JSON", Some(Icon::Upload), ButtonKind::Secondary, !self.is_busy()).clicked() {
                                    import_google = true;
                                }
                                if view.record.is_some()
                                    && button(ui, p, "Test", Some(Icon::Refresh), ButtonKind::Secondary, !self.is_busy()).clicked()
                                {
                                    test_clicked = true;
                                }
                                if view.status.connected
                                    && button(ui, p, "Upload latest", Some(Icon::Upload), ButtonKind::Secondary, !self.is_busy()).clicked()
                                {
                                    upload_clicked = true;
                                }
                                if view.record.is_some()
                                    && button(ui, p, "Disconnect", Some(Icon::X), ButtonKind::Danger, !self.is_busy()).clicked()
                                {
                                    disconnect_clicked = true;
                                }
                            });
                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Google Drive uploads use a resumable session inside the BackItUp folder and update the existing archive of the same name instead of creating duplicates. Large drive files are never loaded into RAM for upload.")
                                        .font(theme::regular(11.5))
                                        .color(p.text_faint),
                                )
                                .wrap(),
                            );
                        }

                        ui.add_space(14.0);
                        divider(ui, p);
                        ui.add_space(8.0);
                        card_title(ui, p, Icon::Upload, "Upload defaults", "Shared by automatic uploads and the “Upload latest” buttons.");
                        ui.add_space(10.0);
                        let using_this = self.upload_draft.auto_upload
                            && self.upload_draft.connector_id.as_deref() == Some(id);
                        let mut toggle_on = using_this;
                        let upload_toggle_controls = !self.is_busy();
                        split_row(
                            ui,
                            52.0,
                            24.0,
                            Align::TOP,
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(RichText::new("Upload automatically after a successful backup").font(theme::medium(13.5)).color(p.text));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "When on, every successful backup is sent to {}. A failed upload is reported without invalidating the local backup.",
                                            view.descriptor.name
                                        ))
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                    )
                                    .wrap(),
                                );
                            },
                            |ui| {
                                if toggle_switch(ui, p, &mut toggle_on, upload_toggle_controls).changed() {
                                    self.upload_draft.auto_upload = toggle_on;
                                    if toggle_on {
                                        self.upload_draft.connector_id = Some(id.to_string());
                                    }
                                }
                            },
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Remote file name").font(theme::medium(13.5)).color(p.text));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "The backup format’s extension is appended automatically. Remote archive: {}",
                                            format!(
                                                "{}.{}",
                                                backitup_core::strip_archive_extensions(if self.upload_draft.remote_name.trim().is_empty() { backitup_core::DEFAULT_ARCHIVE_NAME } else { self.upload_draft.remote_name.trim() }),
                                                self.snapshot.config.backup.format.extension()
                                            )
                                        ))
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        text_input(ui, p, &mut self.upload_draft.remote_name, "BackItUp Backup", ui.available_width());
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if button(ui, p, "Save upload settings", Some(Icon::Check), ButtonKind::Primary, self.upload_dirty() && !self.is_busy()).clicked() {
                                save_upload = true;
                            }
                            if self.upload_dirty() {
                                badge(ui, p, "UNSAVED", p.warning, p.warning_soft);
                            }
                            if using_this {
                                badge(ui, p, "AUTO-UPLOAD TARGET", p.lavender, p.lavender_soft);
                            }
                        });
                    });
                },
            );
        });
        if let Some(id) = select {
            self.select_connector(&id);
        }
        if let Some((id, enabled)) = active_change {
            match self.service.set_connector_enabled(&id, enabled) {
                Ok(_) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.load_connector_draft();
                    self.toast(
                        ToastKind::Success,
                        if enabled {
                            format!("{id} is active for uploads.")
                        } else {
                            format!("{id} uploads are disabled.")
                        },
                    );
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not update connector: {err}"),
                ),
            }
        }
        if local_browse {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Choose a local or NAS backup destination")
                .pick_folder()
            {
                self.local_dir_draft = folder.to_string_lossy().to_string();
            }
        }
        if import_google {
            match rfd::FileDialog::new()
                .set_title("Import Google OAuth desktop client JSON")
                .add_filter("OAuth client JSON", &["json"])
                .pick_file()
            {
                Some(file) => match read_google_client_json(&file) {
                    Ok((client_id, client_secret)) => {
                        self.google_client_id_draft = client_id;
                        self.google_secret_draft = client_secret;
                        self.toast(ToastKind::Success, "OAuth client details imported into the form. Choose Connect Google Drive to authorize.");
                    }
                    Err(err) => self.toast(ToastKind::Error, err),
                },
                None => {}
            }
        }
        if connect_clicked {
            self.spawn_connect();
        }
        if test_clicked {
            self.spawn_test();
        }
        if upload_clicked {
            self.spawn_upload(self.selected_connector.clone());
        }
        if disconnect_clicked {
            if let Some(view) = self
                .snapshot
                .connectors
                .iter()
                .find(|view| Some(view.descriptor.id) == self.selected_connector.as_deref())
            {
                self.confirm = Some(ConfirmAction::Disconnect {
                    id: view.descriptor.id.to_string(),
                    name: view.descriptor.name.to_string(),
                });
            }
        }
        if save_upload {
            self.save_upload_draft();
        }
    }
    fn page_archive(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let width = ui.available_width();
        let mut browse_archive = false;
        let mut browse_destination = false;
        let mut use_latest = false;
        let mut inspect_clicked = false;
        let mut verify_clicked = false;
        let mut extract_clicked = false;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new((width - 190.0).max(300.0), 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    page_heading(
                        ui,
                        p,
                        Page::Archive,
                        "Inspect metadata, verify every byte and restore ZIP or TAR.ZST archives. Extraction rejects traversal paths, symlinks and reserved Windows device names.",
                    );
                },
            );
            right_panel(ui, 36_f32, Align::TOP, |ui| {
                if button(ui, p, "Use latest backup", Some(Icon::Clock), ButtonKind::Secondary, !self.is_busy()).clicked() {
                    use_latest = true;
                }
            });
        });
        start_new_row(ui);
        if use_latest {
            let mut found: Option<PathBuf> = None;
            for run in &self.snapshot.backups {
                if run.status == RunStatus::Success {
                    if let Some(path) = run.archive_path.as_deref().map(PathBuf::from) {
                        if path.is_file() {
                            found = Some(path);
                            break;
                        }
                    }
                }
            }
            if found.is_none() {
                let configured = self.snapshot.config.archive_path();
                if configured.is_file() {
                    found = Some(configured);
                }
            }
            match found {
                Some(path) => {
                    self.archive_path_draft = path.to_string_lossy().to_string();
                    self.archive_info = self.service.inspect_archive(&path).ok();
                    self.archive_result = None;
                    self.toast(ToastKind::Success, format!("Selected {}", path.display()));
                }
                None => self.toast(
                    ToastKind::Warning,
                    "No completed backup archive was found. Run a backup first.",
                ),
            }
        }
        ui.add_space(16.0);
        ui.columns(2, |columns| {
            columns[0].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Archive, "Archive", "ZIP and TAR.ZST are supported, including archives with long Unicode paths.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Archive file", "Pick a backup, or any ZIP or TAR.ZST archive.");
                    ui.add_space(2.0);
                    text_input(ui, p, &mut self.archive_path_draft, r"D:\Backups\BackItUp Backup.zip", ui.available_width());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if button(ui, p, "Browse archive", Some(Icon::Folder), ButtonKind::Secondary, !self.is_busy()).clicked() {
                            browse_archive = true;
                        }
                        if button(ui, p, "Inspect", Some(Icon::Search), ButtonKind::Secondary, !self.is_busy()).clicked() {
                            inspect_clicked = true;
                        }
                    });
                    ui.add_space(12.0);
                    if let Some(info) = &self.archive_info {
                        inset_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                badge(ui, p, &info.format, p.lavender, p.lavender_soft);
                                ui.label(RichText::new(format!("{} entr{}", info.entries, if info.entries == 1 { "y" } else { "ies" })).font(theme::regular(12.0)).color(p.text_muted));
                            });
                            ui.add_space(6.0);
                            archive_info_row(ui, p, "Files", &info.files.to_string());
                            archive_info_row(ui, p, "Folders", &info.directories.to_string());
                            archive_info_row(ui, p, "Uncompressed", &format_bytes(info.total_uncompressed_bytes));
                            archive_info_row(ui, p, "Archive size", &format_bytes(info.archive_bytes));
                            let saved = if info.total_uncompressed_bytes > 0 && info.archive_bytes < info.total_uncompressed_bytes {
                                format!("{:.0}% smaller than source data", (1.0 - info.archive_bytes as f64 / info.total_uncompressed_bytes as f64) * 100.0)
                            } else {
                                "Stored with light or no compression".into()
                            };
                            ui.label(RichText::new(saved).font(theme::regular(12.0)).color(p.success));
                        });
                    } else {
                        inset_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(RichText::new("Choose an archive and select Inspect to see its format, entry counts and sizes. Inspection reads headers only; Verify reads every byte.").font(theme::regular(12.0)).color(p.text_muted));
                        });
                    }
                });
            });
            columns[1].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Download, "Restore & verify", "Files are extracted through sibling temp files, then moved into place.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Restore into", "The folder is created if needed. Archive paths are recreated inside it.");
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let input_width = (ui.available_width() - 94.0).max(140.0);
                        text_input(ui, p, &mut self.restore_dest_draft, r"C:\Users\you\Downloads\Restored", input_width);
                        if button(ui, p, "Browse", Some(Icon::Folder), ButtonKind::Secondary, !self.is_busy()).clicked() {
                            browse_destination = true;
                        }
                    });
                    ui.add_space(10.0);
                    let controls_enabled = !self.is_busy();
                    let overwrite_is_on = self.overwrite_restore;
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Overwrite existing files").font(theme::medium(13.5)).color(if overwrite_is_on { p.danger } else { p.text }));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(if overwrite_is_on {
                                        "Existing files with matching names will be replaced. Existing directories are never replaced by files."
                                    } else {
                                        "Protected mode: files that already exist at the destination are preserved and counted as skipped."
                                    })
                                    .font(theme::regular(12.0))
                                    .color(if overwrite_is_on { p.danger } else { p.text_muted }),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.overwrite_restore, controls_enabled);
                        },
                    );
                    ui.add_space(12.0);
                    if button_full(ui, p, "Extract archive", Some(Icon::Download), ButtonKind::Primary, !self.is_busy() && !self.archive_path_draft.trim().is_empty()).clicked() {
                        extract_clicked = true;
                    }
                    ui.add_space(4.0);
                    if button_full(ui, p, "Verify archive", Some(Icon::Shield), ButtonKind::Secondary, !self.is_busy() && !self.archive_path_draft.trim().is_empty()).clicked() {
                        verify_clicked = true;
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("Verification decompresses every file and checks CRC/framing without writing anything to disk.").font(theme::regular(11.5)).color(p.text_faint));
                });
            });
        });
        if browse_archive {
            if let Some(file) = rfd::FileDialog::new()
                .set_title("Choose a backup archive")
                .add_filter("BackItUp archives", &["zip", "zst", "zstd", "age"])
                .pick_file()
            {
                self.archive_path_draft = file.to_string_lossy().to_string();
                self.archive_info = None;
                self.archive_result = None;
                self.inspect_current_archive();
            }
        }
        if browse_destination {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Choose where restored files go")
                .pick_folder()
            {
                self.restore_dest_draft = folder.to_string_lossy().to_string();
            }
        }
        if inspect_clicked {
            self.inspect_current_archive();
        }
        if verify_clicked {
            self.spawn_verify();
        }
        if extract_clicked {
            self.spawn_extract();
        }
        let mut open_after: Option<PathBuf> = None;
        if let Some(result) = &self.archive_result {
            ui.add_space(14.0);
            card_frame(p).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                match result {
                    ArchiveOpResult::Verified(report) => {
                        card_title(
                            ui,
                            p,
                            Icon::Shield,
                            "Verification passed",
                            "Every regular file in the archive was read and checked.",
                        );
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            badge(
                                ui,
                                p,
                                &format!("{} checked", format_bytes(report.bytes_checked)),
                                p.success,
                                p.success_soft,
                            );
                            badge(
                                ui,
                                p,
                                &format!("{} entries", report.info.entries),
                                p.text_muted,
                                p.surface_active,
                            );
                            badge(
                                ui,
                                p,
                                &format!("in {}", format_duration(report.duration)),
                                p.text_muted,
                                p.surface_active,
                            );
                        });
                        for warning in &report.warnings {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(warning)
                                    .font(theme::regular(12.0))
                                    .color(p.warning),
                            );
                        }
                    }
                    ArchiveOpResult::Extracted(outcome) => {
                        card_title(
                            ui,
                            p,
                            Icon::Check,
                            "Restore completed",
                            &format!("Destination: {}", outcome.destination.display()),
                        );
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            badge(
                                ui,
                                p,
                                &format!("{} files restored", outcome.files_extracted),
                                p.success,
                                p.success_soft,
                            );
                            badge(
                                ui,
                                p,
                                &format!("{} folders", outcome.directories_created),
                                p.text_muted,
                                p.surface_active,
                            );
                            badge(
                                ui,
                                p,
                                &format!("{} extracted", format_bytes(outcome.bytes_extracted)),
                                p.text_muted,
                                p.surface_active,
                            );
                            if outcome.skipped_existing > 0 {
                                badge(
                                    ui,
                                    p,
                                    &format!(
                                        "{} existing files preserved",
                                        outcome.skipped_existing
                                    ),
                                    p.warning,
                                    p.warning_soft,
                                );
                            }
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "Finished in {}.",
                                format_duration(outcome.duration)
                            ))
                            .font(theme::regular(12.0))
                            .color(p.text_muted),
                        );
                        if small_button(
                            ui,
                            p,
                            "Open folder",
                            Some(Icon::External),
                            ButtonKind::Secondary,
                            true,
                        )
                        .clicked()
                        {
                            open_after = Some(outcome.destination.clone());
                        }
                    }
                }
            });
        }
        if let Some(folder) = open_after {
            self.open_reporting(&folder);
        }
        ui.add_space(14.0);
        self.compress_card(ui, p, ctx);
    }

    fn compress_card(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let idle = !self.is_busy();
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(ui, p, Icon::Archive, "Compress and decompress", "Add files or folders to compress them, or add archives to decompress each one beside itself.");
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                if button(ui, p, "Add files", Some(Icon::Plus), ButtonKind::Secondary, idle).clicked() {
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        self.add_compress_items(files);
                    }
                }
                if button(ui, p, "Add folders", Some(Icon::Folder), ButtonKind::Secondary, idle).clicked() {
                    if let Some(folders) = rfd::FileDialog::new().pick_folders() {
                        self.add_compress_items(folders);
                    }
                }
                let has_archive = self
                    .compress_items
                    .iter()
                    .any(|path| path.is_file() && quick_archive_stem(path).is_some());
                if button(ui, p, "Decompress", Some(Icon::Download), ButtonKind::Secondary, idle && has_archive).clicked() {
                    let items = self.compress_items.clone();
                    self.spawn_quick_decompress(&items);
                }
                if button(ui, p, "Clear list", Some(Icon::Trash), ButtonKind::Ghost, idle && !self.compress_items.is_empty()).clicked() {
                    self.compress_items.clear();
                }
                if button(ui, p, "Compress", Some(Icon::Bolt), ButtonKind::Primary, idle && !self.compress_items.is_empty()).clicked() {
                    let items = self.compress_items.clone();
                    self.spawn_quick_compress(&items, ctx);
                }
            });
            ui.add_space(8.0);
            if self.compress_items.is_empty() {
                ui.label(RichText::new("Nothing selected.").font(theme::regular(12.0)).color(p.text_muted));
            }
            for item in &self.compress_items {
                ui.add(egui::Label::new(RichText::new(item.to_string_lossy()).font(theme::regular(12.0)).color(p.text)).truncate());
            }
            if let Some(path) = self.last_compressed.clone() {
                ui.add_space(8.0);
                if small_button(ui, p, "Show last archive", Some(Icon::External), ButtonKind::Secondary, true).clicked() {
                    self.show_reporting(&path);
                }
            }
        });
    }

    fn add_compress_items(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !self.compress_items.contains(&path) {
                self.compress_items.push(path);
            }
        }
    }

    fn page_settings(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        page_heading(
            ui,
            p,
            Page::Settings,
            "Appearance, Windows scheduling, upload defaults and storage information. Every preference is also available from the command line.",
        );
        ui.add_space(16.0);
        let mut apply_schedule = false;
        let mut check_schedule = false;
        let mut open_data_folder = false;
        let mut save_upload = false;
        let mut store_archive_password = false;
        let mut clear_archive_password = false;
        ui.columns(2, |columns| {
            columns[0].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Spark, "Appearance", "Follow RustyFiles’ calm, compact language: near-black panels, rounded surfaces and a restrained accent palette.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Theme", "Applies immediately across the whole workspace.");
                    ui.add_space(2.0);
                    let current = self.snapshot.config.general.theme;
                    let mut selected = if current == ThemePreference::Dark { 0 } else { 1 };
                    if segmented(ui, p, &["Dark", "Light"], &mut selected, true) {
                        let next = if selected == 0 { ThemePreference::Dark } else { ThemePreference::Light };
                        self.save_general_theme(next);
                    }
                    ui.add_space(12.0);
                    setting_label(ui, p, "Window material", "RustyFiles styles kept here: Solid, Mica Alt and Glass. Mica Alt and Glass use Windows DWM backdrops where available; unsupported systems fall back to Solid.");
                    ui.add_space(2.0);
                    let current_material = self.snapshot.config.general.window_material;
                    let mut material_index = match current_material {
                        WindowMaterial::Solid => 0,
                        WindowMaterial::MicaAlt => 1,
                        WindowMaterial::Glass => 2,
                    };
                    if segmented(ui, p, &["Solid", "Mica Alt", "Glass"], &mut material_index, true) {
                        let next = match material_index {
                            0 => WindowMaterial::Solid,
                            1 => WindowMaterial::MicaAlt,
                            _ => WindowMaterial::Glass,
                        };
                        self.save_general_material(next);
                    }
                    if current_material != WindowMaterial::Solid && self.effective_material == WindowMaterial::Solid {
                        ui.add_space(4.0);
                        ui.label(RichText::new("This Windows build rejected the backdrop; Solid is being used safely.").font(theme::regular(11.0)).color(p.warning));
                    }
                    ui.add_space(10.0);
                    divider(ui, p);
                    ui.add_space(6.0);
                    let original_notifications = self.snapshot.config.general.allow_notifications;
                    let mut notifications = original_notifications;
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Show Windows notifications").font(theme::medium(13.0)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Notify on backup/upload start, completion and failure, including scheduled runs. The tray icon stays available regardless.")
                                        .font(theme::regular(11.5))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut notifications, true);
                        },
                    );
                    if notifications != original_notifications {
                        self.save_general_notifications(notifications);
                    }
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Clock, "Daily automatic backup", "Registers a Windows Task Scheduler job named “BackItUp” that launches the desktop app with --auto-backup.");
                    ui.add_space(12.0);
                    let schedule_toggle_enabled = !self.is_busy();
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Enable daily backup").font(theme::medium(13.5)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("The backup runs whether or not this window is open, then auto-uploads if configured. Results are written to history and auto-backup.log.")
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.schedule_enabled_draft, schedule_toggle_enabled);
                        },
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Run at").font(theme::medium(13.5)).color(p.text));
                            ui.label(RichText::new("24-hour local time").font(theme::regular(11.5)).color(p.text_faint));
                        });
                        ui.add_space(12.0);
                        text_input(ui, p, &mut self.schedule_time_draft, "HH:MM", 104.0);
                    });
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if button(ui, p, "Apply schedule", Some(Icon::Check), ButtonKind::Primary, !self.is_busy()).clicked() {
                            apply_schedule = true;
                        }
                        if button(ui, p, "Check registered task", Some(Icon::Search), ButtonKind::Secondary, !self.is_busy()).clicked() {
                            check_schedule = true;
                        }
                    });
                    if self.schedule_enabled_draft != self.snapshot.config.schedule.enabled
                        || parse_time_input(&self.schedule_time_draft) != Some(self.snapshot.config.schedule.time_minutes)
                    {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            badge(ui, p, "NOT APPLIED", p.warning, p.warning_soft);
                            ui.label(RichText::new("Choose Apply schedule to update Windows and SQLite.").font(theme::regular(11.5)).color(p.text_muted));
                        });
                    }
                    if let Some(status) = &self.schedule_status {
                        ui.add_space(8.0);
                        inset_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(status)
                                        .font(theme::regular(11.0))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        });
                    }
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Upload, "Upload defaults", "Used whenever a backup auto-uploads or you choose Upload latest from a connector.");
                    ui.add_space(12.0);
                    let upload_toggle_enabled = !self.is_busy();
                    split_row(
                        ui,
                        52.0,
                        24.0,
                        Align::TOP,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("Upload automatically after backup").font(theme::medium(13.5)).color(p.text));
                            ui.add(
                                egui::Label::new(
                                    RichText::new("A failed upload never deletes or invalidates the local archive. It is recorded separately in upload history.")
                                        .font(theme::regular(12.0))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            toggle_switch(ui, p, &mut self.upload_draft.auto_upload, upload_toggle_enabled);
                        },
                    );
                    ui.add_space(10.0);
                    ui.label(RichText::new("Target connector").font(theme::medium(13.5)).color(p.text));
                    ui.add_space(2.0);
                    let selected_text = self
                        .upload_draft
                        .connector_id
                        .as_deref()
                        .and_then(|id| {
                            self.snapshot
                                .connectors
                                .iter()
                                .find(|view| view.descriptor.id == id)
                                .map(|view| {
                                    format!(
                                        "{}  ·  {}",
                                        view.descriptor.name,
                                        if view.status.connected { "ready" } else { "needs setup" }
                                    )
                                })
                        })
                        .unwrap_or_else(|| "No connector selected".into());
                    egui::ComboBox::from_id_salt("backitup-upload-connector")
                        .selected_text(selected_text)
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.upload_draft.connector_id, None, "No connector selected");
                            for view in &self.snapshot.connectors {
                                if view.descriptor.available {
                                    ui.selectable_value(
                                        &mut self.upload_draft.connector_id,
                                        Some(view.descriptor.id.to_string()),
                                        format!(
                                            "{}  ·  {}",
                                            view.descriptor.name,
                                            if view.status.connected { "ready" } else { "needs setup" }
                                        ),
                                    );
                                }
                            }
                        });
                    ui.add_space(10.0);
                    setting_label(ui, p, "Remote file name", "The archive extension is appended automatically for the configured format.");
                    ui.add_space(2.0);
                    text_input(ui, p, &mut self.upload_draft.remote_name, "BackItUp Backup", ui.available_width());
                    if small_button(ui, p, "Default name", Some(Icon::Clock), ButtonKind::Ghost, true).clicked() {
                        self.upload_draft.remote_name = backitup_core::DEFAULT_ARCHIVE_NAME.into();
                    }
                    ui.add_space(10.0);
                    hook_editor(ui, p, "After a successful upload", &mut self.upload_draft.on_success);
                    ui.add_space(6.0);
                    hook_editor(ui, p, "After a failed or cancelled upload", &mut self.upload_draft.on_failure);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if button(ui, p, "Save upload defaults", Some(Icon::Check), ButtonKind::Primary, self.upload_dirty() && !self.is_busy()).clicked() {
                            save_upload = true;
                        }
                        if self.upload_dirty() {
                            badge(ui, p, "UNSAVED", p.warning, p.warning_soft);
                        }
                    });
                });
            });
            columns[1].vertical(|ui| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Shield, "Archive encryption", "Passwords live only in Windows Credential Manager, never in SQLite or settings exports.");
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        badge(
                            ui,
                            p,
                            if self.snapshot.archive_password_set {
                                "PASSWORD STORED"
                            } else {
                                "NO PASSWORD"
                            },
                            if self.snapshot.archive_password_set {
                                p.success
                            } else {
                                p.text_muted
                            },
                            if self.snapshot.archive_password_set {
                                p.success_soft
                            } else {
                                p.surface_active
                            },
                        );
                        badge(
                            ui,
                            p,
                            if self.snapshot.config.backup.encrypt {
                                "ENCRYPTION ON"
                            } else {
                                "ENCRYPTION OFF"
                            },
                            if self.snapshot.config.backup.encrypt {
                                p.orange
                            } else {
                                p.text_muted
                            },
                            if self.snapshot.config.backup.encrypt {
                                p.orange_soft
                            } else {
                                p.surface_active
                            },
                        );
                    });
                    ui.add_space(8.0);
                    setting_label(ui, p, "New archive password", "Enable “Encrypt archives” in the backup plan. This stores or replaces the password used by new encrypted snapshots.");
                    ui.add_space(2.0);
                    password_input(ui, p, &mut self.archive_password_draft, "New archive password", ui.available_width());
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if button(ui, p, "Store password", Some(Icon::Check), ButtonKind::Primary, !self.archive_password_draft.is_empty() && !self.is_busy()).clicked() {
                            store_archive_password = true;
                        }
                        if self.snapshot.archive_password_set
                            && button(ui, p, "Clear stored password", Some(Icon::Trash), ButtonKind::Danger, !self.is_busy()).clicked()
                        {
                            clear_archive_password = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Existing encrypted archives need the password they were created with. Changing this stored password only affects new archives and future automatic decryptions.")
                                .font(theme::regular(11.5))
                                .color(p.text_faint),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Drive, "Storage & data", "One SQLite database replaces the original collection of JSON preference files.");
                    ui.add_space(12.0);
                    setting_label(ui, p, "Data folder", "");
                    inset_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.snapshot.data_dir.to_string_lossy())
                                    .font(egui::FontId::monospace(11.5))
                                    .color(p.text_muted),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(8.0);
                    setting_label(ui, p, "SQLite database", "Settings, sources, exclusions, connector configuration (never secrets) and all job history live here.");
                    inset_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.snapshot.db_path.to_string_lossy())
                                    .font(egui::FontId::monospace(11.5))
                                    .color(p.text_muted),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(10.0);
                    if button(ui, p, "Open data folder", Some(Icon::External), ButtonKind::Secondary, true).clicked() {
                        open_data_folder = true;
                    }
                    ui.add_space(10.0);
                    storage_bullet(ui, p, Icon::Check, "SQLite runs in WAL mode with a busy timeout for safe concurrent CLI/UI access.");
                    storage_bullet(ui, p, Icon::Check, "OAuth client secrets and refresh tokens live in Windows Credential Manager.");
                    storage_bullet(ui, p, Icon::Check, "Archives replace their target atomically; a failed or cancelled run leaves the previous archive untouched.");
                    storage_bullet(ui, p, Icon::Check, "Uploads and backups are recorded as normalized rows instead of ever-growing JSON arrays.");
                    storage_bullet(ui, p, Icon::Info, "Set BACKITUP_DATA_DIR to use a portable data folder; the CLI accepts --data-dir as well.");
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_title(ui, p, Icon::Spark, "The terminal is a first-class home", "The UI is optional. Every workflow below uses the same service layer and SQLite database.");
                    ui.add_space(10.0);
                    let examples = [
                        ("backitup status", "Data location, active plan, connector readiness and last run."),
                        ("backitup backup --preload --format tar-zst", "One-off tuning without saving settings."),
                        ("backitup settings set --output-dir D:\\Backups --preload true --preload-gb 2", "Persist backup plan tuning."),
                        ("backitup sources add D:\\Projects", "Include paths; exclude noise with `backitup excludes add node_modules`."),
                        ("backitup connectors connect local-folder --dir E:\\NAS --verify", "Add a second local/NAS copy."),
                        ("backitup upload --connector local-folder", "Send the latest archive."),
                        ("backitup restore backup.zip D:\\Restored --overwrite", "Safe, path-checked extraction."),
                        ("backitup schedule apply --time 02:30", "Daily unattended backup via Task Scheduler."),
                    ];
                    for (command, description) in examples {
                        inset_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(command)
                                    .font(egui::FontId::monospace(11.5))
                                    .color(p.orange),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(description)
                                        .font(theme::regular(11.5))
                                        .color(p.text_muted),
                                )
                                .wrap(),
                            );
                        });
                        ui.add_space(6.0);
                    }
                    ui.label(
                        RichText::new("The `backitup` CLI is built alongside `backitup-app`; run `backitup --help` for every command and flag.")
                            .font(theme::regular(11.5))
                            .color(p.text_faint),
                    );
                });
            });
        });
        ui.add_space(14.0);
        self.maintenance_card(ui, p, ctx);
        if apply_schedule {
            self.spawn_schedule();
        }
        if check_schedule {
            match backitup_service::schedule_query() {
                Ok(status) => {
                    self.schedule_status = Some(status);
                    let _ = ctx;
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not query Task Scheduler: {err}"),
                ),
            }
        }
        if open_data_folder {
            let dir = self.snapshot.data_dir.clone();
            if let Err(err) = open_folder(&dir) {
                self.toast(
                    ToastKind::Error,
                    format!("Could not open data folder: {err}"),
                );
            }
        }
        if save_upload {
            self.save_upload_draft();
        }
        if store_archive_password {
            match self
                .service
                .set_archive_password(&self.archive_password_draft)
            {
                Ok(()) => {
                    self.archive_password_draft.clear();
                    self.snapshot.archive_password_set = true;
                    self.toast(
                        ToastKind::Success,
                        "Archive password stored in Windows Credential Manager.",
                    );
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not store archive password: {err}"),
                ),
            }
        }
        if clear_archive_password {
            match self.service.clear_archive_password() {
                Ok(()) => {
                    self.archive_password_draft.clear();
                    self.snapshot.archive_password_set = false;
                    self.toast(ToastKind::Success, "Stored archive password cleared.");
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Could not clear archive password: {err}"),
                ),
            }
        }
    }
}

impl BackitupApp {
    /// Old app's close-window toggle, update check, error log and reset.
    fn maintenance_card(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            card_title(
                ui,
                p,
                Icon::Settings,
                "Updates, errors and reset",
                "Housekeeping for the app itself.",
            );
            ui.add_space(10.0);

            let mut close = self.snapshot.config.general.close_after_archive_task;
            if ui
                .checkbox(
                    &mut close,
                    "Open the result folder and close the app after compress or extract",
                )
                .changed()
            {
                self.save_general(|general| general.close_after_archive_task = close);
            }
            let mut check = self.snapshot.config.general.check_updates;
            if ui
                .checkbox(&mut check, "Check for updates when the app starts")
                .changed()
            {
                self.save_general(|general| general.check_updates = check);
            }
            ui.add_space(8.0);
            setting_label(
                ui,
                p,
                "Release repository",
                "GitHub owner/name. Leave empty to use the repository this build came from.",
            );
            ui.add_space(2.0);
            text_input(ui, p, &mut self.update_repo_draft, "owner/name", 320.0);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if button(
                    ui,
                    p,
                    "Check now",
                    Some(Icon::Search),
                    ButtonKind::Secondary,
                    self.update_rx.is_none(),
                )
                .clicked()
                {
                    let repo = self.update_repo_draft.trim().to_string();
                    if !repo.is_empty() && !maintenance::valid_repo(&repo) {
                        self.toast(
                            ToastKind::Error,
                            "The release repository must look like owner/name.",
                        );
                    } else {
                        self.save_general(|general| general.update_repo = repo);
                        self.update_status = None;
                        if maintenance::update_repo(&self.snapshot.config).is_none() {
                            self.toast(
                                ToastKind::Warning,
                                "This build has no release repository. Enter one first.",
                            );
                        }
                        self.start_update_check(ctx);
                    }
                }
                if let Some(Ok(status)) = &self.update_status {
                    if status.newer {
                        let url = status.release_url.clone();
                        if button(
                            ui,
                            p,
                            "Open release page",
                            Some(Icon::External),
                            ButtonKind::Primary,
                            true,
                        )
                        .clicked()
                        {
                            self.open_reporting(Path::new(&url));
                        }
                    }
                }
            });
            let message = match (&self.update_rx, &self.update_status) {
                (Some(_), _) => Some("Checking...".to_string()),
                (None, Some(Ok(status))) if status.newer => Some(format!(
                    "Version {} is available (you have {}).",
                    status.latest, status.current
                )),
                (None, Some(Ok(status))) => {
                    Some(format!("Up to date (version {}).", status.current))
                }
                (None, Some(Err(err))) => Some(err.clone()),
                (None, None) => None,
            };
            if let Some(message) = message {
                ui.label(
                    RichText::new(message)
                        .font(theme::regular(12.0))
                        .color(p.text_muted),
                );
            }

            ui.add_space(10.0);
            divider(ui, p);
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                if button(
                    ui,
                    p,
                    "Open error log",
                    Some(Icon::External),
                    ButtonKind::Secondary,
                    true,
                )
                .clicked()
                {
                    let path = maintenance::error_log_path(&self.snapshot.data_dir);
                    if path.is_file() {
                        if let Err(err) = Command::new("notepad.exe").arg(&path).spawn() {
                            self.toast(ToastKind::Error, format!("Could not open the log: {err}"));
                        }
                    } else {
                        self.toast(ToastKind::Info, "No errors have been logged.");
                    }
                }
                if button(
                    ui,
                    p,
                    "Reset all settings",
                    Some(Icon::Trash),
                    ButtonKind::Danger,
                    !self.is_busy(),
                )
                .clicked()
                {
                    self.confirm = Some(ConfirmAction::ResetSettings);
                }
            });
        });
    }
}

fn extension_for(format: ArchiveFormat, encrypt: bool) -> String {
    let base = format.extension();
    if encrypt {
        format!("{base}.age")
    } else {
        base.to_string()
    }
}

fn quick_archive_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    const SUFFIXES: [&str; 7] = [
        ".tar.zst.age",
        ".tar.zstd.age",
        ".zip.age",
        ".tar.zst",
        ".tar.zstd",
        ".zst",
        ".zip",
    ];
    for suffix in SUFFIXES {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            let stem = &name[..name.len() - suffix.len()];
            if !stem.trim().is_empty() {
                return Some(stem.to_string());
            }
        }
    }
    None
}

fn create_tray_icon() -> Option<TrayIcon> {
    let menu = Menu::new();
    let show = MenuItem::with_id("backitup-show", "Show / Hide BackItUp", true, None);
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

fn paint_ambient(ui: &Ui, p: &Palette, rect: Rect) {
    let painter = ui.painter();
    // Use opaque colours chosen to sit just above the background. Relying on
    // very low-alpha shapes produced stronger bands than intended on the glow
    // renderer, while these stay calm in both themes.
    let (warm_inner, warm_mid, warm_outer, cool_inner, cool_outer) = if p.is_dark {
        (
            Color32::from_rgb(27, 18, 14),
            Color32::from_rgb(22, 17, 15),
            Color32::from_rgb(18, 15, 15),
            Color32::from_rgb(20, 18, 29),
            Color32::from_rgb(16, 15, 22),
        )
    } else {
        (
            Color32::from_rgb(250, 239, 232),
            Color32::from_rgb(246, 237, 233),
            Color32::from_rgb(243, 237, 235),
            Color32::from_rgb(238, 236, 247),
            Color32::from_rgb(242, 241, 245),
        )
    };
    let top = egui::pos2(rect.right() - 80.0, rect.top() - 40.0);
    painter.circle_filled(top, 360.0, warm_outer);
    painter.circle_filled(top, 260.0, warm_mid);
    painter.circle_filled(top, 150.0, warm_inner);
    let bottom = egui::pos2(rect.left() + 100.0, rect.bottom() + 80.0);
    painter.circle_filled(bottom, 420.0, cool_outer);
    painter.circle_filled(bottom, 270.0, cool_inner);
}

/// Right-aligned content inside a bounded height. Using `Ui::with_layout`
/// directly inside a `ScrollArea` lets the child claim the full remaining
/// viewport height, which leaves a large blank area under page headers.
fn right_panel<R>(
    ui: &mut Ui,
    height: f32,
    valign: Align,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let width = ui.available_width().max(0.0);
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        Layout::right_to_left(valign),
        add_contents,
    )
    .inner
}

/// A two-part row with a fixed-width accessory area on the right and wrapping
/// text on the left. Reserving the accessory width explicitly prevents long
/// descriptions from running underneath toggle switches.
fn split_row<L, R>(
    ui: &mut Ui,
    right_width: f32,
    right_height: f32,
    valign: Align,
    add_left: impl FnOnce(&mut Ui) -> L,
    add_right: impl FnOnce(&mut Ui) -> R,
) -> (L, R) {
    ui.horizontal_top(|ui| {
        let total = ui.available_width();
        let left_width = (total - right_width - 8.0).max(80.0);
        let left = ui
            .allocate_ui_with_layout(
                Vec2::new(left_width, 1.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_min_width(left_width);
                    add_left(ui)
                },
            )
            .inner;
        let right = ui
            .allocate_ui_with_layout(
                Vec2::new((total - left_width - 8.0).max(right_width), right_height),
                Layout::right_to_left(valign),
                add_right,
            )
            .inner;
        (left, right)
    })
    .inner
}

/// Force a wrapping top-down parent to finish the current row before code
/// calls `ui.columns` or reads `ui.available_width()` directly. Normal widgets
/// trigger this automatically; `columns` and raw width queries do not.
fn start_new_row(ui: &mut Ui) {
    let _ = ui.allocate_space(Vec2::new(1.0, 0.0));
}

fn sidebar_section_label(ui: &mut Ui, p: &Palette, label: &str) {
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        ui.label(
            RichText::new(label)
                .font(theme::semibold(10.0))
                .color(p.text_faint),
        );
    });
    ui.add_space(6.0);
}

fn sidebar_item(
    ui: &mut Ui,
    p: &Palette,
    sidebar_width: f32,
    label: &str,
    icon_value: Icon,
    selected: bool,
    badge_text: Option<String>,
) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(sidebar_width - 24.0, 38.0), Sense::click());
        let hovered = response.hovered();
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(10), p.lavender_soft);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(
                        p.lavender.r(),
                        p.lavender.g(),
                        p.lavender.b(),
                        95,
                    ),
                ),
                egui::StrokeKind::Inside,
            );
        } else if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(10), p.surface_hover);
        }
        let icon_color = if selected {
            p.lavender
        } else if hovered {
            p.text
        } else {
            p.text_muted
        };
        paint_icon(
            ui.painter(),
            icon_value,
            Rect::from_center_size(
                egui::pos2(rect.left() + 24.0, rect.center().y),
                Vec2::splat(18.0),
            ),
            icon_color,
        );
        let text_color = if selected {
            p.text
        } else if hovered {
            p.text
        } else {
            p.text_muted
        };
        let font = if selected {
            theme::medium(13.5)
        } else {
            theme::regular(13.5)
        };
        ui.painter().text(
            egui::pos2(rect.left() + 44.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            font,
            text_color,
        );
        if let Some(badge_text) = badge_text {
            let badge_rect = Rect::from_center_size(
                egui::pos2(rect.right() - 20.0, rect.center().y),
                Vec2::new(24.0, 20.0),
            );
            ui.painter()
                .rect_filled(badge_rect, CornerRadius::same(10), p.surface_active);
            ui.painter().text(
                badge_rect.center(),
                Align2::CENTER_CENTER,
                badge_text,
                theme::medium(10.5),
                p.text_muted,
            );
        }
        if response.clicked() {
            clicked = true;
        }
        let _ = response.on_hover_cursor(CursorIcon::PointingHand);
    });
    clicked
}

fn page_heading(ui: &mut Ui, p: &Palette, page: Page, subtitle: &str) {
    ui.label(
        RichText::new(page.eyebrow())
            .font(theme::semibold(10.5))
            .color(p.orange),
    );
    ui.add_space(3.0);
    ui.label(
        RichText::new(match page {
            Page::Home => format!("{}, {}", time_of_day(), "let's check your backups."),
            Page::Backup => "Shape how BackItUp archives.".into(),
            Page::Sources => "Choose what gets protected.".into(),
            Page::Activity => "Every run, accounted for.".into(),
            Page::Connectors => "Take backups beyond this PC.".into(),
            Page::Archive => "Look inside. Restore safely.".into(),
            Page::Settings => "Make BackItUp yours.".into(),
        })
        .font(theme::semibold(26.0))
        .color(p.text),
    );
    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            RichText::new(subtitle)
                .font(theme::regular(13.0))
                .color(p.text_muted),
        )
        .wrap(),
    );
}

fn card_title(ui: &mut Ui, p: &Palette, icon_value: Icon, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        soft_icon_tile(ui, p, icon_value, p.lavender, p.lavender_soft, 30.0);
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(
                RichText::new(title)
                    .font(theme::semibold(15.0))
                    .color(p.text),
            );
            if !subtitle.is_empty() {
                ui.label(
                    RichText::new(subtitle)
                        .font(theme::regular(12.0))
                        .color(p.text_muted),
                );
            }
        });
    });
}

fn stat_card(
    ui: &mut Ui,
    p: &Palette,
    icon_value: Icon,
    label: &str,
    value: &str,
    detail: &str,
    color: Color32,
    soft: Color32,
) {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(15))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(102.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new(label)
                            .font(theme::semibold(10.0))
                            .color(p.text_faint),
                    );
                    ui.label(
                        RichText::new(value)
                            .font(theme::semibold(19.0))
                            .color(p.text),
                    );
                });
                right_panel(ui, 28_f32, Align::TOP, |ui| {
                    soft_icon_tile(ui, p, icon_value, color, soft, 28.0);
                });
            });
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(
                    RichText::new(detail)
                        .font(theme::regular(11.0))
                        .color(p.text_muted),
                )
                .wrap(),
            );
        });
}

fn key_value_row(
    ui: &mut Ui,
    p: &Palette,
    icon_value: Icon,
    label: &str,
    value: &str,
    detail: &str,
) {
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(24.0, 18.0), Sense::hover());
        paint_icon(
            ui.painter(),
            icon_value,
            Rect::from_center_size(
                egui::pos2(rect.left() + 9.0, rect.center().y),
                Vec2::splat(15.0),
            ),
            p.text_faint,
        );
        ui.allocate_ui_with_layout(
            Vec2::new(96.0, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(96.0);
                ui.label(
                    RichText::new(label)
                        .font(theme::regular(12.5))
                        .color(p.text_muted),
                );
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(value).font(theme::medium(12.5)).color(p.text));
            if !detail.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(detail)
                            .font(theme::regular(11.0))
                            .color(p.text_faint),
                    )
                    .wrap(),
                );
            }
        });
    });
    ui.add_space(2.0);
}

fn run_status_colors(p: &Palette, status: RunStatus) -> (Color32, Color32, &'static str) {
    match status {
        RunStatus::Success => (p.success, p.success_soft, "Success"),
        RunStatus::Failed => (p.danger, p.danger_soft, "Failed"),
        RunStatus::Cancelled => (p.warning, p.warning_soft, "Cancelled"),
        RunStatus::Interrupted => (p.warning, p.warning_soft, "Interrupted"),
        RunStatus::Running => (p.lavender, p.lavender_soft, "Running"),
    }
}

fn activity_mini_row(ui: &mut Ui, p: &Palette, run: &backitup_store::BackupRun) {
    let (color, _soft, label) = run_status_colors(p, run.status);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(30.0, 40.0), Sense::hover());
        paint_icon(
            ui.painter(),
            if run.status == RunStatus::Success {
                Icon::Check
            } else {
                Icon::Alert
            },
            Rect::from_center_size(
                egui::pos2(rect.left() + 12.0, rect.center().y),
                Vec2::splat(15.0),
            ),
            color,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(
                RichText::new(format!(
                    "{} · {} files · {}",
                    time_short(run.started_at),
                    run.backed_up_files,
                    format_bytes(run.archive_bytes)
                ))
                .font(theme::regular(12.5))
                .color(p.text),
            );
            let detail = match run.status {
                RunStatus::Success if run.skipped_files_count > 0 => {
                    format!(
                        "{} skipped · {}",
                        run.skipped_files_count,
                        run.archive_path.clone().unwrap_or_default()
                    )
                }
                RunStatus::Success => run.archive_path.clone().unwrap_or_default(),
                _ => run.error.clone().unwrap_or_else(|| label.to_string()),
            };
            ui.add(
                egui::Label::new(
                    RichText::new(detail)
                        .font(theme::regular(11.0))
                        .color(p.text_faint),
                )
                .truncate(),
            );
        });
    });
    ui.add_space(2.0);
}

fn performance_step(ui: &mut Ui, p: &Palette, number: &str, title: &str, text: &str) {
    inset_frame(p).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(
            RichText::new(number)
                .font(theme::semibold(11.0))
                .color(p.orange),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new(title)
                .font(theme::semibold(14.0))
                .color(p.text),
        );
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
            )
            .wrap(),
        );
    });
}

fn hook_editor(ui: &mut Ui, p: &Palette, title: &str, hook: &mut HookConfig) {
    ui.label(RichText::new(title).font(theme::medium(13.0)).color(p.text));
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let half = ((ui.available_width() - 8.0) / 2.0).max(120.0);
        ui.allocate_ui_with_layout(Vec2::new(half, 1.0), Layout::top_down(Align::Min), |ui| {
            text_input(
                ui,
                p,
                &mut hook.program,
                r"Program or script, e.g. C:\Tools\notify.exe",
                ui.available_width(),
            );
        });
        ui.allocate_ui_with_layout(Vec2::new(half, 1.0), Layout::top_down(Align::Min), |ui| {
            text_input(
                ui,
                p,
                &mut hook.args,
                "Optional arguments",
                ui.available_width(),
            );
        });
    });
}

fn table_text(ui: &mut Ui, width: f32, text: &str, color: Color32, font: egui::FontId) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 24.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.add(egui::Label::new(RichText::new(text).font(font).color(color)).truncate());
        },
    );
}

fn connector_colors(p: &Palette, icon: ConnectorIcon) -> (Color32, Color32) {
    match icon {
        ConnectorIcon::LocalFolder => (p.orange, p.orange_soft),
        ConnectorIcon::GoogleDrive => (
            Color32::from_rgb(66, 133, 244),
            Color32::from_rgba_unmultiplied(66, 133, 244, 28),
        ),
        ConnectorIcon::OneDrive => (
            Color32::from_rgb(74, 155, 255),
            Color32::from_rgba_unmultiplied(74, 155, 255, 26),
        ),
        ConnectorIcon::Dropbox => (
            Color32::from_rgb(57, 132, 255),
            Color32::from_rgba_unmultiplied(57, 132, 255, 26),
        ),
    }
}

fn connector_list_item(ui: &mut Ui, p: &Palette, view: &ConnectorView, selected: bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 62.0), Sense::click());
    let hovered = response.hovered();
    let fill = if selected {
        p.surface_hover
    } else if hovered {
        p.surface_alt
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    if selected {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, p.border_strong),
            egui::StrokeKind::Inside,
        );
    }
    let (accent, soft) = connector_colors(p, view.descriptor.icon);
    let available = view.descriptor.available;
    let tile = Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 18.0),
        Vec2::splat(36.0),
    );
    ui.painter().rect_filled(
        tile,
        CornerRadius::same(10),
        if available { soft } else { p.surface_active },
    );
    paint_connector_icon(
        ui.painter(),
        view.descriptor.icon,
        Rect::from_center_size(tile.center(), Vec2::splat(21.0)),
        if available { accent } else { p.text_faint },
    );
    let text_left = tile.right() + 10.0;
    ui.painter().text(
        egui::pos2(text_left, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        view.descriptor.name,
        theme::medium(13.0),
        if available { p.text } else { p.text_muted },
    );
    let (dot, subtitle) = if !available {
        (p.text_faint, "Planned connector".to_string())
    } else if view.status.connected {
        (
            p.success,
            if view.status.detail.is_empty() {
                "Ready".into()
            } else {
                truncate_text(&view.status.detail, 24)
            },
        )
    } else if view.status.configured {
        (p.warning, "Needs authorization".to_string())
    } else {
        (p.text_faint, "Not set up".to_string())
    };
    ui.painter().circle_filled(
        egui::pos2(text_left + 3.0, rect.center().y + 11.0),
        3.0,
        dot,
    );
    ui.painter().text(
        egui::pos2(text_left + 12.0, rect.center().y + 11.0),
        Align2::LEFT_CENTER,
        subtitle,
        theme::regular(11.0),
        p.text_muted,
    );
    paint_icon(
        ui.painter(),
        Icon::ChevronRight,
        Rect::from_center_size(
            egui::pos2(rect.right() - 16.0, rect.center().y),
            Vec2::splat(13.0),
        ),
        if selected { p.text } else { p.text_faint },
    );
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

fn read_google_client_json(path: &Path) -> std::result::Result<(String, String), String> {
    let raw =
        fs::read_to_string(path).map_err(|err| format!("Could not read OAuth JSON: {err}"))?;
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| format!("OAuth JSON is not valid JSON: {err}"))?;
    let client = parsed
        .get("installed")
        .or_else(|| parsed.get("web"))
        .unwrap_or(&parsed);
    let client_id = client
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "OAuth JSON is missing client_id. Download a Desktop app OAuth client from Google Cloud.".to_string())?;
    let client_secret = client
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "OAuth JSON is missing client_secret. Download a Desktop app OAuth client from Google Cloud.".to_string())?;
    Ok((client_id.to_string(), client_secret.to_string()))
}

fn archive_info_row(ui: &mut Ui, p: &Palette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(118.0, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(label)
                        .font(theme::regular(12.0))
                        .color(p.text_muted),
                );
            },
        );
        ui.label(RichText::new(value).font(theme::medium(12.0)).color(p.text));
    });
}

fn storage_bullet(ui: &mut Ui, p: &Palette, icon_value: Icon, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::hover());
        paint_icon(
            ui.painter(),
            icon_value,
            Rect::from_center_size(
                egui::pos2(rect.left() + 10.0, rect.center().y),
                Vec2::splat(14.0),
            ),
            p.lavender,
        );
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
            )
            .wrap(),
        );
    });
    ui.add_space(1.0);
}

/// Open Explorer with the file selected.
fn show_file(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants the quotes around the path only, and Windows paths
        // cannot contain a quote.
        Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    open_folder(path.parent().unwrap_or(path))
}

fn open_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("explorer.exe");
        command.arg(path);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg(path);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = Command::new("xdg-open");
        command.arg(path);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}
