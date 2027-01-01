use backitup_connectors::{AuthEvent, CancelFlag};
use backitup_core::{
    format_bytes, format_duration, format_speed, AppConfig, ArchiveFormat, CompressionLevel,
    HookConfig, ThemePreference, WindowMaterial,
};
use backitup_engine::{BackupPhase, JobControl};
use backitup_service::{
    maintenance, normalize_source_path, with_archive_suffix, AppService, BackupJobResult, JobEvent,
    Point, Restore, RestoreOptions, ServiceError, UploadJobResult,
};
use backitup_store::{HistoryFilter, RunStatus};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Parser, Debug)]
#[command(
    name = "backitup",
    version,
    about = "Fast, scriptable Windows backups with an optional desktop window",
    long_about = "BackItUp is one executable: run it with no arguments (or `backitup ui`) for the desktop window, or use its command-line commands to configure sources and exclusions, tune compression and RAM preloading, run backups, restore archives, manage connectors, upload and schedule unattended jobs. Every capability is available from the CLI."
)]
struct Cli {
    /// Use a custom data directory instead of %LOCALAPPDATA%\BackItUp-v3\data
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Emit machine-readable JSON instead of human-readable text
    #[arg(long, global = true)]
    json: bool,
    /// Suppress live progress output (final summaries and errors still print)
    #[arg(short, long, global = true)]
    quiet: bool,
    /// Internal entry point used by Windows Task Scheduler
    #[arg(long, hide = true)]
    auto_backup: bool,
    /// Work on this plan instead of the first one (see `status`)
    #[arg(long, global = true, value_name = "ID")]
    plan: Option<i64>,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Open the desktop window (the default when no command is given)
    Ui {
        /// A backup file to open on the Restore page
        file: Option<PathBuf>,
    },
    /// Show data location, active configuration, sources and connector status
    Status,
    /// Run a backup now, optionally overriding settings for this run only
    Backup(BackupArgs),
    /// Upload the latest finished archive through a configured connector
    Upload(UploadArgs),
    /// Compress selected files/folders immediately into one archive
    Compress(CompressArgs),
    /// Add or remove the Windows Explorer context-menu entries
    Shell {
        #[command(subcommand)]
        command: ShellCmd,
    },
    /// Manage included files and folders
    Sources {
        #[command(subcommand)]
        command: SourcesCmd,
    },
    /// Manage exclusion substrings and glob patterns
    Excludes {
        #[command(subcommand)]
        command: ExcludesCmd,
    },
    /// Inspect, change, import or export configuration
    Settings {
        #[command(subcommand)]
        command: SettingsCmd,
    },
    /// Configure and manage local and cloud destinations
    Connectors {
        #[command(subcommand)]
        command: ConnectorsCmd,
    },
    /// Show or clear backup history
    History(HistoryArgs),
    /// Show cloud/local upload history
    Transfers(TransfersArgs),
    /// Show or clear the error log
    Logs {
        /// Delete the log after showing it
        #[arg(long)]
        clear: bool,
    },
    /// Check GitHub for a newer release
    CheckUpdate,
    /// Restore from a backup (.bku) or extract a ZIP or TAR.ZST archive
    Restore {
        archive: PathBuf,
        destination: PathBuf,
        /// Backup files only: YYYY-MM-DD or "YYYY-MM-DD HH:MM" (default: latest)
        #[arg(long)]
        date: Option<String>,
        /// Backup files only: a file or folder to restore; repeat for several
        #[arg(long)]
        path: Vec<String>,
        /// Replace existing files instead of preserving them
        #[arg(long)]
        overwrite: bool,
        /// Read the archive password from the first line of standard input
        #[arg(long)]
        password_stdin: bool,
    },
    /// List the dates a backup can be restored to
    Points {
        /// The plan's own backup file when left out
        file: Option<PathBuf>,
        /// Read the password from the first line of standard input
        #[arg(long)]
        password_stdin: bool,
    },
    /// Read and check everything in a backup, ZIP or TAR.ZST
    Verify {
        archive: PathBuf,
        /// Read the archive password from the first line of standard input
        #[arg(long)]
        password_stdin: bool,
    },
    /// Show archive metadata without reading all file data
    Inspect {
        archive: PathBuf,
        /// Read the archive password from the first line of standard input
        #[arg(long)]
        password_stdin: bool,
    },
    /// Manage the daily Windows scheduled backup
    Schedule {
        #[command(subcommand)]
        command: ScheduleCmd,
    },
}

#[derive(Args, Debug)]
struct BackupArgs {
    /// Continue a backup file that is there but was not made by this plan
    #[arg(long)]
    adopt: bool,
    /// Write a separate backup file somewhere else for this run only
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// Write a separate backup file under this name
    #[arg(long)]
    name: Option<String>,
    /// Enable RAM preloading for this run
    #[arg(long, conflicts_with = "no_preload")]
    preload: bool,
    /// Disable RAM preloading for this run
    #[arg(long, conflicts_with = "preload")]
    no_preload: bool,
    /// RAM preload cache size in GB for this run
    #[arg(long, value_name = "GB")]
    preload_gb: Option<f64>,
    /// Skip unreadable files for this run
    #[arg(long, conflicts_with = "no_skip_errors")]
    skip_errors: bool,
    /// Fail the backup when a file cannot be read (this run only)
    #[arg(long, conflicts_with = "skip_errors")]
    no_skip_errors: bool,
    /// Do not auto-upload after this run, even if enabled in settings
    #[arg(long)]
    no_upload: bool,
}

#[derive(Args, Debug)]
struct UploadArgs {
    /// Replace a different or newer backup that is at the destination
    #[arg(long)]
    replace: bool,
    /// Connector id; defaults to the configured upload connector
    #[arg(long)]
    connector: Option<String>,
}

#[derive(Args, Debug)]
struct CompressArgs {
    /// Destination archive. The appropriate extension is appended if missing.
    #[arg(long)]
    output: PathBuf,
    /// Archive format (defaults to the saved backup plan)
    #[arg(long, value_enum)]
    format: Option<FormatArg>,
    /// Compression level (defaults to the saved backup plan)
    #[arg(long, value_enum)]
    compression: Option<CompressionArg>,
    /// Encrypt the archive with the stored/BACKITUP_ARCHIVE_PASSWORD password
    #[arg(long)]
    encrypt: Option<bool>,
    /// Files and/or folders to include. All selected items go into one archive.
    #[arg(required = true, value_name = "PATHS")]
    paths: Vec<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum ShellCmd {
    /// Register the context-menu entries for the current user
    Install,
    /// Remove the context-menu entries
    Uninstall,
    /// Show whether the entries are registered
    Status,
}

#[derive(Subcommand, Debug)]
enum SourcesCmd {
    List,
    Add {
        paths: Vec<String>,
    },
    Remove {
        path: String,
    },
    Clear {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ExcludesCmd {
    List,
    Add {
        patterns: Vec<String>,
    },
    Remove {
        pattern: String,
    },
    Clear {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SettingsCmd {
    Show,
    /// Return every setting to its default (keeps sources, history, connectors)
    Reset {
        #[arg(long)]
        yes: bool,
    },
    /// Change one or more settings; omitted settings keep their current value
    Set(SettingsSetArgs),
    Export {
        file: Option<PathBuf>,
    },
    Import {
        file: PathBuf,
    },
}

#[derive(Args, Debug, Default)]
struct SettingsSetArgs {
    #[arg(long)]
    output_dir: Option<PathBuf>,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    skip_errors: Option<bool>,
    #[arg(long)]
    preload: Option<bool>,
    #[arg(long)]
    preload_gb: Option<f64>,
    /// Respect each repository's .gitignore hierarchy and .git/info/exclude
    #[arg(long)]
    gitignore: Option<bool>,
    /// Days of history to keep (1 to 365)
    #[arg(long)]
    keep_days: Option<u32>,
    /// Protect the backup with a password
    #[arg(long)]
    encrypt: Option<bool>,
    /// Store a new archive password read from the first stdin line
    #[arg(long, conflicts_with = "clear_archive_password")]
    archive_password_stdin: bool,
    /// Remove the stored archive password from the secret vault
    #[arg(long, conflicts_with = "archive_password_stdin")]
    clear_archive_password: bool,
    #[arg(long, value_enum)]
    theme: Option<ThemeArg>,
    /// Window material: acrylic, mica or glass
    #[arg(long, value_enum)]
    material: Option<MaterialArg>,
    /// Show Windows notifications for backup/upload start, completion and failure
    #[arg(long)]
    notifications: Option<bool>,
    /// Open the result folder and close the app after compress or extract
    #[arg(long)]
    close_after_archive: Option<bool>,
    /// Check for a newer release when the app starts
    #[arg(long)]
    check_updates: Option<bool>,
    /// GitHub owner/name that publishes releases (empty: the build's own)
    #[arg(long)]
    update_repo: Option<String>,
    #[arg(long)]
    auto_upload: Option<bool>,
    /// Connector id to use for uploads (for example google-drive or local-folder)
    /// Repeat, or separate with commas, to copy to several places
    #[arg(long, value_delimiter = ',')]
    upload_connector: Vec<String>,
    #[arg(long, conflicts_with = "upload_connector")]
    clear_upload_connector: bool,
    /// Daily backup time in 24-hour HH:MM; apply with `schedule apply`
    #[arg(long)]
    backup_time: Option<String>,
    /// Daily backup preference; apply with `schedule apply`
    #[arg(long)]
    auto_backup: Option<bool>,
    #[arg(long)]
    backup_success_hook: Option<String>,
    #[arg(long)]
    backup_success_args: Option<String>,
    #[arg(long)]
    backup_failure_hook: Option<String>,
    #[arg(long)]
    backup_failure_args: Option<String>,
    #[arg(long)]
    upload_success_hook: Option<String>,
    #[arg(long)]
    upload_success_args: Option<String>,
    #[arg(long)]
    upload_failure_hook: Option<String>,
    #[arg(long)]
    upload_failure_args: Option<String>,
}

#[derive(Subcommand, Debug)]
enum ConnectorsCmd {
    List,
    Show {
        id: String,
    },
    /// Save non-secret settings and authorize if needed (Google opens a browser)
    Connect(ConnectArgs),
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    Test {
        id: String,
    },
    Disconnect {
        id: String,
    },
}

#[derive(Args, Debug)]
struct ConnectArgs {
    id: String,
    /// Local/NAS destination directory
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Read back local copies and verify their SHA-256
    #[arg(long, conflicts_with = "no_verify")]
    verify: bool,
    #[arg(long, conflicts_with = "verify")]
    no_verify: bool,
    /// Google OAuth desktop client id
    #[arg(long)]
    client_id: Option<String>,
    /// Google OAuth client secret (prefer --credentials-file or env var)
    #[arg(long)]
    client_secret: Option<String>,
    /// Read the Google client secret from standard input
    #[arg(long, conflicts_with_all = ["client_secret", "credentials_file"])]
    client_secret_stdin: bool,
    /// Import a Google OAuth desktop client JSON downloaded from Google Cloud
    #[arg(long)]
    credentials_file: Option<PathBuf>,
    /// Optional Google Drive folder id; otherwise an app-managed BackItUp folder is used
    #[arg(long)]
    folder_id: Option<String>,
    /// Raw JSON settings for any connector (merged last)
    #[arg(long)]
    settings_json: Option<String>,
}

#[derive(Args, Debug)]
struct HistoryArgs {
    #[arg(long, default_value_t = 30)]
    limit: usize,
    #[arg(long, value_enum, default_value_t = HistoryFilterArg::All)]
    filter: HistoryFilterArg,
    #[arg(long)]
    clear: bool,
    #[arg(long)]
    yes: bool,
}

#[derive(Args, Debug)]
struct TransfersArgs {
    #[arg(long, default_value_t = 30)]
    limit: usize,
    #[arg(long, value_enum, default_value_t = HistoryFilterArg::All)]
    filter: HistoryFilterArg,
}

#[derive(Subcommand, Debug)]
enum ScheduleCmd {
    Show,
    Apply {
        /// Times of day HH:MM, separated by commas; defaults to the stored ones
        #[arg(long)]
        time: Option<String>,
        /// Executable to register; defaults to this CLI executable
        #[arg(long)]
        exe: Option<PathBuf>,
        /// Remove the scheduled task
        #[arg(long, conflicts_with = "time")]
        disable: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum FormatArg {
    Zip,
    #[value(name = "tar-zst")]
    TarZst,
}

impl From<FormatArg> for ArchiveFormat {
    fn from(value: FormatArg) -> Self {
        match value {
            FormatArg::Zip => Self::Zip,
            FormatArg::TarZst => Self::TarZst,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CompressionArg {
    None,
    Fast,
    Normal,
    High,
}

impl From<CompressionArg> for CompressionLevel {
    fn from(value: CompressionArg) -> Self {
        match value {
            CompressionArg::None => Self::None,
            CompressionArg::Fast => Self::Fast,
            CompressionArg::Normal => Self::Normal,
            CompressionArg::High => Self::High,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ThemeArg {
    Dark,
    Light,
}

impl From<ThemeArg> for ThemePreference {
    fn from(value: ThemeArg) -> Self {
        match value {
            ThemeArg::Dark => Self::Dark,
            ThemeArg::Light => Self::Light,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum MaterialArg {
    Acrylic,
    #[value(alias = "mica-alt")]
    Mica,
    Glass,
    Solid,
}

impl From<MaterialArg> for WindowMaterial {
    fn from(value: MaterialArg) -> Self {
        match value {
            MaterialArg::Acrylic => Self::Acrylic,
            MaterialArg::Mica => Self::Mica,
            MaterialArg::Glass => Self::Glass,
            MaterialArg::Solid => Self::Solid,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum HistoryFilterArg {
    All,
    Success,
    Failed,
}

impl From<HistoryFilterArg> for HistoryFilter {
    fn from(value: HistoryFilterArg) -> Self {
        match value {
            HistoryFilterArg::All => Self::All,
            HistoryFilterArg::Success => Self::Success,
            HistoryFilterArg::Failed => Self::Failed,
        }
    }
}

mod gui_instance {
    use std::io;
    use std::path::Path;

    #[cfg(windows)]
    pub struct Guard {
        _handle: *mut std::ffi::c_void,
    }

    #[cfg(not(windows))]
    pub struct Guard;

    pub enum Acquire {
        Primary(Guard),
        AlreadyRunning,
    }

    #[cfg(windows)]
    pub fn acquire(data_dir: &Path) -> io::Result<Acquire> {
        use std::ffi::c_void;
        use std::hash::{Hash, Hasher};

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateMutexW(
                attributes: *mut c_void,
                initial_owner: i32,
                name: *const u16,
            ) -> *mut c_void;
            fn CloseHandle(handle: *mut c_void) -> i32;
            fn SetLastError(error: u32);
        }

        let absolute = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        absolute
            .to_string_lossy()
            .to_ascii_lowercase()
            .hash(&mut hasher);
        let name = format!("Local\\BackItUp.Gui.{:016x}", hasher.finish());
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 name. The mutex has
        // no security descriptor so it is available to the current user's
        // normal processes.
        let handle = unsafe {
            SetLastError(0);
            CreateMutexW(std::ptr::null_mut(), 0, wide.as_ptr())
        };
        let last_error = io::Error::last_os_error();
        if handle.is_null() {
            return Err(last_error);
        }
        if last_error.raw_os_error() == Some(183) {
            // ERROR_ALREADY_EXISTS: the handle is still valid and must close.
            unsafe {
                CloseHandle(handle);
            }
            return Ok(Acquire::AlreadyRunning);
        }
        Ok(Acquire::Primary(Guard { _handle: handle }))
    }

    #[cfg(windows)]
    impl Drop for Guard {
        fn drop(&mut self) {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
            }
            // SAFETY: this handle came from CreateMutexW and is closed once.
            unsafe {
                CloseHandle(self._handle);
            }
        }
    }

    #[cfg(not(windows))]
    pub fn acquire(_data_dir: &Path) -> io::Result<Acquire> {
        Ok(Acquire::Primary(Guard))
    }

    /// Ask the already-running GUI to come out of the notification area.
    pub fn request_show(data_dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        std::fs::write(data_dir.join("show-request"), b"show")
    }
}

fn main() -> ExitCode {
    backitup_app::set_process_app_user_model_id(backitup_app::notifications::APP_USER_MODEL_ID);
    // COM starts the context-menu server with `-Embedding`, which is not a
    // command-line option, so it is handled before argument parsing.
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg.eq_ignore_ascii_case("-Embedding") || arg.eq_ignore_ascii_case("/Embedding"))
    {
        backitup_app::hide_private_console();
        let code = match std::env::current_exe() {
            Ok(exe) => backitup_shell::run_embedding(&backitup_service::default_data_dir(), &exe),
            Err(_) => 1,
        };
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let cli = Cli::parse();
    // The daily task's launcher asks for the app, hidden in the tray.
    if cli.auto_backup && cli.command.is_none() && std::env::var_os(BACKGROUND).is_some() {
        if let Some(code) = scheduled_in_app(&cli) {
            return code;
        }
    }
    let gui_mode = !cli.auto_backup && matches!(cli.command, None | Some(Commands::Ui { .. }));
    if gui_mode {
        let raw_dir = cli
            .data_dir
            .clone()
            .unwrap_or_else(backitup_service::default_data_dir);
        let data_dir = std::path::absolute(&raw_dir).unwrap_or(raw_dir);
        // Read by the window, whether it is this one or one already open.
        if let Some(Commands::Ui { file: Some(file) }) = &cli.command {
            let file = std::path::absolute(file).unwrap_or_else(|_| file.clone());
            let asked = fs::create_dir_all(&data_dir).and_then(|()| {
                fs::write(
                    data_dir.join("open-request"),
                    file.to_string_lossy().as_bytes(),
                )
            });
            if let Err(err) = asked {
                eprintln!("error: could not open {}: {err}", file.display());
            }
        }
        match gui_instance::acquire(&data_dir) {
            Ok(gui_instance::Acquire::AlreadyRunning) => {
                if let Err(err) = gui_instance::request_show(&data_dir) {
                    eprintln!("error: could not signal the running BackItUp window: {err}");
                    return ExitCode::from(1);
                }
                return ExitCode::SUCCESS;
            }
            Ok(gui_instance::Acquire::Primary(guard)) => {
                backitup_app::hide_private_console();
                repair_task(&data_dir);
                let code = backitup_app::run_gui_for_data_dir(Some(&data_dir));
                drop(guard);
                return ExitCode::from(code);
            }
            Err(err) => {
                backitup_app::show_error_dialog(
                    "BackItUp could not start",
                    &format!("The single-instance guard could not be created.\n\n{err}"),
                );
                return ExitCode::from(1);
            }
        }
    }
    let data_dir = cli
        .data_dir
        .clone()
        .unwrap_or_else(backitup_service::default_data_dir);
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("error: {err}");
            maintenance::append_error(&data_dir, "cli", &err.to_string());
            ExitCode::from(1)
        }
    }
}

/// Update a daily task made by an earlier version. Only the real app does:
/// the task belongs to it, not to a copy run on another data folder.
fn repair_task(data_dir: &Path) {
    let usual = backitup_service::default_data_dir();
    if std::path::absolute(&usual).unwrap_or(usual) != data_dir {
        return;
    }
    let data_dir = data_dir.to_path_buf();
    std::thread::spawn(move || {
        let repaired = backitup_service::AppService::with_data_dir(&data_dir)
            .and_then(|service| service.repair_schedules());
        if let Err(err) = repaired {
            maintenance::append_error(&data_dir, "schedule", &err.to_string());
        }
    });
}

const BACKGROUND: &str = "BACKITUP_BACKGROUND";

/// Hand the scheduled backup to the running app, or start one out of sight.
/// `None` leaves it to run here, without a window.
fn scheduled_in_app(cli: &Cli) -> Option<ExitCode> {
    let raw_dir = cli
        .data_dir
        .clone()
        .unwrap_or_else(backitup_service::default_data_dir);
    let data_dir = std::path::absolute(&raw_dir).unwrap_or(raw_dir);
    match gui_instance::acquire(&data_dir).ok()? {
        gui_instance::Acquire::AlreadyRunning => {
            let plan = cli.plan.unwrap_or(backitup_service::FIRST_PLAN);
            backitup_service::request_backup(&data_dir, plan).ok()?;
            Some(ExitCode::SUCCESS)
        }
        gui_instance::Acquire::Primary(guard) => {
            backitup_app::hide_private_console();
            repair_task(&data_dir);
            let code = backitup_app::run_scheduled_backup(
                &data_dir,
                cli.plan.unwrap_or(backitup_service::FIRST_PLAN),
            );
            drop(guard);
            code.map(ExitCode::from)
        }
    }
}

fn cmd_logs(service: &AppService, clear: bool) -> CliResult<u8> {
    let path = maintenance::error_log_path(service.data_dir());
    match fs::read_to_string(&path) {
        Ok(text) => print!("{text}"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => println!("No errors logged."),
        Err(err) => return Err(Box::new(err)),
    }
    if clear && path.is_file() {
        fs::remove_file(path)?;
    }
    Ok(0)
}

fn cmd_check_update(service: &AppService, cli: &Cli) -> CliResult<u8> {
    let repo = maintenance::update_repo(&service.load_config()?).ok_or_else(|| {
        ServiceError::InvalidInput(
            "no release repository; set one with `settings set --update-repo owner/name`".into(),
        )
    })?;
    let status = maintenance::check_for_update(&repo)?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else if status.newer {
        println!(
            "Version {} is available: {}",
            status.latest, status.release_url
        );
    } else {
        println!("Up to date (version {}).", status.current);
    }
    Ok(0)
}

fn open_service(cli: &Cli) -> CliResult<AppService> {
    let service = match &cli.data_dir {
        Some(dir) => AppService::with_data_dir(dir)?,
        None => AppService::open_default()?,
    };
    // A scheduled task that names no plan means the first one ever made.
    let plan = cli
        .plan
        .or_else(|| cli.auto_backup.then_some(backitup_service::FIRST_PLAN));
    Ok(match plan {
        Some(plan) => service.for_plan(plan)?,
        None => service,
    })
}

fn run(mut cli: Cli) -> CliResult<u8> {
    let service = open_service(&cli)?;
    if cli.auto_backup {
        if cli.command.is_some() {
            return Err(Box::new(ServiceError::InvalidInput(
                "--auto-backup cannot be combined with a subcommand".into(),
            )));
        }
        return auto_backup(&service, &cli);
    }
    let command = cli.command.take().unwrap_or(Commands::Status);
    match command {
        Commands::Ui { .. } => Err(Box::new(ServiceError::InvalidInput(
            "the desktop window is handled by the top-level launcher".into(),
        ))),
        Commands::Status => cmd_status(&service, &cli),
        Commands::Backup(args) => cmd_backup(&service, &cli, args),
        Commands::Upload(args) => cmd_upload(&service, &cli, args),
        Commands::Compress(args) => cmd_compress(&service, &cli, args),
        Commands::Shell { command } => cmd_shell(&cli, command),
        Commands::Sources { command } => cmd_sources(&service, &cli, command),
        Commands::Excludes { command } => cmd_excludes(&service, &cli, command),
        Commands::Settings { command } => cmd_settings(&service, &cli, command),
        Commands::Connectors { command } => cmd_connectors(&service, &cli, command),
        Commands::History(args) => cmd_history(&service, &cli, args),
        Commands::Transfers(args) => cmd_transfers(&service, &cli, args),
        Commands::Logs { clear } => cmd_logs(&service, clear),
        Commands::CheckUpdate => cmd_check_update(&service, &cli),
        Commands::Restore {
            archive,
            destination,
            date,
            path,
            overwrite,
            password_stdin,
        } => cmd_restore(
            &service,
            &cli,
            &archive,
            &destination,
            overwrite,
            date.as_deref(),
            path,
            password_stdin,
        ),
        Commands::Points {
            file,
            password_stdin,
        } => {
            let password = read_password_flag(password_stdin)?;
            let file = match file {
                Some(file) => file,
                None => service.load_config()?.backup_path(),
            };
            print_points(&service, &cli, &file, password.as_deref())
        }
        Commands::Verify {
            archive,
            password_stdin,
        } => cmd_verify(&service, &cli, &archive, password_stdin),
        Commands::Inspect {
            archive,
            password_stdin,
        } => cmd_inspect(&service, &cli, &archive, password_stdin),
        Commands::Schedule { command } => cmd_schedule(&service, &cli, command),
    }
}

fn auto_backup(service: &AppService, cli: &Cli) -> CliResult<u8> {
    let control = Arc::new(JobControl::new());
    install_job_cancel(Arc::clone(&control))?;
    let allow_notifications = service
        .load_config()
        .map(|config| config.general.allow_notifications)
        .unwrap_or(false);
    if allow_notifications {
        backitup_app::notifications::show("Backup started", "Scheduled backup started.");
    }
    let result = match run_with_events(cli.quiet, |tx| service.run_backup(tx, Some(control))) {
        Ok(result) => result,
        Err(err) => {
            append_auto_log(
                service.data_dir(),
                &format!("automatic backup could not run: {err}"),
            );
            if allow_notifications {
                backitup_app::notifications::show("Backup failed", &err.to_string());
            }
            return Err(Box::new(err));
        }
    };
    emit_backup_result(&result, cli.json, cli.quiet, true)?;
    let upload_note = result
        .upload_error
        .as_ref()
        .map(|err| format!("; upload failed: {err}"))
        .unwrap_or_default();
    append_auto_log(
        service.data_dir(),
        &format!(
            "run {} status={} archive={} backed_up={} error={}{}",
            result.run_id,
            result.status.as_str(),
            result
                .archive_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            result
                .outcome
                .as_ref()
                .map(|outcome| outcome.backed_up_files)
                .unwrap_or(0),
            result.error.as_deref().unwrap_or(""),
            upload_note
        ),
    );
    if allow_notifications {
        match result.status {
            RunStatus::Success => {
                let archive = result
                    .archive_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "the backup folder".into());
                backitup_app::notifications::show(
                    "Backup completed",
                    &format!(
                        "{} files saved to {archive}.",
                        result
                            .outcome
                            .as_ref()
                            .map(|outcome| outcome.backed_up_files)
                            .unwrap_or(0)
                    ),
                );
                if let Some(error) = &result.upload_error {
                    backitup_app::notifications::show("Upload failed", error);
                }
            }
            RunStatus::Cancelled => backitup_app::notifications::show(
                "Backup cancelled",
                "The previous archive was preserved.",
            ),
            _ => backitup_app::notifications::show(
                "Backup failed",
                result.error.as_deref().unwrap_or("Unknown error"),
            ),
        }
    }
    Ok(
        if result.status == RunStatus::Success && result.upload_error.is_none() {
            0
        } else {
            1
        },
    )
}

fn append_auto_log(data_dir: &Path, line: &str) {
    maintenance::append_log(data_dir, "auto-backup.log", line);
}

fn run_with_events<T>(quiet: bool, call: impl FnOnce(&mpsc::Sender<JobEvent>) -> T) -> T {
    let (tx, rx) = mpsc::channel::<JobEvent>();
    let printer = std::thread::Builder::new()
        .name("backitup-cli-progress".into())
        .spawn(move || print_events(rx, quiet))
        .ok();
    let result = call(&tx);
    drop(tx);
    if let Some(printer) = printer {
        let _ = printer.join();
    }
    result
}

fn install_job_cancel(control: Arc<JobControl>) -> CliResult<()> {
    let hits = Arc::new(AtomicUsize::new(0));
    ctrlc::set_handler(move || {
        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
            eprintln!("\nCancelling… (press Ctrl+C again to exit immediately)");
            control.cancel();
        } else {
            std::process::exit(130);
        }
    })
    .map_err(|err| Box::new(err) as Box<dyn std::error::Error>)
}

fn install_upload_cancel(cancel: CancelFlag) -> CliResult<()> {
    let hits = Arc::new(AtomicUsize::new(0));
    ctrlc::set_handler(move || {
        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
            eprintln!("\nCancelling upload…");
            cancel.cancel();
        } else {
            std::process::exit(130);
        }
    })
    .map_err(|err| Box::new(err) as Box<dyn std::error::Error>)
}

fn print_events(rx: mpsc::Receiver<JobEvent>, quiet: bool) {
    if quiet {
        return;
    }
    let mut phase = String::new();
    let mut line_open = false;
    for event in rx {
        match event {
            JobEvent::Backup(progress) => {
                let next = match progress.phase {
                    BackupPhase::Scanning => "Scanning sources",
                    BackupPhase::Compressing => "Building archive",
                    BackupPhase::Finalizing => "Finalizing archive",
                    BackupPhase::Completed => "Completed",
                    BackupPhase::Failed => "Failed",
                    BackupPhase::Cancelled => "Cancelled",
                };
                if next != phase {
                    if line_open {
                        eprintln!();
                    }
                    eprintln!("  {next}…");
                    phase = next.to_string();
                }
                let fraction = progress.fraction() * 100.0;
                let files = if progress.files_total > 0 {
                    format!("  {}/{} files", progress.files_done, progress.files_total)
                } else if progress.files_done > 0 {
                    format!("  {} files found", progress.files_done)
                } else {
                    String::new()
                };
                eprint!(
                    "\r  {:>3.0}%  {} / {}{}  {}     ",
                    fraction,
                    format_bytes(progress.bytes_done),
                    format_bytes(progress.bytes_total),
                    files,
                    format_speed(progress.speed_bytes_per_sec)
                );
                let _ = std::io::stderr().flush();
                line_open = true;
            }
            JobEvent::Upload { progress, .. } => {
                let next = progress.phase;
                if next != phase {
                    if line_open {
                        eprintln!();
                    }
                    eprintln!("  {next}…");
                    phase = next.to_string();
                }
                eprint!(
                    "\r  {:>3.0}%  {} / {}     ",
                    progress.fraction() * 100.0,
                    format_bytes(progress.bytes_done),
                    format_bytes(progress.bytes_total)
                );
                let _ = std::io::stderr().flush();
                line_open = true;
            }
            JobEvent::Verify(progress) => {
                if phase != "Verifying" {
                    if line_open {
                        eprintln!();
                    }
                    eprintln!("  Verifying…");
                    phase = "Verifying".into();
                }
                let fraction = if progress.bytes_total > 0 {
                    progress.bytes_done as f32 / progress.bytes_total as f32
                } else if progress.entries_total > 0 {
                    progress.entries_done as f32 / progress.entries_total as f32
                } else {
                    0.0
                };
                eprint!(
                    "\r  {:>3.0}%  {} / {}     ",
                    fraction * 100.0,
                    format_bytes(progress.bytes_done),
                    format_bytes(progress.bytes_total)
                );
                let _ = std::io::stderr().flush();
                line_open = true;
            }
            JobEvent::Extract(progress) => {
                if phase != "Extracting" {
                    if line_open {
                        eprintln!();
                    }
                    eprintln!("  Extracting…");
                    phase = "Extracting".into();
                }
                let fraction = if progress.bytes_total > 0 {
                    progress.bytes_done as f32 / progress.bytes_total as f32
                } else if progress.files_total > 0 {
                    progress.files_done as f32 / progress.files_total as f32
                } else {
                    0.0
                };
                eprint!(
                    "\r  {:>3.0}%  {} / {}  {}/{} files     ",
                    fraction * 100.0,
                    format_bytes(progress.bytes_done),
                    format_bytes(progress.bytes_total),
                    progress.files_done,
                    progress.files_total
                );
                let _ = std::io::stderr().flush();
                line_open = true;
            }
            JobEvent::Auth { event, .. } => {
                if line_open {
                    eprintln!();
                    line_open = false;
                }
                eprintln!("  {}", event.message());
                if event == AuthEvent::Completed {
                    phase.clear();
                }
            }
            JobEvent::Info(message) => {
                if line_open {
                    eprintln!();
                    line_open = false;
                }
                eprintln!("  note: {message}");
            }
            JobEvent::BackupFinished { .. } | JobEvent::UploadFinished { .. } => {
                if line_open {
                    eprintln!();
                    line_open = false;
                }
                phase.clear();
            }
        }
    }
    if line_open {
        eprintln!();
    }
}

fn format_time_ms(ms: i64) -> String {
    DateTime::<Local>::from(std::time::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn backup_summary(result: &BackupJobResult) -> Value {
    let outcome = result.outcome.as_ref().map(|outcome| {
        json!({
            "format": format!("{:?}", outcome.format),
            "total_files": outcome.total_files,
            "backed_up_files": outcome.backed_up_files,
            "total_directories": outcome.total_directories,
            "bytes_total": outcome.bytes_total,
            "bytes_processed": outcome.bytes_processed,
            "archive_bytes": outcome.archive_bytes,
            "duration_ms": outcome.duration.as_millis() as u64,
            "skipped": outcome.skipped.iter().map(|item| json!({
                "path": item.path.to_string_lossy(),
                "reason": item.reason,
            })).collect::<Vec<_>>(),
        })
    });
    json!({
        "run_id": result.run_id,
        "status": result.status.as_str(),
        "archive_path": result.archive_path,
        "error": result.error,
        "upload_error": result.upload_error,
        "hook_errors": result.hook_errors,
        "warnings": result.warnings,
        "transfers": result.transfers,
        "outcome": outcome,
    })
}

fn emit_backup_result(
    result: &BackupJobResult,
    json_mode: bool,
    quiet: bool,
    _scheduled: bool,
) -> CliResult<()> {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&backup_summary(result))?);
        return Ok(());
    }
    if result.status == RunStatus::Success {
        if !quiet {
            println!("Backup completed successfully.");
            for warning in &result.warnings {
                eprintln!("  warning: {warning}");
            }
            if let Some(outcome) = &result.outcome {
                println!("  Backup file: {}", outcome.archive_path.display());
                println!("  Size: {}", format_bytes(outcome.archive_bytes));
                println!(
                    "  Files: {} ({} read), {} folders",
                    outcome.total_files, outcome.backed_up_files, outcome.total_directories
                );
                println!(
                    "  Input read: {} in {}",
                    format_bytes(outcome.bytes_processed),
                    format_duration(outcome.duration)
                );
                for skipped in &outcome.skipped {
                    eprintln!("  skipped: {} ({})", skipped.path.display(), skipped.reason);
                }
            }
        }
        for transfer in &result.transfers {
            if transfer.status == RunStatus::Success {
                println!(
                    "  Upload: {} via {} ({} in {})",
                    transfer.remote_name,
                    transfer.connector_id,
                    format_bytes(transfer.bytes_sent),
                    format_duration(Duration::from_millis(transfer.duration_ms))
                );
                if let Some(url) = transfer.remote_url.as_deref() {
                    println!("  Remote: {url}");
                }
            }
        }
        if let Some(upload_error) = &result.upload_error {
            eprintln!("warning: backup succeeded, but upload failed: {upload_error}");
        }
    } else if result.status == RunStatus::Cancelled {
        eprintln!("Backup cancelled. Any previous archive was left unchanged.");
    } else {
        eprintln!(
            "Backup failed: {}",
            result.error.as_deref().unwrap_or("unknown error")
        );
    }
    Ok(())
}

fn cmd_status(service: &AppService, cli: &Cli) -> CliResult<u8> {
    let snapshot = service.snapshot(HistoryFilter::All, 20)?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&snapshot)?);
        return Ok(0);
    }
    println!("BackItUp status");
    println!("  Data directory: {}", snapshot.data_dir.display());
    println!("  Database:       {}", snapshot.db_path.display());
    println!("  Sources:        {}", snapshot.sources.len());
    println!("  Exclusions:     {}", snapshot.exclusions.len());
    let backup = &snapshot.config.backup;
    println!(
        "  Backup file:    {}",
        snapshot.config.backup_path().display()
    );
    println!("  RAM preload:    {}", preload_text(backup));
    println!("  History:        keep {} days", backup.keep_days);
    println!(
        "  Respect .gitignore: {}",
        if backup.respect_gitignore {
            "on"
        } else {
            "off"
        }
    );
    println!(
        "  Archive encryption: {} ({})",
        if backup.encrypt { "on" } else { "off" },
        if snapshot.archive_password_set {
            "password stored"
        } else {
            "no password stored"
        }
    );
    println!(
        "  Schedule:       {} ({:02}:{:02} preference; apply with `schedule apply`)",
        if snapshot.config.schedule.enabled {
            "on"
        } else {
            "off"
        },
        snapshot.config.schedule.time_minutes / 60,
        snapshot.config.schedule.time_minutes % 60
    );
    println!("  Connectors:");
    for view in &snapshot.connectors {
        let state = if !view.descriptor.available {
            "planned"
        } else if view.status.connected {
            "ready"
        } else if view.descriptor.available {
            "needs setup"
        } else {
            ""
        };
        println!(
            "    {:<16} {:<10} {}",
            view.descriptor.id, state, view.status.detail
        );
    }
    if let Some(last) = snapshot.backups.first() {
        println!(
            "  Last backup:    {} — {} ({} files, {})",
            format_time_ms(last.started_at),
            last.status,
            last.backed_up_files,
            format_bytes(last.archive_bytes)
        );
    } else {
        println!("  Last backup:    none yet");
    }
    Ok(0)
}

fn cmd_backup(service: &AppService, cli: &Cli, args: BackupArgs) -> CliResult<u8> {
    let mut config = service.load_config()?;
    // A separate file is not this plan's history, so it is not copied on.
    if args.output_dir.is_some() || args.name.is_some() {
        config.upload.auto_upload = false;
    }
    if let Some(dir) = args.output_dir {
        config.backup.save_location = std::path::absolute(dir)?;
    }
    if let Some(name) = args.name {
        config.backup.archive_name = name;
    }
    if args.preload {
        config.backup.allow_file_preload = true;
    }
    if args.no_preload {
        config.backup.allow_file_preload = false;
    }
    if let Some(gb) = args.preload_gb {
        config.backup.preload_cache_gb = gb;
    }
    if args.skip_errors {
        config.backup.skip_files_on_error = true;
    }
    if args.no_skip_errors {
        config.backup.skip_files_on_error = false;
    }
    if args.no_upload {
        config.upload.auto_upload = false;
    }
    config.validate()?;
    if args.adopt {
        service.adopt_backup_file()?;
    }
    let control = Arc::new(JobControl::new());
    install_job_cancel(Arc::clone(&control))?;
    let result = run_with_events(cli.quiet, |tx| {
        service.run_backup_with_config(&config, tx, Some(control))
    })?;
    emit_backup_result(&result, cli.json, cli.quiet, false)?;
    Ok(
        if result.status == RunStatus::Success && result.upload_error.is_none() {
            0
        } else {
            1
        },
    )
}

fn cmd_upload(service: &AppService, cli: &Cli, args: UploadArgs) -> CliResult<u8> {
    let cancel = CancelFlag::new();
    install_upload_cancel(cancel.clone())?;
    let connector = args.connector.clone();
    if args.replace {
        let chosen = connector
            .clone()
            .or_else(|| {
                service
                    .load_config()
                    .ok()?
                    .upload
                    .connector_ids
                    .first()
                    .cloned()
            })
            .ok_or_else(|| ServiceError::InvalidInput("pass --connector".into()))?;
        service.replace_copy(&chosen)?;
    }
    let result = run_with_events(cli.quiet, |tx| {
        service.run_upload_latest(connector.as_deref(), tx, cancel)
    })?;
    emit_upload_result(&result, cli.json, cli.quiet)?;
    Ok(if result.status == RunStatus::Success {
        0
    } else {
        1
    })
}

fn cmd_compress(service: &AppService, cli: &Cli, args: CompressArgs) -> CliResult<u8> {
    let config = service.load_config()?;
    let format = args.format.map_or(config.backup.format, Into::into);
    let compression = args
        .compression
        .map_or(config.backup.compression, Into::into);
    let encrypt = args.encrypt.unwrap_or(config.backup.encrypt);
    let output = std::path::absolute(with_archive_suffix(args.output, format, encrypt))?;
    let control = Arc::new(JobControl::new());
    install_job_cancel(Arc::clone(&control))?;
    let outcome = run_with_events(cli.quiet, |tx| {
        service.quick_archive(
            &args.paths,
            &output,
            format,
            compression,
            encrypt,
            tx,
            control,
        )
    })?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "archive": outcome.archive_path,
                "files": outcome.backed_up_files,
            }))?
        );
    } else if !cli.quiet {
        println!(
            "Compressed {} files into {}.",
            outcome.backed_up_files,
            outcome.archive_path.display()
        );
    }
    Ok(0)
}

fn cmd_shell(cli: &Cli, command: ShellCmd) -> CliResult<u8> {
    match command {
        ShellCmd::Install => {
            backitup_shell::install_shell_integration(&backitup_service::windowless_exe(
                std::env::current_exe()?,
            ))?;
        }
        ShellCmd::Uninstall => backitup_shell::uninstall_shell_integration()?,
        ShellCmd::Status => {}
    }
    let installed = backitup_shell::shell_integration_installed()?;
    if cli.json {
        println!("{}", json!({ "installed": installed }));
    } else if !cli.quiet {
        println!(
            "Explorer context menu: {}",
            if installed {
                "installed"
            } else {
                "not installed"
            }
        );
    }
    Ok(0)
}

fn emit_upload_result(result: &UploadJobResult, json_mode: bool, quiet: bool) -> CliResult<()> {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "transfer_id": result.transfer_id,
                "connector_id": result.connector_id,
                "status": result.status.as_str(),
                "error": result.error,
                "receipt": result.receipt,
                "hook_errors": result.hook_errors,
                "transfer": result.transfer,
            }))?
        );
        return Ok(());
    }
    if result.status == RunStatus::Success {
        if !quiet {
            println!("Upload completed successfully.");
            println!(
                "  Destination: {} ({})",
                result.connector_id, result.transfer.remote_name
            );
            println!(
                "  Sent: {} in {}",
                format_bytes(result.transfer.bytes_sent),
                format_duration(Duration::from_millis(result.transfer.duration_ms))
            );
            if let Some(message) = result
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.provider_message.as_deref())
            {
                println!("  {message}");
            }
            if let Some(url) = result.transfer.remote_url.as_deref() {
                println!("  Remote: {url}");
            }
            if let Some(sha) = result
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.sha256.as_deref())
            {
                println!("  SHA-256: {sha}");
            }
        }
    } else if result.status == RunStatus::Cancelled {
        eprintln!("Upload cancelled.");
    } else {
        eprintln!(
            "Upload failed: {}",
            result.error.as_deref().unwrap_or("unknown error")
        );
    }
    Ok(())
}

fn cmd_sources(service: &AppService, cli: &Cli, command: SourcesCmd) -> CliResult<u8> {
    match command {
        SourcesCmd::List => {
            let sources = service.snapshot(HistoryFilter::All, 0)?.sources;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&sources)?);
            } else if sources.is_empty() {
                println!("No sources configured. Add one with: backitup sources add <PATH>");
            } else {
                for (index, source) in sources.iter().enumerate() {
                    println!("{:>3}. {}", index + 1, source);
                }
            }
        }
        SourcesCmd::Add { paths } => {
            if paths.is_empty() {
                return Err(Box::new(ServiceError::InvalidInput(
                    "pass at least one path: backitup sources add <PATH>...".into(),
                )));
            }
            let mut added = Vec::new();
            for raw in paths {
                let (normalized, is_new) = service.add_source(&raw)?;
                if !cli.quiet {
                    println!(
                        "{}: {}",
                        if is_new { "Added" } else { "Already included" },
                        normalized
                    );
                }
                added.push(json!({"path": normalized, "added": is_new}));
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&added)?);
            }
        }
        SourcesCmd::Remove { path } => {
            let candidate =
                normalize_source_path(&path).unwrap_or_else(|_| path.trim().to_string());
            let removed = service.remove_source(&candidate)?;
            if !removed {
                return Err(Box::new(ServiceError::NotFound(format!(
                    "source not found: {candidate}"
                ))));
            }
            if cli.json {
                println!("{}", json!({"removed": removed, "path": candidate}));
            } else {
                println!("Removed: {candidate}");
            }
        }
        SourcesCmd::Clear { yes } => {
            if !yes {
                return Err(Box::new(ServiceError::InvalidInput(
                    "this removes every source; pass --yes to confirm".into(),
                )));
            }
            service.clear_sources()?;
            if cli.json {
                println!("{}", json!({"cleared": true}));
            } else {
                println!("All sources removed.");
            }
        }
    }
    Ok(0)
}

fn cmd_excludes(service: &AppService, cli: &Cli, command: ExcludesCmd) -> CliResult<u8> {
    match command {
        ExcludesCmd::List => {
            let exclusions = service.snapshot(HistoryFilter::All, 0)?.exclusions;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&exclusions)?);
            } else if exclusions.is_empty() {
                println!("No exclusions configured.");
            } else {
                for pattern in &exclusions {
                    println!("  {pattern}");
                }
            }
        }
        ExcludesCmd::Add { patterns } => {
            if patterns.is_empty() {
                return Err(Box::new(ServiceError::InvalidInput(
                    "pass at least one pattern, for example: backitup excludes add \"*.tmp\" node_modules".into(),
                )));
            }
            let mut results = Vec::new();
            for pattern in patterns {
                let is_new = service.add_exclusion(&pattern)?;
                if !cli.quiet {
                    println!(
                        "{}: {}",
                        if is_new { "Added" } else { "Already excluded" },
                        pattern.trim()
                    );
                }
                results.push(json!({"pattern": pattern.trim(), "added": is_new}));
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            }
        }
        ExcludesCmd::Remove { pattern } => {
            let removed = service.remove_exclusion(pattern.trim())?;
            if !removed {
                return Err(Box::new(ServiceError::NotFound(format!(
                    "exclusion not found: {}",
                    pattern.trim()
                ))));
            }
            if cli.json {
                println!("{}", json!({"removed": removed, "pattern": pattern.trim()}));
            } else {
                println!("Removed exclusion: {}", pattern.trim());
            }
        }
        ExcludesCmd::Clear { yes } => {
            if !yes {
                return Err(Box::new(ServiceError::InvalidInput(
                    "this removes every exclusion; pass --yes to confirm".into(),
                )));
            }
            service.clear_exclusions()?;
            if cli.json {
                println!("{}", json!({"cleared": true}));
            } else {
                println!("All exclusions removed.");
            }
        }
    }
    Ok(0)
}

fn read_password_line() -> CliResult<String> {
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line)?;
    if read == 0 {
        return Err(Box::new(ServiceError::InvalidInput(
            "no password was provided on standard input".into(),
        )));
    }
    let password = line.trim_end_matches(['\r', '\n']).to_string();
    if password.is_empty() {
        return Err(Box::new(ServiceError::InvalidInput(
            "password on standard input cannot be empty".into(),
        )));
    }
    Ok(password)
}

fn read_password_flag(flag: bool) -> CliResult<Option<String>> {
    if flag {
        Ok(Some(read_password_line()?))
    } else {
        Ok(None)
    }
}

fn parse_time(value: &str) -> CliResult<u16> {
    let trimmed = value.trim();
    let (hour, minute) = trimmed.split_once(':').ok_or_else(|| {
        Box::new(ServiceError::InvalidInput(format!(
            "invalid time \"{value}\"; expected HH:MM in 24-hour time"
        ))) as Box<dyn std::error::Error>
    })?;
    let hour: u16 = hour.parse().map_err(|_| {
        Box::new(ServiceError::InvalidInput(format!(
            "invalid hour in \"{value}\"; expected HH:MM"
        ))) as Box<dyn std::error::Error>
    })?;
    let minute: u16 = minute.parse().map_err(|_| {
        Box::new(ServiceError::InvalidInput(format!(
            "invalid minute in \"{value}\"; expected HH:MM"
        ))) as Box<dyn std::error::Error>
    })?;
    if hour >= 24 || minute >= 60 {
        return Err(Box::new(ServiceError::InvalidInput(format!(
            "time \"{value}\" is outside 00:00–23:59"
        ))));
    }
    Ok(hour * 60 + minute)
}

fn cmd_settings(service: &AppService, cli: &Cli, command: SettingsCmd) -> CliResult<u8> {
    match command {
        SettingsCmd::Show => {
            let config = service.load_config()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&config)?);
            } else {
                println!("{}", serde_json::to_string_pretty(&config)?);
            }
        }
        SettingsCmd::Reset { yes } => {
            if !yes {
                return Err(Box::new(ServiceError::InvalidInput(
                    "pass --yes to reset all settings".into(),
                )));
            }
            service.reset_settings()?;
            if !cli.quiet {
                println!("Settings reset to defaults.");
            }
        }
        SettingsCmd::Export { file } => {
            let config = service.load_config()?;
            let raw = serde_json::to_string_pretty(&config)?;
            if let Some(file) = file {
                fs::write(&file, format!("{raw}\n"))?;
                if !cli.quiet {
                    println!("Settings exported to {}", file.display());
                }
            } else {
                println!("{raw}");
            }
        }
        SettingsCmd::Import { file } => {
            let raw = fs::read_to_string(&file)?;
            let config: AppConfig = serde_json::from_str(&raw).map_err(|err| {
                Box::new(ServiceError::InvalidInput(format!(
                    "settings file is not valid BackItUp JSON: {err}"
                ))) as Box<dyn std::error::Error>
            })?;
            service.save_config(&config)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&config)?);
            } else {
                println!("Settings imported from {}.", file.display());
            }
            if config.schedule.enabled || config.schedule.time_minutes != 0 {
                eprintln!("note: schedule preference imported; run `backitup schedule apply` to update Windows Task Scheduler.");
            }
        }
        SettingsCmd::Set(args) => {
            let new_password = read_password_flag(args.archive_password_stdin)?;
            let clear_password = args.clear_archive_password;
            let mut config = service.load_config()?;
            let original_schedule = config.schedule.clone();
            if let Some(dir) = args.output_dir {
                config.backup.save_location = std::path::absolute(dir)?;
            }
            if let Some(name) = args.name {
                config.backup.archive_name = name;
            }
            if let Some(value) = args.skip_errors {
                config.backup.skip_files_on_error = value;
            }
            if let Some(value) = args.preload {
                config.backup.allow_file_preload = value;
            }
            if let Some(value) = args.preload_gb {
                config.backup.preload_cache_gb = value;
            }
            if let Some(value) = args.gitignore {
                config.backup.respect_gitignore = value;
            }
            if let Some(value) = args.keep_days {
                config.backup.keep_days = value;
            }
            if let Some(value) = args.encrypt {
                config.backup.encrypt = value;
            }
            if let Some(theme) = args.theme {
                config.general.theme = theme.into();
            }
            if let Some(material) = args.material {
                config.general.window_material = material.into();
            }
            if let Some(value) = args.close_after_archive {
                config.general.close_after_archive_task = value;
            }
            if let Some(value) = args.check_updates {
                config.general.check_updates = value;
            }
            if let Some(value) = &args.update_repo {
                let value = value.trim();
                if !value.is_empty() && !maintenance::valid_repo(value) {
                    return Err(Box::new(ServiceError::InvalidInput(
                        "--update-repo must look like owner/name".into(),
                    )));
                }
                config.general.update_repo = value.to_string();
            }
            if let Some(value) = args.notifications {
                config.general.allow_notifications = value;
            }
            if let Some(value) = args.auto_upload {
                config.upload.auto_upload = value;
            }
            if !args.upload_connector.is_empty() {
                config.upload.connector_ids = args
                    .upload_connector
                    .iter()
                    .map(|id| id.trim().to_string())
                    .collect();
            }
            if args.clear_upload_connector {
                config.upload.connector_ids.clear();
            }
            if let Some(value) = args.backup_time {
                config.schedule.time_minutes = parse_time(&value)?;
            }
            if let Some(value) = args.auto_backup {
                config.schedule.enabled = value;
            }
            apply_hook(
                &mut config.backup.on_success,
                args.backup_success_hook,
                args.backup_success_args,
            );
            apply_hook(
                &mut config.backup.on_failure,
                args.backup_failure_hook,
                args.backup_failure_args,
            );
            apply_hook(
                &mut config.upload.on_success,
                args.upload_success_hook,
                args.upload_success_args,
            );
            apply_hook(
                &mut config.upload.on_failure,
                args.upload_failure_hook,
                args.upload_failure_args,
            );
            service.save_config(&config)?;
            let password_changed = if let Some(password) = new_password {
                service.set_archive_password(&password)?;
                true
            } else if clear_password {
                service.clear_archive_password()?;
                true
            } else {
                false
            };
            let password_set = service.has_archive_password()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&config)?);
            } else {
                println!("Settings saved.");
                println!("  Backup file: {}", config.backup_path().display());
                println!("  RAM preload: {}", preload_text(&config.backup));
                println!("  History: keep {} days", config.backup.keep_days);
                println!(
                    "  Respect .gitignore: {}",
                    if config.backup.respect_gitignore {
                        "on"
                    } else {
                        "off"
                    }
                );
                println!(
                    "  Archive encryption: {} ({})",
                    if config.backup.encrypt { "on" } else { "off" },
                    if password_set {
                        "password stored in Windows Credential Manager"
                    } else {
                        "no password stored"
                    }
                );
                println!(
                    "  Schedule preference: {} at {:02}:{:02}",
                    if config.schedule.enabled { "on" } else { "off" },
                    config.schedule.time_minutes / 60,
                    config.schedule.time_minutes % 60
                );
            }
            if password_changed && !cli.quiet {
                println!(
                    "Archive password {}.",
                    if password_set {
                        "stored in Windows Credential Manager"
                    } else {
                        "cleared"
                    }
                );
            }
            if config.backup.encrypt && !password_set && !cli.quiet {
                eprintln!("note: archive encryption is on but no password is available. Set one with `backitup settings set --archive-password-stdin` or BACKITUP_ARCHIVE_PASSWORD.");
            }
            if config.schedule != original_schedule && !cli.quiet {
                eprintln!("note: Windows Task Scheduler was not changed. Run `backitup schedule apply` to apply the schedule.");
            }
        }
    }
    Ok(0)
}

fn apply_hook(hook: &mut HookConfig, program: Option<String>, args: Option<String>) {
    if let Some(program) = program {
        hook.program = program.trim().to_string();
    }
    if let Some(args) = args {
        hook.args = args.trim().to_string();
    }
}

fn cmd_connectors(service: &AppService, cli: &Cli, command: ConnectorsCmd) -> CliResult<u8> {
    match command {
        ConnectorsCmd::List => {
            let snapshot = service.snapshot(HistoryFilter::All, 0)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&snapshot.connectors)?);
            } else {
                println!(
                    "{:<16} {:<20} {:<10} {:<7} {:<8} {}",
                    "ID", "NAME", "STATUS", "ACTIVE", "AUTH", "DETAIL"
                );
                for view in &snapshot.connectors {
                    let state = if !view.descriptor.available {
                        "planned"
                    } else if view.status.connected {
                        "ready"
                    } else if view.status.configured {
                        "auth needed"
                    } else {
                        "needs setup"
                    };
                    let active = view
                        .record
                        .as_ref()
                        .map(|record| record.enabled)
                        .unwrap_or(false);
                    println!(
                        "{:<16} {:<20} {:<10} {:<7} {:<8} {}",
                        view.descriptor.id,
                        view.descriptor.name,
                        state,
                        if active { "yes" } else { "no" },
                        if view.descriptor.interactive_auth {
                            "browser"
                        } else {
                            "none"
                        },
                        view.status.detail
                    );
                }
            }
        }
        ConnectorsCmd::Show { id } => {
            let snapshot = service.snapshot(HistoryFilter::All, 0)?;
            let view = snapshot
                .connectors
                .into_iter()
                .find(|view| view.descriptor.id == id)
                .ok_or_else(|| {
                    Box::new(ServiceError::NotFound(format!("unknown connector: {id}")))
                        as Box<dyn std::error::Error>
                })?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                println!("{} ({})", view.descriptor.name, view.descriptor.id);
                println!("  {}", view.descriptor.tagline);
                println!("  {}", view.descriptor.description);
                println!("  Available: {}", view.descriptor.available);
                println!("  Configured: {}", view.status.configured);
                println!("  Ready: {}", view.status.connected);
                println!("  Detail: {}", view.status.detail);
                if let Some(record) = &view.record {
                    println!("  Active: {}", record.enabled);
                    println!(
                        "  Settings: {}",
                        serde_json::to_string_pretty(&record.settings)?
                    );
                }
            }
        }
        ConnectorsCmd::Connect(args) => {
            let id = args.id.clone();
            let snapshot = service.snapshot(HistoryFilter::All, 0)?;
            let view = snapshot
                .connectors
                .iter()
                .find(|view| view.descriptor.id == id)
                .ok_or_else(|| {
                    Box::new(ServiceError::NotFound(format!("unknown connector: {id}")))
                        as Box<dyn std::error::Error>
                })?;
            if !view.descriptor.available {
                return Err(Box::new(ServiceError::Config(format!(
                    "{} is a planned connector and is not available yet",
                    view.descriptor.name
                ))));
            }
            let mut settings = view
                .record
                .as_ref()
                .map(|record| record.settings.clone())
                .unwrap_or_else(|| json!({}));
            if !settings.is_object() {
                settings = json!({});
            }
            if let Some(raw) = &args.settings_json {
                let custom: Value = serde_json::from_str(raw).map_err(|err| {
                    Box::new(ServiceError::InvalidInput(format!(
                        "--settings-json is not valid JSON: {err}"
                    ))) as Box<dyn std::error::Error>
                })?;
                let object = custom.as_object().ok_or_else(|| {
                    Box::new(ServiceError::InvalidInput(
                        "--settings-json must be a JSON object".into(),
                    )) as Box<dyn std::error::Error>
                })?;
                for (key, value) in object {
                    settings[key] = value.clone();
                }
            }
            if let Some(dir) = &args.dir {
                settings["destination_dir"] =
                    json!(std::path::absolute(dir)?.to_string_lossy().to_string());
                if args.verify {
                    settings["verify_copy"] = json!(true);
                } else if args.no_verify {
                    settings["verify_copy"] = json!(false);
                } else if settings.get("verify_copy").is_none() {
                    settings["verify_copy"] = json!(false);
                }
            } else if args.verify || args.no_verify {
                settings["verify_copy"] = json!(args.verify);
            }

            let mut imported_id = None;
            let mut imported_secret = None;
            if let Some(file) = &args.credentials_file {
                let raw = fs::read_to_string(file)?;
                let parsed: Value = serde_json::from_str(&raw).map_err(|err| {
                    Box::new(ServiceError::InvalidInput(format!(
                        "OAuth client JSON is not valid: {err}"
                    ))) as Box<dyn std::error::Error>
                })?;
                let client = parsed
                    .get("installed")
                    .or_else(|| parsed.get("web"))
                    .unwrap_or(&parsed);
                imported_id = client
                    .get("client_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                imported_secret = client
                    .get("client_secret")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if imported_id.is_none() || imported_secret.is_none() {
                    return Err(Box::new(ServiceError::InvalidInput(
                        "OAuth client JSON needs client_id and client_secret (the 'installed' desktop client object)"
                            .into(),
                    )));
                }
            }
            if let Some(id_value) = args.client_id.or(imported_id) {
                settings["client_id"] = json!(id_value);
            }
            if let Some(folder) = args.folder_id {
                settings["folder_id"] = json!(folder);
            }
            let mut secret = args
                .client_secret
                .or(imported_secret)
                .or_else(|| std::env::var("BACKITUP_GOOGLE_CLIENT_SECRET").ok());
            if args.client_secret_stdin {
                let mut line = String::new();
                let mut stdin = std::io::stdin().lock();
                stdin.read_line(&mut line)?;
                secret = Some(line.trim_end_matches(['\r', '\n']).to_string());
            }
            if let Some(secret) = secret.filter(|value| !value.trim().is_empty()) {
                settings["client_secret"] = json!(secret.trim());
            }
            let connector_for_error = view.descriptor.name;
            let record = run_with_events(cli.quiet, |tx| {
                service.connect_connector(&id, &settings, tx)
            })
            .map_err(|err| {
                Box::new(ServiceError::Config(format!(
                    "Could not configure {connector_for_error}: {err}"
                ))) as Box<dyn std::error::Error>
            })?;
            let status = service
                .snapshot(HistoryFilter::All, 0)?
                .connectors
                .into_iter()
                .find(|view| view.descriptor.id == id)
                .map(|view| view.status)
                .unwrap_or_default();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                println!("{} is configured.", connector_for_error);
                if !status.detail.is_empty() {
                    println!("  {}", status.detail);
                }
                if status.connected {
                    println!("  Ready for uploads.");
                }
            }
        }
        ConnectorsCmd::Enable { id } => {
            let record = service.set_connector_enabled(&id, true)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                println!("{} is active for uploads.", record.id);
            }
        }
        ConnectorsCmd::Disable { id } => {
            let record = service.set_connector_enabled(&id, false)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                println!("{} is no longer active.", record.id);
            }
        }
        ConnectorsCmd::Test { id } => {
            let message = service.test_connector(&id)?;
            if cli.json {
                println!(
                    "{}",
                    json!({"connector": id, "ok": true, "message": message})
                );
            } else {
                println!("{message}");
            }
        }
        ConnectorsCmd::Disconnect { id } => {
            service.disconnect_connector(&id)?;
            if cli.json {
                println!("{}", json!({"connector": id, "disconnected": true}));
            } else {
                println!("{} credentials removed.", id);
            }
        }
    }
    Ok(0)
}

fn cmd_history(service: &AppService, cli: &Cli, args: HistoryArgs) -> CliResult<u8> {
    if args.clear {
        if !args.yes {
            return Err(Box::new(ServiceError::InvalidInput(
                "this clears backup and upload history; pass --yes to confirm".into(),
            )));
        }
        service.clear_history()?;
        if cli.json {
            println!("{}", json!({"cleared": true}));
        } else {
            println!("Backup and upload history cleared.");
        }
        return Ok(0);
    }
    let history = service.list_backups(args.limit, args.filter.into())?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&history)?);
        return Ok(0);
    }
    if history.is_empty() {
        println!("No backup history yet.");
        return Ok(0);
    }
    println!(
        "{:<4} {:<19} {:<10} {:>13} {:>12} {:<10} {}",
        "ID", "STARTED", "STATUS", "FILES", "ARCHIVE", "DURATION", "DETAIL"
    );
    for run in &history {
        let detail = match run.status {
            // A run that found nothing to add records no size.
            RunStatus::Success if run.archive_bytes == 0 => "No changes".into(),
            RunStatus::Success if run.skipped_files_count > 0 => {
                format!("{} skipped", run.skipped_files_count)
            }
            RunStatus::Success => run.archive_path.clone().unwrap_or_default(),
            _ => run.error.clone().unwrap_or_default(),
        };
        println!(
            "{:<4} {:<19} {:<10} {:>13} {:>12} {:<10} {}",
            run.id,
            format_time_ms(run.started_at),
            run.status.as_str(),
            format!("{}/{}", run.backed_up_files, run.total_files),
            format_bytes(run.archive_bytes),
            format_duration(Duration::from_millis(run.duration_ms)),
            detail
        );
    }
    Ok(0)
}

fn cmd_transfers(service: &AppService, cli: &Cli, args: TransfersArgs) -> CliResult<u8> {
    let transfers = service.list_transfers(args.limit, args.filter.into())?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&transfers)?);
        return Ok(0);
    }
    if transfers.is_empty() {
        println!("No upload history yet.");
        return Ok(0);
    }
    println!(
        "{:<4} {:<19} {:<14} {:<10} {:>12} {:<10} {}",
        "ID", "STARTED", "CONNECTOR", "STATUS", "SENT", "DURATION", "DETAIL"
    );
    for transfer in &transfers {
        let detail = transfer.error.clone().unwrap_or_else(|| {
            transfer
                .remote_url
                .clone()
                .or_else(|| transfer.remote_id.clone())
                .unwrap_or_default()
        });
        println!(
            "{:<4} {:<19} {:<14} {:<10} {:>12} {:<10} {}",
            transfer.id,
            format_time_ms(transfer.started_at),
            transfer.connector_id,
            transfer.status.as_str(),
            format_bytes(transfer.bytes_sent),
            format_duration(Duration::from_millis(transfer.duration_ms)),
            detail
        );
    }
    Ok(0)
}

fn cmd_verify(
    service: &AppService,
    cli: &Cli,
    archive: &Path,
    password_stdin: bool,
) -> CliResult<u8> {
    let control = Arc::new(JobControl::new());
    install_job_cancel(Arc::clone(&control))?;
    let password = read_password_flag(password_stdin)?;
    if is_backup_file(archive) {
        let mut backup = service.open_backup(archive, password.as_deref())?;
        let report = backup.check(&control, &mut |_, _| {})?;
        let valid = report.damaged.is_empty();
        if cli.json {
            println!(
                "{}",
                json!({
                    "archive": archive,
                    "valid": valid,
                    "points": backup.points().len(),
                    "bytes_checked": report.bytes_checked,
                    "damaged": report.damaged.iter().map(|(point, files)| json!({
                        "time_ms": point.time_ms,
                        "files": files,
                    })).collect::<Vec<_>>(),
                })
            );
        } else if valid {
            println!(
                "Backup checked: {} dates, {} read, no damage.",
                backup.points().len(),
                format_bytes(report.bytes_checked)
            );
        } else {
            for (point, files) in &report.damaged {
                eprintln!(
                    "damaged: {} has {files} files that cannot be read",
                    format_time_ms(point.time_ms)
                );
            }
        }
        return Ok(u8::from(!valid));
    }
    let report = run_with_events(cli.quiet, |tx| {
        service.verify_archive_with_password(archive, password.as_deref(), tx, control)
    })?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "archive": archive,
                "valid": true,
                "format": report.info.format,
                "entries": report.info.entries,
                "files": report.info.files,
                "directories": report.info.directories,
                "uncompressed_bytes": report.info.total_uncompressed_bytes,
                "archive_bytes": report.info.archive_bytes,
                "bytes_checked": report.bytes_checked,
                "duration_ms": report.duration.as_millis() as u64,
                "warnings": report.warnings,
            }))?
        );
    } else {
        println!("Archive verified successfully.");
        println!("  Archive: {}", archive.display());
        println!(
            "  Format: {} · {} files, {} folders · {} uncompressed · {} archive",
            report.info.format,
            report.info.files,
            report.info.directories,
            format_bytes(report.info.total_uncompressed_bytes),
            format_bytes(report.info.archive_bytes)
        );
        println!(
            "  Checked {} of data in {}",
            format_bytes(report.bytes_checked),
            format_duration(report.duration)
        );
        for warning in &report.warnings {
            eprintln!("  warning: {warning}");
        }
    }
    Ok(0)
}

fn cmd_inspect(
    service: &AppService,
    cli: &Cli,
    archive: &Path,
    password_stdin: bool,
) -> CliResult<u8> {
    let password = read_password_flag(password_stdin)?;
    if is_backup_file(archive) {
        return print_points(service, cli, archive, password.as_deref());
    }
    let info = service.inspect_archive_with_password(archive, password.as_deref())?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "archive": archive,
                "format": info.format,
                "entries": info.entries,
                "files": info.files,
                "directories": info.directories,
                "uncompressed_bytes": info.total_uncompressed_bytes,
                "archive_bytes": info.archive_bytes,
            }))?
        );
    } else {
        println!("Archive: {}", archive.display());
        println!("  Format: {}", info.format);
        println!(
            "  Entries: {} ({} files, {} folders)",
            info.entries, info.files, info.directories
        );
        println!(
            "  Uncompressed: {}",
            format_bytes(info.total_uncompressed_bytes)
        );
        println!("  Archive size: {}", format_bytes(info.archive_bytes));
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn cmd_restore(
    service: &AppService,
    cli: &Cli,
    archive: &Path,
    destination: &Path,
    overwrite: bool,
    date: Option<&str>,
    paths: Vec<String>,
    password_stdin: bool,
) -> CliResult<u8> {
    let control = Arc::new(JobControl::new());
    install_job_cancel(Arc::clone(&control))?;
    let password = read_password_flag(password_stdin)?;
    if is_backup_file(archive) {
        let mut backup = service.open_backup(archive, password.as_deref())?;
        let point = point_on(backup.points(), date)?;
        let report = backup.restore(
            &RestoreOptions {
                point,
                paths,
                to: Restore::Folder(std::path::absolute(destination)?),
                overwrite,
            },
            &control,
            &mut |_| {},
        )?;
        if cli.json {
            println!(
                "{}",
                json!({
                    "restored": report.restored,
                    "bytes": report.bytes,
                    "skipped_existing": report.kept_existing,
                    "renamed": report.renamed,
                    "failed": report.failed,
                })
            );
        } else {
            println!(
                "Restored {} {} ({}) to {}",
                report.restored,
                if report.restored == 1 {
                    "file"
                } else {
                    "files"
                },
                format_bytes(report.bytes),
                destination.display()
            );
            if report.kept_existing > 0 {
                println!(
                    "  Preserved {} existing files (use --overwrite to replace them)",
                    report.kept_existing
                );
            }
            for name in &report.renamed {
                println!("  renamed, as its name differs only in case: {name}");
            }
            for (name, reason) in &report.failed {
                eprintln!("  not restored: {name} ({reason})");
            }
        }
        return Ok(u8::from(!report.failed.is_empty()));
    }
    if date.is_some() || !paths.is_empty() {
        return Err(Box::new(ServiceError::InvalidInput(
            "--date and --path are for .bku backups".into(),
        )));
    }
    let outcome = run_with_events(cli.quiet, |tx| {
        service.extract_archive_with_password(
            archive,
            destination,
            overwrite,
            password.as_deref(),
            tx,
            control,
        )
    })?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "archive": archive,
                "destination": outcome.destination,
                "files_extracted": outcome.files_extracted,
                "directories_created": outcome.directories_created,
                "bytes_extracted": outcome.bytes_extracted,
                "skipped_existing": outcome.skipped_existing,
                "duration_ms": outcome.duration.as_millis() as u64,
            }))?
        );
    } else {
        println!("Restore completed.");
        println!("  Destination: {}", outcome.destination.display());
        println!(
            "  Extracted {} files ({}) and created {} folders",
            outcome.files_extracted,
            format_bytes(outcome.bytes_extracted),
            outcome.directories_created
        );
        if outcome.skipped_existing > 0 {
            println!(
                "  Preserved {} existing files (use --overwrite to replace them)",
                outcome.skipped_existing
            );
        }
        println!("  Time: {}", format_duration(outcome.duration));
    }
    Ok(0)
}

fn preload_text(backup: &backitup_core::BackupConfig) -> String {
    match (backup.allow_file_preload, backup.preload_cache_gb) {
        (false, _) => "off".into(),
        (true, gb) if gb <= 0.0 => "on, a quarter of installed memory".into(),
        (true, gb) => format!("on, up to {gb} GB"),
    }
}

fn is_backup_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("bku"))
}

/// The latest restore point up to the given date, or the latest of all.
fn point_on(points: &[Point], date: Option<&str>) -> CliResult<u64> {
    let limit = match date.map(str::trim) {
        Some(text) => {
            let parsed = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
                // A day alone means anything up to its end.
                .map(|time| time + chrono::Duration::seconds(59))
                .or_else(|_| {
                    NaiveDate::parse_from_str(text, "%Y-%m-%d")
                        .map(|day| day.and_hms_opt(23, 59, 59).unwrap_or_default())
                })
                .map_err(|_| {
                    ServiceError::InvalidInput(
                        "--date must look like 2026-12-31 or \"2026-12-31 18:00\"".into(),
                    )
                })?;
            parsed
                .and_local_timezone(Local)
                .latest()
                .map_or(i64::MAX, |time| time.timestamp_millis() + 999)
        }
        None => i64::MAX,
    };
    points
        .iter()
        .rev()
        .find(|point| point.time_ms <= limit)
        .map(|point| point.id)
        .ok_or_else(|| {
            Box::new(ServiceError::NotFound(
                "the backup has nothing from that date or earlier".into(),
            )) as Box<dyn std::error::Error>
        })
}

fn print_points(
    service: &AppService,
    cli: &Cli,
    file: &Path,
    password: Option<&str>,
) -> CliResult<u8> {
    let backup = service.open_backup(file, password)?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(backup.points())?);
        return Ok(0);
    }
    println!("{:<19} {:>9} {:>12}", "DATE", "FILES", "SIZE");
    for point in backup.points() {
        println!(
            "{:<19} {:>9} {:>12}",
            format_time_ms(point.time_ms),
            point.files,
            format_bytes(point.bytes)
        );
    }
    Ok(0)
}

fn cmd_schedule(service: &AppService, cli: &Cli, command: ScheduleCmd) -> CliResult<u8> {
    match command {
        ScheduleCmd::Show => {
            let stored = service.load_config()?.schedule;
            let query = backitup_service::schedule_query(service.current_plan()?)?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "stored": {
                            "enabled": stored.enabled,
                            "time_minutes": stored.time_minutes,
                            "time": format!("{:02}:{:02}", stored.time_minutes / 60, stored.time_minutes % 60),
                            "times": stored.times_text(),
                        },
                        "windows_task": query,
                    }))?
                );
            } else {
                println!(
                    "Stored preference: {} at {}",
                    if stored.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    stored.times_text()
                );
                println!("{query}");
            }
        }
        ScheduleCmd::Apply { time, exe, disable } => {
            let config = service.load_config()?;
            let times = match time {
                Some(value) => value
                    .split(',')
                    .map(|part| parse_time(part.trim()))
                    .collect::<CliResult<Vec<_>>>()?,
                None => config.schedule.times(),
            };
            let executable = match exe {
                Some(path) => std::path::absolute(path)?,
                None => backitup_service::windowless_exe(std::env::current_exe()?),
            };
            let message = service.configure_schedule(!disable, &times, &executable)?;
            // Turning it off without naming a plan, as the uninstaller does,
            // turns every plan's task off.
            if disable && cli.plan.is_none() {
                for plan in service.plans()? {
                    let theirs = service.for_plan(plan.id)?;
                    let schedule = theirs.load_config()?.schedule;
                    if schedule.enabled {
                        theirs.configure_schedule(false, &schedule.times(), &executable)?;
                    }
                }
            }
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "enabled": !disable,
                        "time": times
                            .iter()
                            .map(|time| format!("{:02}:{:02}", time / 60, time % 60))
                            .collect::<Vec<_>>()
                            .join(", "),
                        "executable": executable,
                        "message": message,
                    }))?
                );
            } else {
                println!("{message}");
            }
        }
    }
    Ok(0)
}
