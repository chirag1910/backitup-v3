use crate::icons::{paint_icon, Icon};
use crate::theme::{self, Palette};
use backitup_connectors::{CancelFlag, TransferProgress};
use backitup_core::{
    format_bytes, format_duration, format_speed, ArchiveFormat, BackupConfig, CompressionLevel,
    GraphicsApi, HookConfig, ThemePreference, UploadConfig, WindowMaterial, MAX_KEEP_DAYS,
    MAX_TIMES,
};
use backitup_engine::{
    ArchiveInfo, BackupPhase, BackupProgress, ExtractOutcome, ExtractProgress, JobControl,
    VerifyProgress, VerifyReport,
};
use backitup_service::{
    maintenance::{self, UpdateStatus},
    normalize_source_path, AppService, AppSnapshot, BackupJobResult, HistoryPage, JobEvent,
    UploadJobResult,
};
use backitup_store::{ConnectorRecord, HistoryFilter, RunStatus};
use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align, Align2, CentralPanel, Color32, Context, CornerRadius, CursorIcon, Frame, Id,
    Layout, Margin, Order, PointerButton, Rect, RichText, ScrollArea, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, Vec2, ViewportCommand,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HISTORY_LIMIT: usize = 250;
const HISTORY_PAGE: usize = 20;
const TOAST_SECONDS: f32 = 4.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Home,
    Files,
    Backup,
    Destinations,
    Restore,
    Tools,
    History,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Files => "Files",
            Self::Backup => "Backup",
            Self::Destinations => "Destinations",
            Self::Restore => "Restore",
            Self::Tools => "Tools",
            Self::History => "History",
            Self::Settings => "Settings",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Home => Icon::Home,
            Self::Files => Icon::Folder,
            Self::Backup => Icon::Shield,
            Self::Destinations => Icon::Cloud,
            Self::Restore => Icon::Download,
            Self::Tools => Icon::Archive,
            Self::History => Icon::Clock,
            Self::Settings => Icon::Settings,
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
    Disconnect {
        id: String,
        name: String,
    },
    ResetSettings,
    RemovePassword,
    DeletePlan {
        id: i64,
        name: String,
    },
    /// Keeping fewer days would drop dates that are there now.
    ShortenHistory {
        days: u32,
        dropped: usize,
    },
    DeleteEverywhere {
        paths: Vec<String>,
    },
    Reencrypt,
    Quit,
}

#[derive(Clone, Debug)]
enum ActiveJobKind {
    Backup,
    Compress,
    Upload {
        connector_id: String,
    },
    Verify,
    Extract,
    /// Rewriting the backup file itself.
    Rewrite,
    Connect {
        connector_id: String,
    },
    Schedule,
}

struct ActiveJob {
    kind: ActiveJobKind,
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
    Restored {
        result: std::result::Result<backitup_service::RestoreReport, String>,
        folder: Option<PathBuf>,
    },
    Checked(std::result::Result<backitup_service::CheckReport, String>),
    Rewritten(std::result::Result<&'static str, String>),
    Connect {
        connector_id: String,
        result: std::result::Result<ConnectorRecord, String>,
    },
    Schedule(std::result::Result<String, String>),
    /// A failure carries the title for its progress screen.
    QuickArchive(std::result::Result<QuickResult, (&'static str, String)>),
}

struct QuickResult {
    title: String,
    body: String,
    /// Folder holding the result.
    folder: Option<PathBuf>,
    /// False when part of the job failed, so the app stays open.
    clean: bool,
}

type Inspecting = (String, mpsc::Receiver<Result<ArchiveInfo, String>>);

type Picked = Box<dyn FnOnce(&mut BackitupApp, &Context, Vec<PathBuf>)>;

/// A file picker that is open, and what to do with its answer.
struct Picking {
    paths: mpsc::Receiver<Vec<PathBuf>>,
    then: Picked,
}

/// The main window, so a picker can stay on top of it.
#[derive(Clone, Copy)]
struct Owner(isize);

impl raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let hwnd = std::num::NonZeroIsize::new(self.0)
            .ok_or(raw_window_handle::HandleError::Unavailable)?;
        let raw = raw_window_handle::Win32WindowHandle::new(hwnd);
        // SAFETY: the main window outlives the pickers it opens.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw.into()) })
    }
}

impl raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

/// What the progress screen shows once its job has ended.
struct Finished {
    state: RunStatus,
    title: String,
    detail: String,
    /// The file the job made, for "Show file".
    file: Option<PathBuf>,
    /// The folder the job filled, for "Open folder".
    folder: Option<PathBuf>,
}

enum ArchiveOpResult {
    Verified(VerifyReport),
    Extracted(ExtractOutcome),
}

pub struct BackitupApp {
    accent: Option<theme::Accent>,
    /// Files page: 0 shows what is included, 1 what is excluded.
    sources_tab: usize,
    sizes: sizes::Sizes,
    /// Tools page: compress or extract.
    tool_tab: usize,
    restore: restore::RestoreState,
    /// Delete a plan's backup file along with the plan.
    delete_backup_too: bool,
    /// A password was changed, so copies elsewhere still have the old one.
    password_changed: bool,
    /// How each connected destination stands, and why the next backup
    /// would stop, as of the last reload.
    copy_states: Vec<(String, backitup_service::CopyState)>,
    backup_conflict: Option<String>,
    backup_advanced: bool,
    copy_advanced: bool,
    /// Why the latest change could not be saved.
    save_error: Option<String>,
    /// The drafts autosave last tried, so a bad value is not retried each frame.
    save_attempt: Option<(BackupConfig, String, UploadConfig)>,
    /// The page last drawn and when it appeared, for the fade in.
    shown_page: Page,
    shown_at: f64,
    extract_items: Vec<PathBuf>,
    service: AppService,
    snapshot: AppSnapshot,
    page: Page,
    logo: TextureHandle,
    /// Which icon the progress window wears, and each one ready to use.
    job_art: JobArt,
    job_icons: [(Arc<egui::IconData>, TextureHandle); 4],
    applied_theme: ThemePreference,
    applied_material_request: Option<WindowMaterial>,
    applied_effective_material: Option<Option<WindowMaterial>>,
    /// The backdrop Windows accepted, or None for an opaque window.
    effective_material: Option<WindowMaterial>,
    /// Drawn with DirectX.
    directx: bool,
    /// The window cannot show the desktop through.
    pub(crate) solid: bool,
    /// The step of the guide on screen.
    guide_step: Option<usize>,
    /// The plan being renamed, and the name typed so far.
    renaming_plan: Option<(i64, String)>,
    /// Scheduled backups waiting for the running one to end.
    due_plans: VecDeque<i64>,
    /// The graphics choice as it was when the window opened.
    started_graphics: GraphicsApi,
    /// Windows turned the window style down.
    style_refused: bool,
    sidebar_collapsed: bool,

    backup_draft: BackupConfig,
    save_location_draft: String,
    upload_draft: UploadConfig,
    schedule_enabled_draft: bool,
    schedule_time_draft: String,

    local_dir_draft: String,
    local_verify_draft: bool,
    archive_password_draft: String,
    /// The same password typed a second time.
    archive_password_again: String,
    new_exclusion_draft: String,
    /// The exclusion now in the field to be changed.
    editing_exclusion: Option<String>,
    exclusion_check: exclusions::Check,

    archive_path_draft: String,
    restore_dest_draft: String,
    overwrite_restore: bool,
    archive_info: Option<ArchiveInfo>,
    /// The backup whose contents are being listed, and where the list arrives.
    inspecting: Option<Inspecting>,
    archive_result: Option<ArchiveOpResult>,

    history_filter: HistoryFilter,
    history: HistoryPage,
    activity_tab: ActivityTab,
    /// The run whose skipped files are listed under it.
    skipped_open: Option<i64>,

    event_rx: Option<Receiver<JobEvent>>,
    done_rx: Option<Receiver<WorkerDone>>,
    active_job: Option<ActiveJob>,
    job_control: Option<Arc<JobControl>>,
    upload_cancel: Option<CancelFlag>,

    toasts: Vec<Toast>,
    confirm: Option<ConfirmAction>,
    tray: Option<tray::Tray>,
    /// The progress window was closed while its job runs on.
    job_hidden: bool,
    /// The main window is put away while something runs or shows its result:
    /// the app ends with that unless the window is opened again.
    background: bool,
    /// The backup running now was started by the schedule.
    scheduled_run: bool,
    /// Set when a scheduled backup did not fully succeed.
    scheduled_failed: Arc<AtomicBool>,
    told_about_hidden_job: bool,
    stash: crate::platform::Stash,
    /// Set when a tray or close request should show or hide the window.
    want_shown: Option<bool>,
    /// True once the app really means to exit, not just close to the tray.
    probe: probe::Probe,
    /// Smaller windows already given the current corners and backdrop.
    styled: Vec<(isize, bool, WindowMaterial)>,
    quitting: bool,
    /// Set when Quit waits for the running job to stop and tidy up.
    quit_when_stopped: Option<Instant>,
    told_about_tray: bool,
    finished: Option<Finished>,
    /// Title bar theme already given to the progress window.
    job_theme: Option<bool>,
    picking: Option<Picking>,
    /// The main window, while it is on screen.
    owner: isize,
    /// When the last right-click request came in.
    shell_arrived: Option<Instant>,
    shell_queue: VecDeque<backitup_shell::ShellRequest>,
    compress_items: Vec<PathBuf>,
    last_compressed: Option<PathBuf>,
    /// Chosen on the Compress tab; until then the backup's password switch.
    compress_protect: Option<bool>,
    compressing_to: PathBuf,
    update_rx: Option<Receiver<std::result::Result<UpdateStatus, String>>>,
    update_download: Option<Receiver<std::result::Result<PathBuf, String>>>,
    update_checked: Instant,
    update_status: Option<std::result::Result<UpdateStatus, String>>,
    /// F12 panel, only in debug builds.
    #[cfg(debug_assertions)]
    devtools_open: bool,
}

impl BackitupApp {
    pub fn new(cc: &eframe::CreationContext<'_>, service: AppService) -> Self {
        restore::sweep_opened();
        let ctx = &cc.egui_ctx;
        theme::install_fonts(ctx);
        let snapshot = service
            .snapshot(HistoryFilter::All, HISTORY_LIMIT)
            .unwrap_or_else(|_| AppSnapshot {
                plans: Vec::new(),
                plan: backitup_service::FIRST_PLAN,
                latest: None,
                latest_success: None,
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
        let accent = crate::platform::accent_colors();
        let palette = Palette::for_theme(theme_preference, None, accent);
        theme::apply_theme(ctx, &palette, theme_preference == ThemePreference::Dark);
        let logo = load_logo(ctx);
        let backup_draft = snapshot.config.backup.clone();
        let save_location_draft = backup_draft.save_location.to_string_lossy().to_string();
        let upload_draft = snapshot.config.upload.clone();
        let schedule_enabled_draft = snapshot.config.schedule.enabled;
        let schedule_time_draft = snapshot.config.schedule.times_text();
        let restore_dest = std::env::var("USERPROFILE")
            .map(|profile| {
                PathBuf::from(profile)
                    .join("Downloads")
                    .join("BackItUp Restored")
            })
            .unwrap_or_else(|_| PathBuf::from("BackItUp Restored"));
        let mut app = Self {
            accent,
            sources_tab: 0,
            sizes: Default::default(),
            tool_tab: 0,
            restore: Default::default(),
            delete_backup_too: false,
            password_changed: false,
            copy_states: Vec::new(),
            backup_conflict: None,
            backup_advanced: false,
            copy_advanced: false,
            save_error: None,
            save_attempt: None,
            shown_page: Page::Home,
            shown_at: -1.0,
            extract_items: Vec::new(),
            service,
            snapshot,
            page: Page::Home,
            logo,
            job_art: JobArt::Archive,
            job_icons: load_job_icons(ctx),
            applied_theme: theme_preference,
            applied_material_request: None,
            applied_effective_material: None,
            effective_material: None,
            directx: cc.wgpu_render_state.is_some(),
            solid: false,
            started_graphics: Default::default(),
            due_plans: VecDeque::new(),
            renaming_plan: None,
            guide_step: None,
            style_refused: false,
            sidebar_collapsed: false,
            backup_draft,
            save_location_draft,
            upload_draft,
            schedule_enabled_draft,
            schedule_time_draft,
            local_dir_draft: String::new(),
            local_verify_draft: false,
            archive_password_draft: String::new(),
            archive_password_again: String::new(),
            new_exclusion_draft: String::new(),
            editing_exclusion: None,
            exclusion_check: Default::default(),
            archive_path_draft: String::new(),
            restore_dest_draft: restore_dest.to_string_lossy().to_string(),
            overwrite_restore: false,
            archive_info: None,
            inspecting: None,
            archive_result: None,
            history_filter: HistoryFilter::All,
            history: HistoryPage::default(),
            skipped_open: None,
            activity_tab: ActivityTab::Backups,
            event_rx: None,
            done_rx: None,
            active_job: None,
            job_control: None,
            upload_cancel: None,
            toasts: Vec::new(),
            confirm: None,
            tray: None,
            job_hidden: false,
            background: false,
            scheduled_run: false,
            scheduled_failed: Default::default(),
            told_about_hidden_job: false,
            stash: Default::default(),
            want_shown: None,
            probe: Default::default(),
            styled: Vec::new(),
            quitting: false,
            quit_when_stopped: None,
            told_about_tray: false,
            finished: None,
            job_theme: None,
            picking: None,
            owner: 0,
            shell_queue: VecDeque::new(),
            shell_arrived: None,
            compress_items: Vec::new(),
            last_compressed: None,
            compress_protect: None,
            compressing_to: PathBuf::new(),
            update_rx: None,
            update_status: None,
            update_download: None,
            update_checked: Instant::now(),
            #[cfg(debug_assertions)]
            devtools_open: false,
        };
        if app.snapshot.config.general.check_updates {
            app.start_update_check(ctx);
        }
        app.load_history(0);
        app.check_backup_files();
        app.load_connector_draft();
        app.started_graphics = app.snapshot.config.general.graphics;
        // For a first run only; someone with files chosen knows the way.
        if !cfg!(test) && !app.snapshot.config.general.guide_seen && app.snapshot.sources.is_empty()
        {
            app.start_guide();
        }
        app.sync_schedule_draft();
        // Tests must not put icons in the real notification area.
        if !cfg!(test) {
            app.tray = tray::Tray::start(ctx);
        }
        app
    }

    fn palette(&self) -> Palette {
        Palette::for_theme(
            self.snapshot.config.general.theme,
            self.effective_material,
            self.accent,
        )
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
        let settings = self
            .snapshot
            .connectors
            .iter()
            .find(|view| view.descriptor.id == "local-folder")
            .and_then(|view| view.record.as_ref())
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
    }

    fn toast(&mut self, kind: ToastKind, message: impl Into<String>) {
        let mut message = message.into();
        if kind == ToastKind::Error {
            message = friendly(&message);
        }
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
        self.probe.refresh();
        let snapshot = self
            .service
            .snapshot(HistoryFilter::All, HISTORY_LIMIT)
            .map_err(|err| err.to_string())?;
        // A draft nobody is editing follows changes made elsewhere (the CLI,
        // the Explorer menu); autosave must not write the old value back.
        let backup_clean = !self.backup_dirty();
        let upload_clean = !self.upload_dirty();
        self.snapshot = snapshot;
        self.load_history(self.history.page);
        self.check_backup_files();
        if backup_clean {
            self.load_backup_draft();
        }
        if upload_clean {
            self.upload_draft = self.snapshot.config.upload.clone();
        }
        Ok(())
    }

    /// Look at the backup file and what each destination has.
    fn check_backup_files(&mut self) {
        // A file that cannot be read says so when it is used.
        self.backup_conflict = self.service.backup_conflict().ok().flatten();
        self.copy_states = self
            .snapshot
            .connectors
            .iter()
            .filter(|view| view.status.connected)
            .filter_map(|view| {
                let id = view.descriptor.id.to_string();
                let state = self.service.copy_state(&id).ok()?;
                Some((id, state))
            })
            .collect();
    }

    /// Read the page of history now on screen.
    fn load_history(&mut self, page: usize) {
        let uploads = self.activity_tab == ActivityTab::Uploads;
        match self
            .service
            .history_page(self.history_filter, uploads, page, HISTORY_PAGE)
        {
            Ok(found) => self.history = found,
            Err(err) => self.toast(ToastKind::Error, err.to_string()),
        }
    }

    fn load_backup_draft(&mut self) {
        self.backup_draft = self.snapshot.config.backup.clone();
        self.save_location_draft = self
            .backup_draft
            .save_location
            .to_string_lossy()
            .to_string();
    }

    fn sync_schedule_draft(&mut self) {
        self.schedule_enabled_draft = self.snapshot.config.schedule.enabled;
        self.schedule_time_draft = self.snapshot.config.schedule.times_text();
    }

    /// Save what is on the Backup and Destinations pages. Changes apply on
    /// their own, so success is silent and a problem stays on the page.
    fn flush_drafts(&mut self) -> bool {
        if !self.backup_dirty() && !self.upload_dirty() {
            self.save_error = None;
            return true;
        }
        let mut config = self.snapshot.config.clone();
        config.backup = self.backup_draft.clone();
        config.backup.save_location = PathBuf::from(self.save_location_draft.trim());
        config.upload = self.upload_draft.clone();
        let result = config
            .validate()
            .map_err(|err| err.to_string())
            .and_then(|()| {
                self.service
                    .save_config(&config)
                    .map_err(|err| err.to_string())
            });
        match result {
            Ok(()) => {
                self.backup_draft.save_location = config.backup.save_location.clone();
                self.snapshot.config = config;
                self.save_error = None;
                true
            }
            Err(err) => {
                self.save_error = Some(err);
                false
            }
        }
    }

    /// Runs every frame and saves once typing or dragging has stopped.
    fn autosave(&mut self, ctx: &Context) {
        let editing = ctx.memory(|memory| memory.focused().is_some())
            || ctx.input(|input| input.pointer.any_down());
        let closing = ctx.input(|input| input.viewport().close_requested());
        if editing && !closing {
            return;
        }
        let drafts = (
            self.backup_draft.clone(),
            self.save_location_draft.clone(),
            self.upload_draft.clone(),
        );
        if self.save_attempt.as_ref() != Some(&drafts) {
            if self.asks_before_shortening() {
                return;
            }
            self.flush_drafts();
            self.save_attempt = Some(drafts);
        }
    }

    /// Fewer days drops dates for good, so that is asked about first. The
    /// old number is put back until the answer.
    fn asks_before_shortening(&mut self) -> bool {
        let days = self.backup_draft.keep_days;
        let saved = self.snapshot.config.backup.keep_days;
        if days >= saved {
            return false;
        }
        let dropped = self.service.dates_dropped(days).unwrap_or(0);
        if dropped == 0 {
            return false;
        }
        self.backup_draft.keep_days = saved;
        self.confirm = Some(ConfirmAction::ShortenHistory { days, dropped });
        true
    }

    /// The daily backup switch and time apply as soon as they change.
    fn apply_schedule_draft(&mut self) {
        let saved = &self.snapshot.config.schedule;
        let Some(times) = parse_times(&self.schedule_time_draft) else {
            self.toast(ToastKind::Error, TIMES_HELP);
            self.sync_schedule_draft();
            return;
        };
        if self.schedule_enabled_draft == saved.enabled && times == saved.times() {
            self.sync_schedule_draft();
            return;
        }
        if self.schedule_enabled_draft || saved.enabled {
            if self.is_busy() {
                let wait = "Change the times after the running job finishes.";
                self.toast(ToastKind::Error, wait);
                self.sync_schedule_draft();
                return;
            }
            self.spawn_schedule();
            return;
        }
        // Off and staying off: only the time to remember.
        let mut config = self.snapshot.config.clone();
        config.schedule.set_times(&times);
        match self.service.save_config(&config) {
            Ok(()) => {
                self.snapshot.config = config;
                self.sync_schedule_draft();
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't save the time. {err}")),
        }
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
        self.update_checked = Instant::now();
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

    /// The version waiting to be installed.
    fn newer_version(&self) -> Option<String> {
        match &self.update_status {
            Some(Ok(status)) if status.newer => {
                Some(status.latest.trim_start_matches(['v', 'V']).to_string())
            }
            _ => None,
        }
    }

    /// Download the new setup program, then run it. A copy that was not
    /// installed by setup opens the download page instead.
    fn start_update(&mut self, ctx: &Context) {
        if self.update_download.is_some() {
            return;
        }
        let Some(Ok(status)) = &self.update_status else {
            return;
        };
        let installed = std::env::current_exe()
            .ok()
            .is_some_and(|exe| exe.with_file_name("unins000.exe").is_file());
        let Some(installer) = status.installer.clone().filter(|_| installed) else {
            if let Err(err) = open_link(&status.release_url) {
                self.toast(ToastKind::Error, format!("Could not open it: {err}"));
            }
            return;
        };
        if self.active_job.is_some() {
            self.toast(ToastKind::Info, "Update after the current job finishes.");
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-update".into())
            .spawn(move || {
                let folder = std::env::temp_dir().join("BackItUp-update");
                let result = maintenance::download_installer(&installer, &folder)
                    .map_err(|err| err.to_string());
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.update_download = Some(rx);
        }
    }

    fn poll_update(&mut self, ctx: &Context) {
        // The app can sit in the tray for days.
        if self.snapshot.config.general.check_updates
            && self.update_checked.elapsed() > Duration::from_secs(12 * 60 * 60)
        {
            self.start_update_check(ctx);
        }
        let Some(download) = &self.update_download else {
            return;
        };
        // Setup closes the app, so it waits for a running job.
        if self.active_job.is_some() {
            return;
        }
        let Ok(result) = download.try_recv() else {
            return;
        };
        self.update_download = None;
        let started = result.and_then(|setup| {
            std::process::Command::new(setup)
                .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
                .spawn()
                .map_err(|err| err.to_string())
        });
        match started {
            Ok(_) => {
                self.quitting = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Err(err) => {
                self.service.log_error("update", &err);
                self.toast(
                    ToastKind::Error,
                    "The update couldn't be installed. Try again later.",
                );
            }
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
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn is_busy(&self) -> bool {
        self.active_job.is_some() || self.picking.is_some()
    }

    /// Show a file picker. It runs on a thread of its own: opened from the
    /// drawing thread it can hang the window without ever appearing.
    fn pick(
        &mut self,
        ctx: &Context,
        show: impl FnOnce(rfd::FileDialog) -> Vec<PathBuf> + Send + 'static,
        then: impl FnOnce(&mut Self, &Context, Vec<PathBuf>) + 'static,
    ) {
        if self.picking.is_some() {
            return;
        }
        let owner = Owner(self.owner);
        let (tx, paths) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-picker".into())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new();
                if owner.0 != 0 {
                    dialog = dialog.set_parent(&owner);
                }
                let _ = tx.send(show(dialog));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.picking = Some(Picking {
                    paths,
                    then: Box::new(then),
                })
            }
            Err(err) => self.toast(ToastKind::Error, format!("Could not open it: {err}")),
        }
    }

    fn poll_picker(&mut self, ctx: &Context) {
        let Some(picking) = &self.picking else {
            return;
        };
        let picked = match picking.paths.try_recv() {
            Ok(picked) => picked,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Vec::new(),
        };
        if let Some(picking) = self.picking.take() {
            (picking.then)(self, ctx, picked);
        }
    }

    /// Run a job on a thread of its own, shown in the progress window.
    fn spawn_task(
        &mut self,
        kind: ActiveJobKind,
        work: impl FnOnce(mpsc::Sender<JobEvent>, Arc<JobControl>) -> WorkerDone + Send + 'static,
    ) {
        if self.is_busy() {
            return;
        }
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let control = Arc::new(JobControl::new());
        let worker_control = Arc::clone(&control);
        let spawned = std::thread::Builder::new()
            .name("backitup-task".into())
            .spawn(move || {
                let _ = done_tx.send(work(event_tx, worker_control));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(kind));
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't start: {err}")),
        }
    }

    fn last_run_summary(&self) -> String {
        self.snapshot
            .backups
            .first()
            .map(|run| {
                format!(
                    "{}  ·  {}  ·  {}",
                    plural(run.total_files as usize, "file"),
                    size_or_unchanged(run.archive_bytes),
                    format_duration(Duration::from_millis(run.duration_ms))
                )
            })
            .unwrap_or_default()
    }

    fn spawn_backup(&mut self) {
        if self.is_busy() || !self.flush_drafts() {
            return;
        }
        self.spawn_backup_with(self.service.clone());
    }

    /// Back up the plan `service` is on, which need not be the one shown.
    fn spawn_backup_with(&mut self, service: AppService) {
        if self.is_busy() {
            return;
        }
        // The plan's own count: it need not be the one on screen.
        let sources = service
            .snapshot(HistoryFilter::All, 1)
            .map(|snapshot| snapshot.sources.len());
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
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Backup));
                let what = match sources {
                    Ok(1) => "Preparing 1 source for backup.".to_string(),
                    Ok(count) => format!("Preparing {count} sources for backup."),
                    Err(_) => "Preparing the backup.".to_string(),
                };
                self.send_notification("Backup started", &what);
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
        let connector =
            connector_id.or_else(|| self.snapshot.config.upload.connector_ids.first().cloned());
        let Some(connector) = connector else {
            self.toast(ToastKind::Warning, "Choose a destination first.");
            self.page = Page::Destinations;
            return;
        };
        let service = self.service.clone();
        let (event_tx, event_rx) = mpsc::channel::<JobEvent>();
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let cancel = CancelFlag::new();
        let worker_cancel = cancel.clone();
        let worker_connector = connector.clone();
        let worker_name = connector.clone();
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
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Upload {
                    connector_id: connector,
                }));
                self.send_notification(
                    "Upload started",
                    &format!(
                        "Sending your latest backup to {}.",
                        connector_name(&worker_name)
                    ),
                );
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not start upload worker: {err}"),
            ),
        }
    }

    /// `changes` are laid over the connector's saved settings.
    fn spawn_connect(&mut self, id: &str, changes: Value) {
        if self.is_busy() {
            return;
        }
        let id = id.to_string();
        let mut settings = self
            .snapshot
            .connectors
            .iter()
            .find(|view| view.descriptor.id == id)
            .and_then(|view| view.record.as_ref())
            .map(|record| record.settings.clone())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if let Some(changes) = changes.as_object() {
            for (key, value) in changes {
                settings[key.as_str()] = value.clone();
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
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Connect { connector_id: id }));
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't connect. {err}")),
        }
    }

    fn spawn_verify(&mut self) {
        if self.is_busy() {
            return;
        }
        let path = PathBuf::from(self.archive_path_draft.trim());
        if self.archive_path_draft.trim().is_empty() {
            self.toast(ToastKind::Error, "Choose a backup file first.");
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
                self.job_hidden = false;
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
            self.toast(ToastKind::Error, "Choose a backup file first.");
            return;
        }
        if self.restore_dest_draft.trim().is_empty() {
            self.toast(ToastKind::Error, "Choose where the files should go.");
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
                self.job_hidden = false;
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
        let Some(times) = parse_times(&self.schedule_time_draft) else {
            self.toast(ToastKind::Error, TIMES_HELP);
            return;
        };
        let enabled = self.schedule_enabled_draft;
        let executable = match std::env::current_exe() {
            Ok(path) => backitup_service::windowless_exe(path),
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
                    .configure_schedule(enabled, &times, &executable)
                    .map_err(|err| err.to_string());
                let _ = done_tx.send(WorkerDone::Schedule(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = None;
                self.done_rx = Some(done_rx);
                self.job_control = None;
                self.upload_cancel = None;
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Schedule));
            }
            Err(err) => self.toast(
                ToastKind::Error,
                format!("Could not update schedule: {err}"),
            ),
        }
    }

    /// Listing a large TAR.ZST means unpacking all of it, so it runs on its
    /// own thread.
    fn inspect_current_archive(&mut self) {
        let path = self.archive_path_draft.trim().to_string();
        if path.is_empty() {
            self.toast(ToastKind::Error, "Choose a backup file first.");
            return;
        }
        if matches!(&self.inspecting, Some((reading, _)) if *reading == path) {
            return;
        }
        let service = self.service.clone();
        let (tx, rx) = mpsc::channel();
        let target = path.clone();
        let spawned = std::thread::Builder::new()
            .name("backitup-inspect".into())
            .spawn(move || {
                let result = service
                    .inspect_archive(&target)
                    .map_err(|err| err.to_string());
                let _ = tx.send(result);
            });
        match spawned {
            Ok(_) => self.inspecting = Some((path, rx)),
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't read that file. {err}")),
        }
    }

    fn poll_inspect(&mut self, ctx: &Context) {
        let Some((path, rx)) = &self.inspecting else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err("The file could not be read.".into()),
        };
        // Another file may have been chosen in the meantime.
        let current = *path == self.archive_path_draft.trim();
        self.inspecting = None;
        match result {
            Ok(info) if current => self.archive_info = Some(info),
            Err(err) if current => {
                self.toast(ToastKind::Error, format!("Couldn't read that file. {err}"))
            }
            _ => {}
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

    /// Start hidden in the tray for the scheduled backup.
    pub(crate) fn start_in_background(&mut self, failed: Arc<AtomicBool>) {
        self.background = true;
        self.guide_step = None;
        self.scheduled_failed = failed;
        self.want_shown = Some(false);
        self.told_about_tray = true;
        self.start_scheduled_backup(self.service.clone());
    }

    /// The scheduled backup runs out of sight; the tray icon opens it.
    fn start_scheduled_backup(&mut self, service: AppService) {
        // Save what can be saved. A bad value on screen must not stop the
        // schedule, which runs with what was saved before.
        self.flush_drafts();
        self.spawn_backup_with(service);
        self.job_hidden = true;
        self.scheduled_run = true;
    }

    fn end_scheduled_run(&mut self, result: &std::result::Result<BackupJobResult, String>) {
        let (line, ok) = match result {
            Ok(result) => (
                format!(
                    "run {} status={} archive={} error={}{}",
                    result.run_id,
                    result.status.as_str(),
                    result
                        .archive_path
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default(),
                    result.error.as_deref().unwrap_or(""),
                    result
                        .upload_error
                        .as_ref()
                        .map(|err| format!("; upload failed: {err}"))
                        .unwrap_or_default()
                ),
                result.status == RunStatus::Success && result.upload_error.is_none(),
            ),
            Err(err) => (format!("automatic backup could not run: {err}"), false),
        };
        maintenance::append_log(&self.snapshot.data_dir, "auto-backup.log", &line);
        if !ok {
            self.scheduled_failed.store(true, Ordering::SeqCst);
        }
    }

    /// A run started for the schedule leaves once there is nothing to look at.
    fn leave_when_done(&mut self, ctx: &Context) {
        if !self.background {
            return;
        }
        if !self.stash.hidden() {
            self.background = false;
        } else if self.active_job.is_none()
            && self.due_plans.is_empty()
            // Another task may have just handed its plan over.
            && !backitup_service::backup_requested(&self.snapshot.data_dir)
            && (self.job_hidden || self.finished.is_none())
            && self.shell_queue.is_empty()
        {
            self.background = false;
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn show_window(&mut self, ctx: &Context) {
        self.want_shown = Some(true);
        ctx.request_repaint();
    }

    /// Really exit, asking first if a job would be cut short.
    /// Close once the cancelled job has removed its partial file. Some steps,
    /// such as waiting for a sign-in, can't be stopped, hence the limit.
    fn poll_quit(&mut self, ctx: &Context) {
        let Some(asked) = self.quit_when_stopped else {
            return;
        };
        if self.active_job.is_none() || asked.elapsed() > Duration::from_secs(10) {
            self.quit_when_stopped = None;
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn quit(&mut self, ctx: &Context) {
        if self.is_busy() {
            self.confirm = Some(ConfirmAction::Quit);
            ctx.request_repaint();
        } else {
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Closing the window ends BackItUp, unless a job would go with it: then the
    /// window is put away and the job carries on.
    fn handle_close(&mut self, ctx: &Context, frame: &eframe::Frame) {
        let closing = ctx.input(|input| input.viewport().close_requested());
        let working = self.active_job.is_some();
        let showing = self.finished.is_some() && !self.job_hidden;
        if closing && !self.quitting && self.tray.is_some() && (working || showing) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.want_shown = Some(false);
            self.background = true;
            if working && !self.told_about_tray {
                self.told_about_tray = true;
                self.send_notification(
                    "BackItUp is still running",
                    "Open it again from the tray icon.",
                );
            }
        }
        match self.want_shown.take() {
            Some(true) => {
                let was_hidden = self.stash.hidden();
                self.stash.show(frame);
                if !was_hidden {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
            }
            Some(false) => self.stash.hide(frame),
            None => self.stash.keep_hidden(frame),
        }
    }

    /// Poll the tray icon, its menu and cross-process show requests. These are
    /// cheap channel/file checks, so they run on the UI thread without
    /// blocking; the timer keeps a hidden window capable of waking itself.
    fn poll_auxiliary_signals(&mut self, ctx: &Context) {
        let show_request = self.snapshot.data_dir.join("show-request");
        if show_request.is_file() {
            let _ = fs::remove_file(&show_request);
            self.job_hidden = false;
            self.show_window(ctx);
        }
        let opened = self.snapshot.data_dir.join("open-request");
        if opened.is_file() {
            let file = fs::read_to_string(&opened).unwrap_or_default();
            let _ = fs::remove_file(&opened);
            if !file.trim().is_empty() {
                self.restore_from(PathBuf::from(file.trim()), restore::At::Latest);
                self.show_window(ctx);
            }
        }
        while let Some(asked) = self.tray.as_ref().and_then(tray::Tray::next) {
            // The icon brings back a progress window that was closed to it.
            self.job_hidden = false;
            match asked {
                tray::Asked::Job => ctx.send_viewport_cmd_to(
                    egui::ViewportId::from_hash_of("backitup-job"),
                    ViewportCommand::Focus,
                ),
                tray::Asked::Show => self.show_window(ctx),
                tray::Asked::Exit => self.quit(ctx),
            }
        }
        let data_dir = self.snapshot.data_dir.clone();
        for plan in backitup_service::take_backup_requests(&data_dir) {
            if !self.due_plans.contains(&plan) {
                self.due_plans.push_back(plan);
            }
        }
        if !self.is_busy() {
            if let Some(plan) = self.due_plans.pop_front() {
                match self.service.for_plan(plan) {
                    Ok(service) => self.start_scheduled_backup(service),
                    Err(err) => self.toast(
                        ToastKind::Error,
                        format!("A scheduled backup could not start: {err}"),
                    ),
                }
            }
        }
        for request in backitup_shell::take_pending_requests(&data_dir) {
            merge_request(&mut self.shell_queue, request);
            self.shell_arrived = Some(Instant::now());
        }
        // Some file managers send one request for each selected item, so
        // wait until they have stopped coming.
        let settled = self
            .shell_arrived
            .is_none_or(|at| at.elapsed() >= SHELL_SETTLE);
        if !settled {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if settled && !self.shell_queue.is_empty() && !self.is_busy() {
            // Compressing and extracting have a window of their own, so the
            // main one only comes out for changes to the file lists.
            let lists_changed = self.shell_queue.iter().any(|request| {
                matches!(
                    request.action,
                    backitup_shell::ShellAction::AddInclusion
                        | backitup_shell::ShellAction::AddExclusion
                )
            });
            if lists_changed {
                self.show_window(ctx);
            }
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
        self.page = Page::Files;
        self.sources_tab = 0;
        let mut message = format!(
            "Added {added} item{} to back up, {already} already there",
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
        self.send_notification("Files updated", &message);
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
        self.page = Page::Files;
        self.sources_tab = 1;
        let mut message = format!(
            "Excluded {added} item{}, {already} already excluded",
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
        self.send_notification("Exclusions updated", &message);
    }

    pub(super) fn protects_archives(&self) -> bool {
        self.compress_protect
            .unwrap_or(self.snapshot.config.backup.encrypt)
    }

    fn spawn_quick_compress(&mut self, paths: &[PathBuf], ctx: &Context) -> bool {
        if paths.is_empty() {
            return false;
        }
        let config = self.snapshot.config.clone();
        let format = config.backup.format;
        let encrypt = self.protects_archives();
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
        let folder = paths[0].parent().map(Path::to_path_buf);
        let filter_extension = if encrypt { "age" } else { format.extension() };
        let paths = paths.to_vec();
        self.pick(
            ctx,
            move |dialog| {
                let mut dialog = dialog
                    .set_title("Compress the selected items with BackItUp")
                    .set_file_name(&default_name)
                    .add_filter("BackItUp archive", &[filter_extension]);
                if let Some(folder) = folder {
                    dialog = dialog.set_directory(folder);
                }
                dialog.save_file().into_iter().collect()
            },
            move |app, _, picked| match picked.into_iter().next() {
                Some(output) => app.start_compress(paths, output),
                None => app.toast(
                    ToastKind::Info,
                    "Compression cancelled. No archive was changed.",
                ),
            },
        );
        true
    }

    fn start_compress(&mut self, paths: Vec<PathBuf>, output: PathBuf) {
        let config = self.snapshot.config.clone();
        let format = config.backup.format;
        let compression = config.backup.compression;
        let encrypt = self.protects_archives();
        let output = backitup_service::with_archive_suffix(output, format, encrypt);
        let worker_paths = paths.clone();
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
                        title: "Compression finished".into(),
                        body: format!(
                            "{} compressed into {}{}",
                            plural(outcome.backed_up_files as usize, "file"),
                            outcome.archive_path.display(),
                            if encrypt {
                                ", protected with your password"
                            } else {
                                ""
                            }
                        ),
                    })
                    .map_err(|err| ("Compression failed", err.to_string()));
                let _ = done_tx.send(WorkerDone::QuickArchive(result));
            });
        match spawned {
            Ok(_) => {
                self.event_rx = Some(event_rx);
                self.done_rx = Some(done_rx);
                self.job_control = Some(control);
                self.upload_cancel = None;
                self.job_hidden = false;
                self.active_job = Some(ActiveJob::new(ActiveJobKind::Compress));
                self.compressing_to = output.clone();
                self.send_notification(
                    "Compression started",
                    &format!(
                        "Building an archive from {} selected item{}.",
                        paths.len(),
                        if paths.len() == 1 { "" } else { "s" }
                    ),
                );
            }
            Err(err) => {
                self.toast(
                    ToastKind::Error,
                    format!("Could not start compression: {err}"),
                );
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
            // Never unpack on top of a folder that is already there.
            while destination.exists() || jobs.iter().any(|(_, used)| used == &destination) {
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
                            let name = archive.file_name().unwrap_or(archive.as_os_str());
                            failures.push(format!(
                                "{}: {}",
                                name.to_string_lossy(),
                                friendly(&err.to_string())
                            ));
                        }
                    }
                }
                let result = if cancelled {
                    Err(("Extraction failed", "cancelled".to_string()))
                } else if archives_done == 0 && !failures.is_empty() {
                    Err(("Extraction failed", failures.join("; ")))
                } else {
                    let files = plural(files_done as usize, "file");
                    let mut body = if count == 1 {
                        format!("{files} extracted.")
                    } else {
                        format!("{files} from {archives_done} of {count} archives.")
                    };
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
                            "Extraction finished".into()
                        } else {
                            "Extracted with errors".into()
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
                self.job_hidden = false;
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
            WorkerDone::Restored { result, folder } => self.restored(result, folder),
            WorkerDone::Checked(result) => self.checked(result),
            WorkerDone::Rewritten(result) => {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
                self.finished = Some(match result {
                    Ok(done) => {
                        // What was on screen is no longer what the file holds.
                        if self.restore.loaded.is_some() {
                            self.restore.ticked.clear();
                            if let Some(file) = self.restore.file.clone() {
                                self.restore = Default::default();
                                let page = self.page;
                                self.restore_from(file, restore::At::Latest);
                                self.page = page;
                            }
                        }
                        ended(RunStatus::Success, "Backup rewritten", done)
                    }
                    Err(err) => ended(RunStatus::Failed, "That didn't work", &friendly(&err)),
                });
            }
            WorkerDone::Backup(result) => {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
                if std::mem::take(&mut self.scheduled_run) {
                    self.end_scheduled_run(&result);
                }
                self.finished = Some(match result {
                    Ok(result) => {
                        let file = result.archive_path.clone().map(PathBuf::from);
                        match result.status {
                            RunStatus::Success => {
                                let detail = self.last_run_summary();
                                // A failed copy must not read as all done.
                                match &result.upload_error {
                                    Some(error) => self.send_notification(
                                        "Backed up, but not copied",
                                        &friendly(error),
                                    ),
                                    None => self.send_notification("Backup finished", &detail),
                                }
                                match &result.upload_error {
                                    Some(error) => Finished {
                                        state: RunStatus::Interrupted,
                                        title: "Backed up, but not copied".into(),
                                        detail: friendly(error),
                                        file,
                                        folder: None,
                                    },
                                    None => Finished {
                                        state: RunStatus::Success,
                                        title: "Backup finished".into(),
                                        detail,
                                        file,
                                        folder: None,
                                    },
                                }
                            }
                            RunStatus::Cancelled => ended(
                                RunStatus::Cancelled,
                                "Backup cancelled",
                                "Your previous backup is unchanged.",
                            ),
                            _ => {
                                let error =
                                    friendly_backup(result.error.as_deref().unwrap_or_default());
                                self.send_notification("Backup failed", &error);
                                ended(RunStatus::Failed, "Backup failed", &error)
                            }
                        }
                    }
                    Err(err) => {
                        self.send_notification("Backup failed", &friendly_backup(&err));
                        ended(RunStatus::Failed, "Backup failed", &friendly_backup(&err))
                    }
                });
            }
            WorkerDone::Upload(result) => {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
                let failed =
                    |error: &str| ended(RunStatus::Failed, "Copy failed", &friendly(error));
                self.finished = Some(match result {
                    Ok(result) => match result.status {
                        RunStatus::Success => {
                            let place = connector_name(&result.connector_id);
                            let detail = format!("Your latest backup is now in {place}.");
                            self.send_notification("Copy finished", &detail);
                            ended(RunStatus::Success, "Copy finished", &detail)
                        }
                        RunStatus::Cancelled => ended(
                            RunStatus::Cancelled,
                            "Copy cancelled",
                            "Nothing was changed.",
                        ),
                        _ => failed(result.error.as_deref().unwrap_or_default()),
                    },
                    Err(err) => failed(&err),
                });
            }
            WorkerDone::Verify(result) => {
                self.finished = Some(match result {
                    Ok(report) => {
                        self.archive_info = Some(report.info.clone());
                        let done = match report.warnings.first() {
                            None => ended(
                                RunStatus::Success,
                                "No damage found",
                                &format!("{} checked.", format_bytes(report.bytes_checked)),
                            ),
                            Some(warning) => {
                                ended(RunStatus::Interrupted, "Some problems were found", warning)
                            }
                        };
                        self.archive_result = Some(ArchiveOpResult::Verified(report));
                        done
                    }
                    Err(err) => ended(RunStatus::Failed, "Check failed", &friendly(&err)),
                });
            }
            WorkerDone::Extract(result) => match result {
                Ok(outcome) => {
                    let folder = outcome.destination.clone();
                    self.finished = Some(Finished {
                        folder: Some(folder.clone()),
                        ..ended(
                            RunStatus::Success,
                            "Restore finished",
                            &format!(
                                "{} restored.",
                                plural(outcome.files_extracted as usize, "file")
                            ),
                        )
                    });
                    self.archive_result = Some(ArchiveOpResult::Extracted(outcome));
                    self.close_after_task(ctx, &folder);
                }
                Err(err) => {
                    self.finished =
                        Some(ended(RunStatus::Failed, "Restore stopped", &friendly(&err)));
                }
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
                        match connector_id.as_str() {
                            "google-drive" => "Google Drive connected.",
                            "onedrive" => "OneDrive connected.",
                            _ => "Folder connected.",
                        },
                    );
                }
                Err(err) => {
                    if let Err(reload_err) = self.reload() {
                        self.toast(ToastKind::Error, reload_err);
                    }
                    self.toast(ToastKind::Error, format!("Couldn't connect. {err}"));
                }
            },
            WorkerDone::Schedule(result) => {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
                self.sync_schedule_draft();
                match result {
                    Ok(_) => {
                        let schedule = self.snapshot.config.schedule.clone();
                        let message = if schedule.enabled {
                            let times: Vec<String> =
                                schedule.times().into_iter().map(clock).collect();
                            format!("Daily backup set for {}.", times.join(", "))
                        } else {
                            "Daily backup turned off.".to_string()
                        };
                        self.toast(ToastKind::Success, message);
                    }
                    Err(err) => {
                        self.service.log_error("schedule", &err);
                        self.toast(
                            ToastKind::Error,
                            "Couldn't change the daily backup. Windows didn't allow it.",
                        );
                    }
                }
            }
            WorkerDone::QuickArchive(result) => match result {
                Ok(result) => {
                    self.send_notification(&result.title, &result.body);
                    let mut done = Finished {
                        folder: result.folder.clone(),
                        ..ended(
                            if result.clean {
                                RunStatus::Success
                            } else {
                                RunStatus::Interrupted
                            },
                            &result.title,
                            &result.body,
                        )
                    };
                    if result.title.starts_with("Extract") && result.clean {
                        self.extract_items.clear();
                    }
                    if result.title.starts_with("Compress") {
                        self.compress_items.clear();
                        self.last_compressed = Some(self.compressing_to.clone());
                        done.file = self.last_compressed.clone();
                        done.folder = None;
                    }
                    self.finished = Some(done);
                    if let (true, Some(folder)) = (result.clean, &result.folder) {
                        self.close_after_task(ctx, folder);
                    }
                }
                Err((title, err)) => {
                    self.finished = Some(if err.contains("cancel") {
                        let kept = if title.starts_with("Extract") {
                            "Files already extracted were kept."
                        } else {
                            "Nothing was saved."
                        };
                        ended(RunStatus::Cancelled, "Cancelled", kept)
                    } else {
                        let error = friendly(&err);
                        self.send_notification(title, &error);
                        ended(RunStatus::Failed, title, &error)
                    });
                }
            },
        }
        ctx.request_repaint();
    }

    fn confirm_action(&mut self, ctx: &Context, action: ConfirmAction) {
        match action {
            ConfirmAction::ShortenHistory { days, .. } => {
                self.backup_draft.keep_days = days;
                self.flush_drafts();
                self.save_attempt = None;
            }
            ConfirmAction::DeleteEverywhere { paths } => {
                let Some(service) = self.service_for_open_backup() else {
                    return self.toast(
                        ToastKind::Error,
                        "Open a plan's own backup to remove things from it.",
                    );
                };
                self.spawn_task(ActiveJobKind::Rewrite, move |_, control| {
                    WorkerDone::Rewritten(
                        service
                            .delete_from_all_dates(&paths, &control)
                            .map(|()| "Removed from every date.")
                            .map_err(|err| err.to_string()),
                    )
                });
            }
            ConfirmAction::Reencrypt => {
                let service = self.service.clone();
                self.spawn_task(ActiveJobKind::Rewrite, move |_, control| {
                    WorkerDone::Rewritten(
                        service
                            .reencrypt_backup(&control)
                            .map(|()| "The backup has a new key. Copy it to your destinations.")
                            .map_err(|err| err.to_string()),
                    )
                });
            }
            ConfirmAction::Quit => {
                self.cancel_active();
                self.quit_when_stopped = Some(Instant::now());
            }
            ConfirmAction::DeletePlan { id, .. } => self.delete_plan(id),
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
                    self.toast(ToastKind::Success, "All items removed.");
                }
                Err(err) => self.toast(ToastKind::Error, format!("Could not clear sources: {err}")),
            },
            ConfirmAction::ClearExclusions => match self.service.clear_exclusions() {
                Ok(()) => {
                    self.editing_exclusion = None;
                    self.new_exclusion_draft.clear();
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
                        if self.upload_draft.copies_to(&id) {
                            self.upload_draft.set_copy(&id, false);
                        }
                        self.load_connector_draft();
                        self.toast(ToastKind::Success, format!("Disconnected from {name}."));
                    }
                    Err(err) => {
                        self.toast(ToastKind::Error, format!("Could not disconnect: {err}"))
                    }
                }
            }
            ConfirmAction::RemovePassword => match self.service.clear_archive_password() {
                Ok(()) => {
                    self.snapshot.archive_password_set = false;
                    self.toast(ToastKind::Success, "Password removed.");
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Couldn't remove the password. {err}"),
                ),
            },
            ConfirmAction::ResetSettings => match self.service.reset_settings() {
                Ok(()) => {
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                    self.load_backup_draft();
                    self.upload_draft = self.snapshot.config.upload.clone();
                    self.sync_schedule_draft();
                    self.toast(ToastKind::Success, "Settings reset.");
                }
                Err(err) => {
                    self.toast(ToastKind::Error, format!("Could not reset settings: {err}"))
                }
            },
        }
        ctx.request_repaint();
    }
}

/// The order of `load_job_icons`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobArt {
    Archive,
    Upload,
    Extract,
    App,
}

fn load_job_icons(ctx: &Context) -> [(Arc<egui::IconData>, TextureHandle); 4] {
    let art: [(&str, &[u8]); 4] = [
        ("job-archive", include_bytes!("../assets/job-archive.png")),
        ("job-upload", include_bytes!("../assets/job-upload.png")),
        ("job-extract", include_bytes!("../assets/job-extract.png")),
        ("job-app", include_bytes!("../assets/icon.png")),
    ];
    art.map(|(name, bytes)| {
        let rgba = image::load_from_memory(bytes)
            .expect("embedded job icon must decode")
            .to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let pixels = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let icon = egui::IconData {
            rgba: rgba.into_raw(),
            width: size[0] as u32,
            height: size[1] as u32,
        };
        let texture = ctx.load_texture(name, pixels, TextureOptions::LINEAR);
        (Arc::new(icon), texture)
    })
}

fn load_logo(ctx: &Context) -> TextureHandle {
    let bytes = include_bytes!("../assets/icon.png");
    let decoded = image::load_from_memory(bytes).expect("embedded application icon must decode");
    let rgba = decoded.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    ctx.load_texture("backitup-logo", pixels, TextureOptions::LINEAR)
}

const TIMES_HELP: &str = "Enter up to 48 times like 09:00, 21:30.";

/// One or more times of day, separated by commas.
fn parse_times(value: &str) -> Option<Vec<u16>> {
    let mut times = value
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(parse_time_input)
        .collect::<Option<Vec<_>>>()?;
    times.sort_unstable();
    times.dedup();
    (1..=MAX_TIMES).contains(&times.len()).then_some(times)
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

impl eframe::App for BackitupApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for folder in &self.restore.opened {
            restore::remove_opened(folder);
        }
    }

    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.owner = crate::platform::window_of(frame)
            .filter(|_| !self.stash.hidden())
            .unwrap_or_default();
        self.poll_picker(ctx);
        self.poll_inspect(ctx);
        self.poll_restore(ctx);
        self.sizes.poll();
        self.poll_workers(ctx);
        self.poll_quit(ctx);
        self.poll_update(ctx);
        self.poll_auxiliary_signals(ctx);
        if let Some(result) = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.update_rx = None;
            if matches!(&result, Ok(status) if status.newer) {
                self.toast(ToastKind::Info, "A new version is available. See Settings.");
            }
            self.update_status = Some(result);
        }
        let desired_theme = self.snapshot.config.general.theme;
        let requested_material = self.snapshot.config.general.window_material;
        if self.applied_material_request != Some(requested_material)
            || desired_theme != self.applied_theme
        {
            self.effective_material = (!self.solid
                && crate::platform::apply_window_material(
                    frame,
                    requested_material,
                    desired_theme == ThemePreference::Dark,
                ))
            .then_some(requested_material);
            // Tests have no real window to ask.
            self.style_refused = !cfg!(test)
                && !self.solid
                && requested_material != WindowMaterial::Solid
                && self.effective_material.is_none();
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
        crate::platform::hide_system_buttons(frame);
        self.handle_close(ctx, frame);
        self.leave_when_done(ctx);
        if let Some(tray) = &self.tray {
            let job = self.active_job.is_some().then_some(self.job_art as usize);
            tray.set_status(job, self.status_line());
        }
        if self.active_job.is_some() {
            self.finished = None;
        }
        self.handle_window_edges(ctx);
        #[cfg(debug_assertions)]
        self.devtools(ctx);
        CentralPanel::default()
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::ZERO))
            .show(ctx, |ui| self.window(ui, &palette, ctx));
        // Small windows of their own come out washed out when they are
        // see-through under DirectX, so there they are painted solid.
        let popup = if self.directx {
            Palette::for_theme(desired_theme, None, self.accent)
        } else {
            palette.clone()
        };
        self.show_job(ctx, &popup);
        self.autosave(ctx);
        self.show_guide(ctx, &palette);
        self.show_toasts(ctx, &palette);
        self.show_confirm(ctx, &popup);
        // Keep tray/menu/request polling alive while the main window is hidden
        // in the notification area and no user input is arriving.
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Premultiplied: a see-through window has to clear to all zeroes.
        if self.effective_material.is_none() {
            self.palette().bg.to_normalized_gamma_f32()
        } else {
            [0.0; 4]
        }
    }
}

const SHELL_SETTLE: Duration = Duration::from_millis(700);

/// Add a request to the queue, joining it to the one before when both ask for
/// the same thing.
fn merge_request(
    queue: &mut VecDeque<backitup_shell::ShellRequest>,
    request: backitup_shell::ShellRequest,
) {
    match queue.back_mut() {
        Some(last) if last.action == request.action => {
            for path in request.paths {
                if !last.paths.contains(&path) {
                    last.paths.push(path);
                }
            }
        }
        _ => queue.push_back(request),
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

/// Right-aligned content inside a bounded height. Using `Ui::with_layout`
/// directly inside a `ScrollArea` lets the child claim the full remaining
/// viewport height.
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

fn clock(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Turn the errors people actually hit into something they can act on.
/// Why a backup failed, with what can be done about a file that is blocked.
fn friendly_backup(error: &str) -> String {
    let mut text = friendly(error);
    if text.ends_with("Windows blocked access.") {
        text.push_str(" Turn on \u{201c}Skip files that can't be read\u{201d} in Backup.");
    }
    text
}

/// Why a file was left out of a backup, in a few words.
pub(crate) fn skip_reason(reason: &str) -> String {
    let code = reason
        .rsplit_once("(os error ")
        .and_then(|(_, rest)| rest.split(')').next());
    match code {
        Some("32" | "33") => "In use by another program".into(),
        Some("5") => "Windows blocked access".into(),
        Some("2" | "3") => "Removed while backing up".into(),
        _ if reason.starts_with("symbolic links") => "A link, which isn't followed".into(),
        _ if reason.starts_with("special filesystem") => "Not an ordinary file".into(),
        _ => reason.into(),
    }
}

fn friendly(error: &str) -> String {
    const DAMAGED: [&str; 4] = [
        "invalid Zip archive",
        "archive is damaged",
        "unsupported archive format",
        "Unknown frame descriptor",
    ];
    if DAMAGED.iter().any(|mark| error.contains(mark)) {
        // Keep the file's name when a list of failures put one in front.
        let name = error.split_once(": ").map(|(name, _)| name);
        let reason = "This file is damaged or isn't a backup archive.";
        return match name.filter(|name| name.ends_with(".zip") || name.ends_with(".zst")) {
            Some(name) => format!("{name}: {reason}"),
            None => reason.into(),
        };
    }
    if error.contains("os error 5") || error.contains("Access is denied") {
        const BLOCKED: &str = "Windows blocked access.";
        // Keep what was being attempted, when the message starts with it.
        match error.split_once(". ") {
            Some((attempt, _)) if attempt.starts_with("Couldn't") => {
                format!("{attempt}. {BLOCKED}")
            }
            _ => BLOCKED.into(),
        }
    } else {
        let error = error.replace(
            "remote service returned HTTP ",
            "the service returned error ",
        );
        // Drop the labels the layers below put in front of their messages.
        [
            "connector configuration: ",
            "configuration: ",
            "invalid input: ",
            "file error: ",
            "not found: ",
            "authentication failed: ",
        ]
        .iter()
        .fold(error, |text, label| text.replace(label, ""))
    }
}

/// A run that added nothing records no size.
fn size_or_unchanged(bytes: u64) -> String {
    if bytes == 0 {
        "No changes".into()
    } else {
        format_bytes(bytes)
    }
}

fn ended(state: RunStatus, title: &str, detail: &str) -> Finished {
    Finished {
        state,
        title: title.to_string(),
        detail: detail.to_string(),
        file: None,
        folder: None,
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

/// Open a web page in the default browser.
fn open_link(url: &str) -> std::io::Result<()> {
    Command::new("explorer.exe").arg(url).spawn().map(|_| ())
}

fn open_folder(path: &Path) -> std::io::Result<()> {
    // Windows would open some other folder for one it cannot find.
    if !path.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "That folder doesn't exist yet.",
        ));
    }
    crate::platform::open_path(path)
}

#[path = "exclusions.rs"]
mod exclusions;
#[path = "guide.rs"]
mod guide;
#[path = "plans.rs"]
mod plans;
#[path = "probe.rs"]
mod probe;
#[path = "restore.rs"]
mod restore;
#[path = "sizes.rs"]
mod sizes;
#[path = "tray.rs"]
mod tray;
#[path = "views.rs"]
mod views;
use views::{connector_name, plural};

#[cfg(test)]
#[path = "ui_tests.rs"]
mod ui_tests;
