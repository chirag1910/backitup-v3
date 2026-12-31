//! Shared application service used by the CLI and desktop UI.
//!
//! Keeping job orchestration here means both front ends get identical
//! validation, SQLite history, connector dispatch, hooks and auto-upload.

mod archive_io;
pub mod error;
pub mod maintenance;
mod run_lock;
pub mod schedule;

pub use archive_io::is_encrypted_archive;

/// Append the archive extension for `format` (plus `.age` when encrypted)
/// unless the path already ends with it.
pub fn with_archive_suffix(
    path: std::path::PathBuf,
    format: backitup_core::ArchiveFormat,
    encrypt: bool,
) -> std::path::PathBuf {
    let base = format.extension();
    let expected = if encrypt {
        format!("{base}.age")
    } else {
        base.to_string()
    };
    let lower = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower.ends_with(&format!(".{expected}")) {
        return path;
    }
    let suffix = if encrypt && lower.ends_with(&format!(".{base}")) {
        "age"
    } else {
        &expected
    };
    let mut text = path.into_os_string();
    text.push(".");
    text.push(suffix);
    text.into()
}
pub use backitup_engine::{preview_exclusion, tidy_exclusion, ExclusionPreview};
pub use backitup_engine::{SizeFolder, SizeItem, SizeReport};
pub use backitup_store::Plan;
pub use error::{Result, ServiceError};

/// The plan that was there before there could be several. A scheduled task
/// that names no plan means this one.
pub const FIRST_PLAN: i64 = 1;

const BACKUP_REQUEST: &str = "backup-request";

/// Ask the app that is already open to run a plan's scheduled backup. Each plan
/// has a file of its own, so two asking at once can't lose one.
pub fn request_backup(data_dir: &Path, plan: i64) -> std::io::Result<()> {
    std::fs::write(data_dir.join(format!("{BACKUP_REQUEST}-{plan}")), b"")
}

/// Whether a plan is still waiting to be picked up.
pub fn backup_requested(data_dir: &Path) -> bool {
    !requests(data_dir).is_empty()
}

/// The plans asked for since the last look.
pub fn take_backup_requests(data_dir: &Path) -> Vec<i64> {
    let mut plans: Vec<i64> = requests(data_dir)
        .into_iter()
        .filter(|(file, _)| std::fs::remove_file(file).is_ok())
        .map(|(_, plan)| plan)
        .collect();
    plans.sort_unstable();
    plans.dedup();
    plans
}

fn requests(data_dir: &Path) -> Vec<(PathBuf, i64)> {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let rest = name.to_str()?.strip_prefix(BACKUP_REQUEST)?;
            // The name with no number is how older versions asked.
            let plan = match rest {
                "" => FIRST_PLAN,
                _ => rest.strip_prefix('-')?.parse().ok()?,
            };
            Some((entry.path(), plan))
        })
        .collect()
}
/// Part of the history, for a list that is shown a page at a time.
#[derive(Clone, Debug, Default)]
pub struct HistoryPage {
    /// Counted from zero.
    pub page: usize,
    pub pages: usize,
    pub backups: Vec<BackupRun>,
    pub transfers: Vec<TransferRecord>,
}

pub use schedule::{apply_schedule, repair_schedule, schedule_query, task_name, TASK_NAME};

use backitup_connectors::{
    AuthEvent, CancelFlag, ConnectorError, ConnectorRegistry, ConnectorStatus, KeyringVault,
    MemoryVault, SecretVault, TransferProgress, UploadReceipt, UploadRequest,
};
use backitup_core::{
    AppConfig, DiskFullPolicy, HookConfig, TimestampMs, DATABASE_FILE, DEFAULT_ARCHIVE_NAME,
};
use backitup_engine::{
    extract_archive as engine_extract, inspect_archive as engine_inspect,
    run_backup as engine_run_backup, verify_archive as engine_verify, ArchiveInfo, BackupOutcome,
    BackupPhase, BackupPlan, BackupProgress, EngineError, ExtractOutcome, ExtractProgress,
    JobControl, PreloadConfig, VerifyProgress, VerifyReport,
};
use backitup_store::{
    BackupRun, ConnectorRecord, FinishBackup, FinishTransfer, Freed, HistoryFilter, RunStatus,
    SkippedPath, Store, TransferRecord,
};
use chrono::{DateTime, Local};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Windows Credential Manager key under the `BackItUp` service for the
/// optional password used to encrypt newly produced archives.
pub const ARCHIVE_PASSWORD_KEY: &str = "archive-password";
/// Optional process-environment override for the archive password. Useful for
/// unattended runs that should not persist the password in Credential Manager.
pub const ARCHIVE_PASSWORD_ENV: &str = "BACKITUP_ARCHIVE_PASSWORD";

#[derive(Clone, Debug)]
pub enum JobEvent {
    Backup(BackupProgress),
    Auth {
        connector_id: String,
        event: AuthEvent,
    },
    Upload {
        connector_id: String,
        progress: TransferProgress,
    },
    BackupFinished {
        run_id: i64,
        status: RunStatus,
        archive_path: Option<PathBuf>,
        error: Option<String>,
        preload_hit_files: u64,
        preload_hit_bytes: u64,
        preloaded_files: u64,
    },
    UploadFinished {
        transfer_id: i64,
        connector_id: String,
        status: RunStatus,
        error: Option<String>,
        provider_message: Option<String>,
    },
    Verify(VerifyProgress),
    Extract(ExtractProgress),
    Info(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct ConnectorView {
    pub descriptor: backitup_connectors::ConnectorDescriptor,
    pub record: Option<ConnectorRecord>,
    pub status: ConnectorStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppSnapshot {
    pub plans: Vec<Plan>,
    /// The plan that `config`, `sources` and `exclusions` belong to.
    pub plan: i64,
    /// That plan's newest run, and its newest one that worked.
    pub latest: Option<BackupRun>,
    pub latest_success: Option<BackupRun>,
    pub config: AppConfig,
    pub sources: Vec<String>,
    pub exclusions: Vec<String>,
    pub connectors: Vec<ConnectorView>,
    pub backups: Vec<BackupRun>,
    pub transfers: Vec<TransferRecord>,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    /// Whether an archive-encryption password is currently stored in the
    /// secret vault. The password itself never appears in a snapshot.
    pub archive_password_set: bool,
}

#[derive(Clone, Debug)]
pub struct BackupJobResult {
    pub run_id: i64,
    pub status: RunStatus,
    pub archive_path: Option<PathBuf>,
    pub error: Option<String>,
    /// One per destination that was tried.
    pub transfers: Vec<TransferRecord>,
    pub upload_error: Option<String>,
    pub hook_errors: Vec<String>,
    /// Non-fatal issues such as failure to delete an expired snapshot. The
    /// backup itself still succeeded when `status` is success.
    pub warnings: Vec<String>,
    pub outcome: Option<BackupOutcome>,
}

#[derive(Clone, Debug)]
pub struct UploadJobResult {
    pub transfer_id: i64,
    pub connector_id: String,
    pub status: RunStatus,
    pub error: Option<String>,
    pub receipt: Option<UploadReceipt>,
    pub hook_errors: Vec<String>,
    pub transfer: TransferRecord,
}

/// Thread-safe, cloneable event sender that can be captured by connector
/// progress callbacks (which must be `Send + Sync + 'static`).
#[derive(Clone)]
struct EventSink {
    tx: Arc<Mutex<Sender<JobEvent>>>,
}

impl EventSink {
    fn new(tx: &Sender<JobEvent>) -> Self {
        Self {
            tx: Arc::new(Mutex::new(tx.clone())),
        }
    }

    fn send(&self, event: JobEvent) {
        if let Ok(sender) = self.tx.lock() {
            let _ = sender.send(event);
        }
    }
}

#[derive(Clone)]
pub struct AppService {
    data_dir: PathBuf,
    db_path: PathBuf,
    registry: Arc<ConnectorRegistry>,
    vault: Arc<dyn SecretVault>,
    /// The plan being worked on. `None` is the first one.
    plan: Option<i64>,
}

impl AppService {
    pub fn open_default() -> Result<Self> {
        Self::with_data_dir(default_data_dir())
    }

    /// Open a data directory using the production Windows Credential Manager
    /// vault and all built-in connectors.
    pub fn with_data_dir(data_dir: impl AsRef<Path>) -> Result<Self> {
        Self::with_vault(data_dir, Arc::new(KeyringVault))
    }

    pub fn with_vault(data_dir: impl AsRef<Path>, vault: Arc<dyn SecretVault>) -> Result<Self> {
        let registry = ConnectorRegistry::with_builtins(Arc::clone(&vault))
            .map_err(ServiceError::Connector)?;
        Self::with_registry_and_vault(data_dir, registry, vault)
    }

    /// Fully injectable constructor, useful for embedding and for tests that
    /// provide a mock connector or an in-memory secret vault.
    pub fn with_registry(data_dir: impl AsRef<Path>, registry: ConnectorRegistry) -> Result<Self> {
        Self::with_registry_and_vault(data_dir, registry, Arc::new(MemoryVault::new()))
    }

    /// Fully injectable constructor with a separate vault for both connector
    /// credentials and the optional archive-encryption password.
    pub fn with_registry_and_vault(
        data_dir: impl AsRef<Path>,
        registry: ConnectorRegistry,
        vault: Arc<dyn SecretVault>,
    ) -> Result<Self> {
        let raw_dir = data_dir.as_ref();
        if raw_dir.as_os_str().is_empty() {
            return Err(ServiceError::Config(
                "data directory cannot be empty".into(),
            ));
        }
        let absolute = if raw_dir.is_absolute() {
            raw_dir.to_path_buf()
        } else {
            std::env::current_dir()?.join(raw_dir)
        };
        std::fs::create_dir_all(&absolute)?;
        let db_path = absolute.join(DATABASE_FILE);
        let store = Store::open(&db_path)?;
        if let Some(_idle) = run_lock::idle(&absolute) {
            store.recover_interrupted_runs()?;
        }
        if store.get_meta("initialized")?.is_none() {
            let config = store.load_config()?;
            config.validate()?;
            store.save_config(&config)?;
            store.set_meta("initialized", &TimestampMs::now().0.to_string())?;
        }
        Ok(Self {
            data_dir: absolute,
            db_path,
            registry: Arc::new(registry),
            vault,
            plan: None,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn registry(&self) -> &ConnectorRegistry {
        &self.registry
    }

    fn store(&self) -> Result<Store> {
        let mut store = Store::open(&self.db_path)?;
        if let Some(plan) = self.plan {
            store.set_plan(plan)?;
        }
        Ok(store)
    }

    /// The same app, working on another plan.
    pub fn for_plan(&self, plan: i64) -> Result<Self> {
        self.store()?.set_plan(plan)?;
        Ok(Self {
            plan: Some(plan),
            ..self.clone()
        })
    }

    /// The plan this is working on.
    pub fn current_plan(&self) -> Result<i64> {
        Ok(self.store()?.plan())
    }

    pub fn plans(&self) -> Result<Vec<Plan>> {
        Ok(self.store()?.plans()?)
    }

    /// See [`Store::create_plan`].
    pub fn create_plan(&self, name: &str, copy_of: Option<i64>) -> Result<i64> {
        Ok(self.store()?.create_plan(name, copy_of)?)
    }

    pub fn rename_plan(&self, id: i64, name: &str) -> Result<()> {
        Ok(self.store()?.rename_plan(id, name)?)
    }

    pub fn delete_plan(&self, id: i64) -> Result<()> {
        // Not while a backup might still be using its lists.
        let Some(_idle) = run_lock::idle(&self.data_dir) else {
            return Err(ServiceError::Config(
                "wait for the running backup to finish".into(),
            ));
        };
        // Its task goes first, or Windows would keep asking for it.
        let theirs = self.for_plan(id)?;
        let schedule = theirs.load_config()?.schedule;
        if schedule.enabled && self.plans()?.len() > 1 {
            theirs.configure_schedule(false, &schedule.times(), Path::new("backitup.exe"))?;
        }
        Ok(self.store()?.delete_plan(id)?)
    }

    pub fn snapshot(&self, filter: HistoryFilter, limit: usize) -> Result<AppSnapshot> {
        let store = self.store()?;
        let config = store.load_config()?;
        let sources = store.list_sources()?;
        let exclusions = store.list_exclusions()?;
        let records = store.list_connectors()?;
        let mut connectors = Vec::new();
        for descriptor in self.registry.list() {
            let record = records
                .iter()
                .find(|record| record.id == descriptor.id)
                .cloned();
            let enabled = record.as_ref().map(|r| r.enabled).unwrap_or(false);
            let settings = record
                .as_ref()
                .map(|r| r.settings.clone())
                .unwrap_or_else(|| serde_json::json!({}));
            let mut status = match self.registry.get(descriptor.id) {
                Some(connector) => connector.status(&settings, enabled),
                None => ConnectorStatus {
                    configured: false,
                    connected: false,
                    detail: "Planned connector — not available yet.".into(),
                },
            };
            // A disconnected destination keeps its settings but takes no uploads.
            status.connected &= enabled;
            connectors.push(ConnectorView {
                descriptor,
                record,
                status,
            });
        }
        Ok(AppSnapshot {
            plans: store.plans()?,
            plan: store.plan(),
            latest: store.latest_backup(HistoryFilter::All)?,
            latest_success: store.latest_backup(HistoryFilter::Success)?,
            config,
            sources,
            exclusions,
            connectors,
            backups: store.list_backups(limit, filter)?,
            transfers: store.list_transfers_filtered(limit, filter)?,
            data_dir: self.data_dir.clone(),
            db_path: self.db_path.clone(),
            archive_password_set: self.has_archive_password()?,
        })
    }

    pub fn load_config(&self) -> Result<AppConfig> {
        Ok(self.store()?.load_config()?)
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        Ok(self.store()?.save_config(config)?)
    }

    pub fn has_archive_password(&self) -> Result<bool> {
        Ok(self
            .vault
            .get(ARCHIVE_PASSWORD_KEY)?
            .is_some_and(|value| !value.is_empty()))
    }

    /// Store (or replace) the password used for archive encryption. The
    /// password is written only to the secret vault, never to SQLite.
    pub fn set_archive_password(&self, password: &str) -> Result<()> {
        if password.is_empty() {
            return Err(ServiceError::InvalidInput(
                "archive password cannot be empty".into(),
            ));
        }
        self.vault.set(ARCHIVE_PASSWORD_KEY, password)?;
        Ok(())
    }

    pub fn clear_archive_password(&self) -> Result<()> {
        self.vault.delete(ARCHIVE_PASSWORD_KEY)?;
        Ok(())
    }

    /// Resolve a password for an archive operation. Explicit input wins, then
    /// `BACKITUP_ARCHIVE_PASSWORD`, then the stored vault entry.
    fn resolve_archive_password(&self, explicit: Option<&str>) -> Result<Option<String>> {
        if let Some(password) = explicit.filter(|value| !value.is_empty()) {
            return Ok(Some(password.to_string()));
        }
        if let Ok(password) = std::env::var(ARCHIVE_PASSWORD_ENV) {
            let password = password.trim_end_matches(['\r', '\n']);
            if !password.is_empty() {
                return Ok(Some(password.to_string()));
            }
        }
        Ok(self
            .vault
            .get(ARCHIVE_PASSWORD_KEY)?
            .filter(|value| !value.is_empty()))
    }

    /// Normalize and add a source, requiring it to exist.
    pub fn add_source(&self, raw: &str) -> Result<(String, bool)> {
        let normalized = normalize_source_path(raw)?;
        let added = self.store()?.add_source(&normalized)?;
        Ok((normalized, added))
    }

    pub fn remove_source(&self, path: &str) -> Result<bool> {
        Ok(self.store()?.remove_source(path)?)
    }

    pub fn clear_sources(&self) -> Result<()> {
        Ok(self.store()?.clear_sources()?)
    }

    pub fn add_exclusion(&self, raw: &str) -> Result<bool> {
        let pattern = tidy_exclusion(raw);
        if pattern.is_empty() {
            return Err(ServiceError::InvalidInput(
                "exclusion pattern cannot be empty".into(),
            ));
        }
        backitup_engine::check_exclusion(pattern)?;
        Ok(self.store()?.add_exclusion(pattern)?)
    }

    /// False when `old` is no longer listed.
    pub fn replace_exclusion(&self, old: &str, new: &str) -> Result<bool> {
        let pattern = tidy_exclusion(new);
        if pattern.is_empty() {
            return Err(ServiceError::InvalidInput(
                "exclusion pattern cannot be empty".into(),
            ));
        }
        backitup_engine::check_exclusion(pattern)?;
        Ok(self.store()?.replace_exclusion(old, pattern)?)
    }

    pub fn remove_exclusion(&self, pattern: &str) -> Result<bool> {
        Ok(self.store()?.remove_exclusion(pattern)?)
    }

    pub fn clear_exclusions(&self) -> Result<()> {
        Ok(self.store()?.clear_exclusions()?)
    }

    /// One page of history. A page past the end comes back as the last one.
    pub fn history_page(
        &self,
        filter: HistoryFilter,
        uploads: bool,
        page: usize,
        size: usize,
    ) -> Result<HistoryPage> {
        let store = self.store()?;
        let total = if uploads {
            store.count_transfers(filter)?
        } else {
            store.count_backups(filter)?
        };
        let pages = total.div_ceil(size.max(1)).max(1);
        let page = page.min(pages - 1);
        let skip = page * size;
        let (backups, transfers) = if uploads {
            (Vec::new(), store.list_transfers_from(skip, size, filter)?)
        } else {
            (store.list_backups_from(skip, size, filter)?, Vec::new())
        };
        Ok(HistoryPage {
            page,
            pages,
            backups,
            transfers,
        })
    }

    pub fn list_backups(&self, limit: usize, filter: HistoryFilter) -> Result<Vec<BackupRun>> {
        Ok(self.store()?.list_backups(limit, filter)?)
    }

    pub fn list_transfers(
        &self,
        limit: usize,
        filter: HistoryFilter,
    ) -> Result<Vec<TransferRecord>> {
        Ok(self.store()?.list_transfers_filtered(limit, filter)?)
    }

    pub fn clear_history(&self) -> Result<()> {
        Ok(self.store()?.clear_backup_history()?)
    }

    pub fn connect_connector(
        &self,
        id: &str,
        settings_with_transient_secret: &serde_json::Value,
        events: &Sender<JobEvent>,
    ) -> Result<ConnectorRecord> {
        let connector = self.registry.get(id).ok_or_else(|| {
            ServiceError::NotFound(format!(
                "connector \"{id}\" is unknown or not available yet"
            ))
        })?;
        let descriptor = connector.descriptor();
        if descriptor_is_folder(id) {
            let folder = settings_with_transient_secret
                .get("destination_dir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            reject_save_folder(&self.load_config()?, Path::new(folder.trim()))?;
        }
        let saved_settings = connector.connect(settings_with_transient_secret, &mut |event| {
            let _ = events.send(JobEvent::Auth {
                connector_id: descriptor.id.to_string(),
                event,
            });
        })?;
        let store = self.store()?;
        // Connecting again also switches a disconnected destination back on.
        store.save_connector(descriptor.id, descriptor.id, true, &saved_settings)?;
        store
            .get_connector(descriptor.id)?
            .ok_or_else(|| ServiceError::NotFound("saved connector disappeared".into()))
    }

    pub fn set_connector_enabled(&self, id: &str, enabled: bool) -> Result<ConnectorRecord> {
        if self.registry.get(id).is_none() {
            return Err(ServiceError::NotFound(format!(
                "connector \"{id}\" is unknown or not available yet"
            )));
        }
        let store = self.store()?;
        let existing = store.get_connector(id)?.ok_or_else(|| {
            ServiceError::Config(format!("Configure {id} before making it active."))
        })?;
        store.save_connector(id, &existing.kind, enabled, &existing.settings)?;
        store
            .get_connector(id)?
            .ok_or_else(|| ServiceError::NotFound("saved connector disappeared".into()))
    }

    pub fn test_connector(&self, id: &str) -> Result<String> {
        let connector = self.registry.get(id).ok_or_else(|| {
            ServiceError::NotFound(format!(
                "connector \"{id}\" is unknown or not available yet"
            ))
        })?;
        let record = self
            .store()?
            .get_connector(id)?
            .ok_or_else(|| ServiceError::Config(format!("Configure {id} before testing it.")))?;
        Ok(connector.test(&record.settings)?)
    }

    pub fn disconnect_connector(&self, id: &str) -> Result<()> {
        let connector = self.registry.get(id).ok_or_else(|| {
            ServiceError::NotFound(format!(
                "connector \"{id}\" is unknown or not available yet"
            ))
        })?;
        let store = self.store()?;
        let record = store.get_connector(id)?;
        let settings = record
            .as_ref()
            .map(|r| r.settings.clone())
            .unwrap_or_else(|| serde_json::json!({}));
        connector.disconnect(&settings)?;
        if let Some(record) = record {
            store.save_connector(id, &record.kind, false, &record.settings)?;
        }
        Ok(())
    }

    /// Run a configured backup, persist its history, invoke hooks and perform
    /// auto-upload when enabled. Engine failures are recorded as history and
    /// returned in the result rather than as an `Err`.
    pub fn run_backup(
        &self,
        events: &Sender<JobEvent>,
        control: Option<Arc<JobControl>>,
    ) -> Result<BackupJobResult> {
        let config = self.load_config()?;
        self.run_backup_with_config(&config, events, control)
    }

    /// How big the next backup would be, folder by folder. Nothing is written.
    pub fn measure_sources(
        &self,
        respect_gitignore: bool,
        control: &JobControl,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<SizeReport> {
        let config = self.load_config()?;
        let store = self.store()?;
        let plan = BackupPlan {
            sources: store
                .list_sources()?
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            exclusions: store.list_exclusions()?,
            output_path: next_snapshot_path(&config, &Local::now()),
            format: config.backup.format,
            compression: config.backup.compression,
            skip_files_on_error: true,
            respect_gitignore,
            preload: None,
        };
        Ok(backitup_engine::measure(&plan, control, on_progress)?)
    }

    /// Run a backup using an explicit configuration, for CLI one-off overrides.
    /// Sources and exclusions still come from SQLite and the supplied config is
    /// not persisted.
    pub fn run_backup_with_config(
        &self,
        config: &AppConfig,
        events: &Sender<JobEvent>,
        control: Option<Arc<JobControl>>,
    ) -> Result<BackupJobResult> {
        let _running = run_lock::running(&self.data_dir);
        let control = control.unwrap_or_else(|| Arc::new(JobControl::new()));
        // Held to the end, so the next backup can't write over one still being
        // written or copied. A cancelled wait is recorded as a cancelled run.
        let _turn = run_lock::turn(
            &self.data_dir,
            || control.is_cancelled(),
            || {
                let _ = events.send(JobEvent::Info(
                    "Waiting for another backup to finish.".into(),
                ));
            },
        );
        config.validate()?;
        let store = self.store()?;
        let sources = store.list_sources()?;
        if sources.is_empty() {
            return Err(ServiceError::NoSources);
        }
        let exclusions = store.list_exclusions()?;
        let encryption_password = if config.backup.encrypt {
            Some(self.resolve_archive_password(None)?.ok_or_else(|| {
                ServiceError::Config(
                    "Archive encryption is enabled but no archive password is available. Store one with `backitup settings set --archive-password-stdin` or set BACKITUP_ARCHIVE_PASSWORD."
                        .into(),
                )
            })?)
        } else {
            None
        };
        let archive_path = next_snapshot_path(config, &Local::now());
        let snapshot_candidates = if config.backup.on_disk_full == DiskFullPolicy::DeleteOldest {
            spare_for_room(&store, config, &archive_path)?
        } else {
            Vec::new()
        };
        let run_id = store.begin_backup(
            TimestampMs::now().0,
            &config.archive_extension(),
            &archive_path,
        )?;
        let plan = BackupPlan {
            sources: sources.into_iter().map(PathBuf::from).collect(),
            exclusions,
            output_path: archive_path.clone(),
            format: config.backup.format,
            compression: config.backup.compression,
            skip_files_on_error: config.backup.skip_files_on_error,
            respect_gitignore: config.backup.respect_gitignore,
            preload: config
                .backup
                .allow_file_preload
                .then(|| PreloadConfig::from_gb(config.backup.preload_cache_gb)),
        };
        remove_stale_partials(&config.backup.save_location, &config.backup.archive_name);
        let started = Instant::now();
        let mut warnings = Vec::new();
        let result = run_archive_with_policy(
            config,
            &plan,
            &archive_path,
            encryption_password.as_deref(),
            &snapshot_candidates,
            &control,
            events,
            &mut warnings,
        );
        // Those that were there and are gone now made room for this one.
        for gone in snapshot_candidates.iter().filter(|path| !path.exists()) {
            if let Some(name) = gone.file_name() {
                if let Err(err) = store.note_freed(Freed::Backup, run_id, &name.to_string_lossy()) {
                    self.log_error("backup", &err.to_string());
                }
            }
        }
        let mut hook_errors = Vec::new();
        let mut outcome_opt = None;
        let status;
        let mut error = None;
        let finish = match result {
            Ok(mut outcome) => {
                // Include encryption time and any disk-full retry in the
                // duration reported to history/UI.
                outcome.duration = started.elapsed();
                status = RunStatus::Success;
                let skipped = outcome
                    .skipped
                    .iter()
                    .map(|item| SkippedPath {
                        path: item.path.to_string_lossy().to_string(),
                        reason: item.reason.clone(),
                    })
                    .collect::<Vec<_>>();
                let finish = FinishBackup {
                    finished_at: TimestampMs::now().0,
                    status,
                    total_files: outcome.total_files,
                    backed_up_files: outcome.backed_up_files,
                    bytes_total: outcome.bytes_total,
                    bytes_processed: outcome.bytes_processed,
                    archive_bytes: outcome.archive_bytes,
                    duration_ms: outcome.duration.as_millis() as u64,
                    error: None,
                    skipped,
                    preload_hit_files: outcome.preload.hit_files,
                    preload_hit_bytes: outcome.preload.hit_bytes,
                };
                outcome_opt = Some(outcome);
                finish
            }
            Err(err) => {
                status = if err.is_cancelled() {
                    RunStatus::Cancelled
                } else {
                    RunStatus::Failed
                };
                error = Some(err.to_string());
                FinishBackup {
                    finished_at: TimestampMs::now().0,
                    status,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: error.clone(),
                    ..Default::default()
                }
            }
        };
        store.finish_backup(run_id, &finish)?;
        if finish.status == RunStatus::Failed {
            self.log_error(
                "backup",
                finish.error.as_deref().unwrap_or("The backup failed."),
            );
        }
        if status == RunStatus::Success {
            let current = outcome_opt
                .as_ref()
                .map(|outcome| outcome.archive_path.as_path());
            if let Err(err) = prune_snapshots(&store, config, current, events, &mut warnings) {
                let message = format!("Could not apply snapshot retention: {err}");
                let _ = events.send(JobEvent::Info(message.clone()));
                warnings.push(message);
            }
        }
        let hook = if status == RunStatus::Success {
            &config.backup.on_success
        } else {
            &config.backup.on_failure
        };
        if let Err(hook_error) = run_hook(hook) {
            let message = format!("Backup hook failed: {hook_error}");
            let _ = events.send(JobEvent::Info(message.clone()));
            hook_errors.push(message);
        }
        let archive_result_path = outcome_opt
            .as_ref()
            .map(|outcome| outcome.archive_path.clone());
        let _ = events.send(JobEvent::BackupFinished {
            run_id,
            status,
            archive_path: archive_result_path.clone(),
            error: error.clone(),
            preload_hit_files: finish.preload_hit_files,
            preload_hit_bytes: finish.preload_hit_bytes,
            preloaded_files: outcome_opt
                .as_ref()
                .map(|outcome| outcome.preload.preloaded_files)
                .unwrap_or(0),
        });

        let mut transfers = Vec::new();
        let mut upload_errors = Vec::new();
        if status == RunStatus::Success && config.upload.auto_upload {
            let ids = &config.upload.connector_ids;
            if ids.is_empty() {
                upload_errors.push(
                    "Auto-upload is enabled, but no upload connector is selected.".to_string(),
                );
            }
            // Cancel also stops the copying that follows the backup.
            let cancel = CancelFlag::linked(control.cancel_switch());
            for connector_id in ids {
                if cancel.is_cancelled() {
                    upload_errors.push("Copying was cancelled.".to_string());
                    break;
                }
                // With several destinations, say which one failed.
                let place = match self.registry.get(connector_id) {
                    Some(connector) if ids.len() > 1 => {
                        format!("{}: ", connector.descriptor().name)
                    }
                    _ => String::new(),
                };
                match self.run_upload_internal(
                    connector_id.clone(),
                    Some(run_id),
                    archive_result_path.clone(),
                    &config,
                    events,
                    cancel.clone(),
                ) {
                    Ok(result) => {
                        if let Some(error) =
                            result.error.filter(|_| result.status != RunStatus::Success)
                        {
                            upload_errors.push(format!("{place}{error}"));
                        }
                        transfers.push(result.transfer);
                    }
                    Err(err) => {
                        upload_errors.push(format!("{place}{err}"));
                        let _ = events.send(JobEvent::Info(format!(
                            "Automatic upload could not start: {place}{err}"
                        )));
                    }
                }
            }
        }
        let upload_error = (!upload_errors.is_empty()).then(|| upload_errors.join("; "));
        Ok(BackupJobResult {
            run_id,
            status,
            archive_path: if status == RunStatus::Success {
                archive_result_path
            } else {
                None
            },
            error,
            transfers,
            upload_error,
            hook_errors,
            warnings,
            outcome: outcome_opt,
        })
    }

    /// Create a one-off archive from arbitrary files/folders for the
    /// standalone Zip utility and Explorer "Compress selection" verbs. This is
    /// intentionally not a backup-plan run: it creates no history row, does
    /// not run backup hooks and is not governed by snapshot retention.
    #[allow(clippy::too_many_arguments)]
    pub fn quick_archive(
        &self,
        sources: &[PathBuf],
        output: &Path,
        format: backitup_core::ArchiveFormat,
        compression: backitup_core::CompressionLevel,
        encrypt: bool,
        events: &Sender<JobEvent>,
        control: Arc<JobControl>,
    ) -> Result<BackupOutcome> {
        let mut seen = HashSet::new();
        let mut normalized = Vec::new();
        for source in sources {
            let text = normalize_source_path(&source.to_string_lossy())?;
            if seen.insert(text.to_ascii_lowercase()) {
                normalized.push(PathBuf::from(text));
            }
        }
        if normalized.is_empty() {
            return Err(ServiceError::InvalidInput(
                "select at least one file or folder to compress".into(),
            ));
        }
        let password = if encrypt {
            Some(self.resolve_archive_password(None)?.ok_or_else(|| {
                ServiceError::Config(
                    "Archive encryption is enabled but no archive password is available. Store one with `backitup settings set --archive-password-stdin` or set BACKITUP_ARCHIVE_PASSWORD."
                        .into(),
                )
            })?)
        } else {
            None
        };
        let plan = BackupPlan {
            sources: normalized,
            exclusions: Vec::new(),
            output_path: output.to_path_buf(),
            format,
            compression,
            skip_files_on_error: false,
            respect_gitignore: false,
            preload: None,
        };
        let outcome = run_archive_once(&plan, output, password.as_deref(), &control, events)?;
        Ok(outcome)
    }

    /// Manually upload the most recent finished archive (or the configured
    /// archive if its history was cleared).
    pub fn run_upload_latest(
        &self,
        connector_id: Option<&str>,
        events: &Sender<JobEvent>,
        cancel: CancelFlag,
    ) -> Result<UploadJobResult> {
        let config = self.load_config()?;
        config.validate()?;
        let connector_id = connector_id
            .map(str::to_string)
            .or_else(|| config.upload.connector_ids.first().cloned())
            .ok_or_else(|| {
                ServiceError::Config(
                    "Choose an upload connector in Settings or pass --connector.".into(),
                )
            })?;
        let store = self.store()?;
        let mut source = None;
        let mut backup_run_id = None;
        // The history is shared, and only this plan's files are its to copy.
        let plan = store.plan();
        let runs = store.list_backups(2000, HistoryFilter::Success)?;
        for run in runs.into_iter().filter(|run| run.plan_id == plan) {
            if let Some(path) = run.archive_path.as_deref() {
                let path = PathBuf::from(path);
                if path.is_file() {
                    source = Some(path);
                    backup_run_id = Some(run.id);
                    break;
                }
            }
        }
        if source.is_none() {
            source = latest_local_archive(&config);
        }
        let source = source.ok_or_else(|| {
            ServiceError::NotFound(
                "No completed backup archive was found. Run a backup first.".into(),
            )
        })?;
        self.run_upload_internal(
            connector_id,
            backup_run_id,
            Some(source),
            &config,
            events,
            cancel,
        )
    }

    fn run_upload_internal(
        &self,
        connector_id: String,
        backup_run_id: Option<i64>,
        source: Option<PathBuf>,
        config: &AppConfig,
        events: &Sender<JobEvent>,
        cancel: CancelFlag,
    ) -> Result<UploadJobResult> {
        let source = source.ok_or_else(|| {
            ServiceError::NotFound("No backup archive is available to upload.".into())
        })?;
        let connector = self.registry.get(&connector_id).ok_or_else(|| {
            ServiceError::Config(format!(
                "Connector \"{connector_id}\" is unknown or not available yet."
            ))
        })?;
        let descriptor = connector.descriptor();
        let store = self.store()?;
        let record = store.get_connector(&connector_id)?.ok_or_else(|| {
            ServiceError::Config(format!("Configure {} before uploading.", descriptor.name))
        })?;
        if !record.enabled {
            return Err(ServiceError::Config(format!(
                "{} is disabled. Enable it before uploading.",
                descriptor.name
            )));
        }
        let status = connector.status(&record.settings, record.enabled);
        if !status.connected {
            return Err(ServiceError::Config(format!(
                "{} is not ready: {}",
                descriptor.name, status.detail
            )));
        }
        let metadata = std::fs::metadata(&source)?;
        if !metadata.is_file() {
            return Err(ServiceError::NotFound(format!(
                "Backup archive not found: {}",
                source.display()
            )));
        }
        if descriptor_is_folder(&connector_id) {
            let folder = record
                .settings
                .get("destination_dir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if source
                .parent()
                .is_some_and(|parent| same_folder(parent, Path::new(folder)))
            {
                return Err(ServiceError::Config(
                    "The second copy needs a different folder from the backup itself.".into(),
                ));
            }
        }
        let keep = config
            .upload
            .keep_for(&connector_id, config.backup.keep_snapshots);
        let remote_name = remote_file_name_for_source(config, &source)?;
        let transfer_id = store.begin_transfer(
            backup_run_id,
            &connector_id,
            &source,
            &remote_name,
            metadata.len(),
        )?;
        let sink = EventSink::new(events);
        let cid_for_progress = connector_id.clone();
        let progress: Arc<dyn Fn(TransferProgress) + Send + Sync> = Arc::new(move |p| {
            sink.send(JobEvent::Upload {
                connector_id: cid_for_progress.clone(),
                progress: p,
            });
        });
        let request = UploadRequest {
            source: source.clone(),
            remote_name,
            settings: record.settings.clone(),
        };
        let started = Instant::now();
        let base = backitup_core::strip_archive_extensions(config.upload.remote_name.trim());
        let policy = config
            .upload
            .full_policy(&connector_id, config.backup.on_disk_full);
        // Deleting happens once. Until a copy gets through, don't delete again:
        // the space may only be slow to show.
        let blocked = policy == DiskFullPolicy::DeleteOldest
            && deleted_without_success(&store.list_transfers(50)?, &connector_id);
        let mut result = upload_making_room(
            if blocked {
                DiskFullPolicy::Fail
            } else {
                policy
            },
            || connector.upload(&request, &cancel, Arc::clone(&progress)),
            |free| {
                connector.make_room(
                    &record.settings,
                    &base,
                    &request.remote_name,
                    metadata.len(),
                    free,
                    &mut |name| {
                        // The copy goes on even if the note can't be written.
                        if let Err(err) = store.note_freed(Freed::Copy, transfer_id, name) {
                            self.log_error("upload", &err.to_string());
                        }
                        let message = format!("Removed an old copy to make room: {name}");
                        let _ = events.send(JobEvent::Info(message));
                    },
                )
            },
            |delay| {
                let message = "Waiting for the freed space to show\u{2026}".to_string();
                let _ = events.send(JobEvent::Info(message));
                let until = Instant::now() + delay;
                while Instant::now() < until {
                    cancel.checkpoint()?;
                    std::thread::sleep(Duration::from_millis(200));
                }
                cancel.checkpoint()
            },
        );
        if blocked {
            if let Err(ConnectorError::Full { message, .. }) = &mut result {
                message.push_str(
                    " Nothing was deleted: copies were already removed and none has got through since.",
                );
            }
        }
        let mut hook_errors = Vec::new();
        // Also when one is kept, to clear what a higher number left behind.
        if result.is_ok() {
            if let Err(err) = connector.prune(&record.settings, &base, &request.remote_name, keep) {
                let message = format!("Could not remove old copies: {err}");
                let _ = events.send(JobEvent::Info(message.clone()));
                self.log_error("upload", &message);
                hook_errors.push(message);
            }
        }
        let (run_status, error, receipt) = match result {
            Ok(receipt) => (RunStatus::Success, None, Some(receipt)),
            Err(err) => {
                let status = if matches!(err, backitup_connectors::ConnectorError::Cancelled) {
                    RunStatus::Cancelled
                } else {
                    RunStatus::Failed
                };
                (status, Some(err.to_string()), None)
            }
        };
        store.finish_transfer(
            transfer_id,
            &FinishTransfer {
                finished_at: TimestampMs::now().0,
                status: run_status,
                remote_id: receipt.as_ref().and_then(|r| r.remote_id.clone()),
                remote_url: receipt.as_ref().and_then(|r| r.remote_url.clone()),
                bytes_sent: receipt.as_ref().map(|r| r.bytes_sent).unwrap_or(0),
                duration_ms: started.elapsed().as_millis() as u64,
                error: error.clone(),
            },
        )?;
        let hook = if run_status == RunStatus::Success {
            &config.upload.on_success
        } else {
            &config.upload.on_failure
        };
        if let Err(hook_error) = run_hook(hook) {
            let message = format!("Upload hook failed: {hook_error}");
            let _ = events.send(JobEvent::Info(message.clone()));
            hook_errors.push(message);
        }
        if let Some(account) = self
            .registry()
            .get(&connector_id)
            .and_then(|connector| connector.account_label())
        {
            store.set_transfer_account(transfer_id, &account)?;
        }
        if run_status == RunStatus::Failed {
            self.log_error("upload", error.as_deref().unwrap_or("The upload failed."));
        }
        let provider_message = receipt.as_ref().and_then(|r| r.provider_message.clone());
        let _ = events.send(JobEvent::UploadFinished {
            transfer_id,
            connector_id: connector_id.clone(),
            status: run_status,
            error: error.clone(),
            provider_message: provider_message.clone(),
        });
        let transfer = store
            .list_transfers(50)?
            .into_iter()
            .find(|transfer| transfer.id == transfer_id)
            .ok_or_else(|| ServiceError::NotFound("saved transfer disappeared".into()))?;
        Ok(UploadJobResult {
            transfer_id,
            connector_id,
            status: run_status,
            error,
            receipt,
            hook_errors,
            transfer,
        })
    }

    pub fn inspect_archive(&self, path: impl AsRef<Path>) -> Result<ArchiveInfo> {
        self.inspect_archive_with_password(path, None)
    }

    pub fn inspect_archive_with_password(
        &self,
        path: impl AsRef<Path>,
        password: Option<&str>,
    ) -> Result<ArchiveInfo> {
        let path = path.as_ref();
        let prepared = self.prepare_archive_for_read(path, password)?;
        let mut info = engine_inspect(&prepared.path)?;
        // Report the on-disk container size, not the temporary plaintext's.
        info.archive_bytes = fs::metadata(path)?.len();
        Ok(info)
    }

    pub fn verify_archive(
        &self,
        path: impl AsRef<Path>,
        events: &Sender<JobEvent>,
        control: Arc<JobControl>,
    ) -> Result<VerifyReport> {
        self.verify_archive_with_password(path, None, events, control)
    }

    pub fn verify_archive_with_password(
        &self,
        path: impl AsRef<Path>,
        password: Option<&str>,
        events: &Sender<JobEvent>,
        control: Arc<JobControl>,
    ) -> Result<VerifyReport> {
        let path = path.as_ref();
        let prepared = self.prepare_archive_for_read(path, password)?;
        let sink = EventSink::new(events);
        let mut report = engine_verify(&prepared.path, control.as_ref(), &mut |progress| {
            sink.send(JobEvent::Verify(progress));
        })?;
        report.info.archive_bytes = fs::metadata(path)?.len();
        Ok(report)
    }

    pub fn extract_archive(
        &self,
        archive: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        overwrite: bool,
        events: &Sender<JobEvent>,
        control: Arc<JobControl>,
    ) -> Result<ExtractOutcome> {
        self.extract_archive_with_password(archive, destination, overwrite, None, events, control)
    }

    pub fn extract_archive_with_password(
        &self,
        archive: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        overwrite: bool,
        password: Option<&str>,
        events: &Sender<JobEvent>,
        control: Arc<JobControl>,
    ) -> Result<ExtractOutcome> {
        let archive = archive.as_ref();
        let prepared = self.prepare_archive_for_read(archive, password)?;
        let sink = EventSink::new(events);
        Ok(engine_extract(
            &prepared.path,
            destination,
            overwrite,
            control.as_ref(),
            &mut |progress| {
                sink.send(JobEvent::Extract(progress));
            },
        )?)
    }

    fn prepare_archive_for_read(
        &self,
        path: &Path,
        password: Option<&str>,
    ) -> Result<archive_io::PreparedArchive> {
        let resolved = self.resolve_archive_password(password)?;
        archive_io::prepare_for_read(path, resolved.as_deref())
    }

    /// Apply the daily Windows scheduled task and save the corresponding
    /// schedule in SQLite only when the OS accepted the change.
    /// Turn the current plan's daily task on or off.
    pub fn configure_schedule(
        &self,
        enabled: bool,
        times: &[u16],
        executable: &Path,
    ) -> Result<String> {
        if times.is_empty() || times.iter().any(|time| *time >= 24 * 60) {
            return Err(ServiceError::InvalidInput(
                "time must be between 00:00 and 23:59".into(),
            ));
        }
        let store = self.store()?;
        let mut config = store.load_config()?;
        config.schedule.enabled = enabled;
        config.schedule.set_times(times);
        // Checked before Windows is told, so a task is never left half made.
        config
            .schedule
            .check()
            .map_err(|err| ServiceError::InvalidInput(err.to_string()))?;
        let times = config.schedule.times();
        let message = apply_schedule(enabled, &times, executable, store.plan())?;
        store.save_config(&config)?;
        Ok(message)
    }

    pub fn scheduled_backup(&self, events: &Sender<JobEvent>) -> Result<BackupJobResult> {
        self.run_backup(events, None)
    }
}

fn descriptor_is_folder(id: &str) -> bool {
    id == "local-folder"
}

/// Whether two paths name one folder, however they are written.
fn same_folder(a: &Path, b: &Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    let plain = |path: &Path| {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = path.to_string_lossy().replace('/', "\\");
        let text = text.trim_end_matches('\\').to_string();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    plain(a) == plain(b)
}

fn reject_save_folder(config: &AppConfig, folder: &Path) -> Result<()> {
    if same_folder(&config.backup.save_location, folder) {
        return Err(ServiceError::InvalidInput(
            "Choose a folder other than the one your backups are saved in.".into(),
        ));
    }
    Ok(())
}

fn next_snapshot_path(config: &AppConfig, now: &DateTime<Local>) -> PathBuf {
    let stem = config.archive_stem();
    let extension = config.archive_extension();
    let stamp = now.format("%Y%m%d-%H%M%S");
    let mut suffix = 1u32;
    loop {
        let candidate = if suffix == 1 {
            config
                .backup
                .save_location
                .join(format!("{stem} {stamp}.{extension}"))
        } else {
            config
                .backup
                .save_location
                .join(format!("{stem} {stamp}-{suffix}.{extension}"))
        };
        if !candidate.exists() {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

/// True for a timestamped snapshot produced by this app for the same archive
/// base in the currently configured save folder. We never treat arbitrary
/// third-party `.zip` files as ours to delete.
fn is_managed_snapshot(config: &AppConfig, path: &Path) -> bool {
    if path.parent() != Some(config.backup.save_location.as_path()) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // The undated name is what older versions wrote when one backup was kept.
    backitup_core::version_stamp(name, &config.archive_stem()).is_some()
        || config
            .archive_path()
            .file_name()
            .and_then(|fixed| fixed.to_str())
            .is_some_and(|fixed| fixed.eq_ignore_ascii_case(name))
}

/// Existing managed snapshots for the current archive base, oldest first.
/// `exclude` prevents deletion of the file currently being produced/kept.
fn snapshot_history_oldest_first(
    store: &Store,
    config: &AppConfig,
    exclude: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let excluded = exclude.map(path_key);
    let mut seen = HashSet::new();
    let mut snapshots = Vec::new();
    for path in store.archive_paths()? {
        if !path.is_file() || !is_managed_snapshot(config, &path) {
            continue;
        }
        let key = path_key(&path);
        if excluded.as_deref() == Some(key.as_str()) || !seen.insert(key) {
            continue;
        }
        snapshots.push(path);
    }
    snapshots.reverse();
    Ok(snapshots)
}

/// Backups that may be deleted when the drive is full, oldest first. The newest
/// one stays: if other files fill the drive, it must not end up with none.
fn spare_for_room(store: &Store, config: &AppConfig, current: &Path) -> Result<Vec<PathBuf>> {
    let mut snapshots = snapshot_history_oldest_first(store, config, Some(current))?;
    snapshots.pop();
    Ok(snapshots)
}

fn emit_info(events: &Sender<JobEvent>, message: String) {
    let _ = events.send(JobEvent::Info(message));
}

fn prune_snapshots(
    store: &Store,
    config: &AppConfig,
    current: Option<&Path>,
    events: &Sender<JobEvent>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let keep_older =
        (config.backup.keep_snapshots as usize).saturating_sub(usize::from(current.is_some()));
    let mut snapshots = snapshot_history_oldest_first(store, config, current)?;
    while snapshots.len() > keep_older {
        let oldest = snapshots.remove(0);
        match fs::remove_file(&oldest) {
            Ok(()) => emit_info(
                events,
                format!("Retention removed old snapshot: {}", oldest.display()),
            ),
            Err(err) => {
                let message = format!("Could not remove old snapshot {}: {err}", oldest.display());
                emit_info(events, message.clone());
                warnings.push(message);
            }
        }
    }
    Ok(())
}

/// The newest backup file in the save folder.
pub fn latest_local_archive(config: &AppConfig) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let fixed = config.archive_path();
    if fixed.is_file() {
        candidates.push(fixed);
    }
    if let Ok(entries) = fs::read_dir(&config.backup.save_location) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && is_managed_snapshot(config, &path) {
                candidates.push(path);
            }
        }
    }
    candidates.into_iter().max_by_key(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    })
}

#[allow(clippy::too_many_arguments)]
fn run_archive_once(
    plan: &BackupPlan,
    target: &Path,
    password: Option<&str>,
    control: &Arc<JobControl>,
    events: &Sender<JobEvent>,
) -> std::result::Result<BackupOutcome, EngineError> {
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut progress = |mut progress: BackupProgress| {
        if password.is_some() && progress.phase == BackupPhase::Completed {
            // The plaintext archive is complete, but the encrypted container
            // still has to be written and atomically moved into place.
            progress.phase = BackupPhase::Finalizing;
        }
        let _ = events.send(JobEvent::Backup(progress));
    };

    if let Some(password) = password {
        let plaintext = archive_io::WorkPath::new(parent, plan.format.extension())?;
        let mut inner_plan = plan.clone();
        inner_plan.output_path = plaintext.path().to_path_buf();
        let mut outcome = engine_run_backup(&inner_plan, Arc::clone(control), &mut progress)?;
        control.checkpoint()?;
        archive_io::encrypt_file(plaintext.path(), target, password).map_err(EngineError::Io)?;
        // `plaintext` drops here and deletes the temporary unencrypted copy.
        outcome.archive_path = target.to_path_buf();
        outcome.archive_bytes = fs::metadata(target)?.len();
        Ok(outcome)
    } else {
        let mut inner_plan = plan.clone();
        inner_plan.output_path = target.to_path_buf();
        engine_run_backup(&inner_plan, Arc::clone(control), &mut progress)
    }
}

#[allow(clippy::too_many_arguments)]
/// Delete half-written backups left by a job that was killed. Only old ones:
/// a recent one may belong to a backup that is running right now.
fn remove_stale_partials(folder: &Path, archive_name: &str) {
    const STALE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let prefix = format!(".~{archive_name}");
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let ours = name.starts_with(&prefix)
            && [".zip", ".zst", ".age"]
                .iter()
                .any(|end| name.ends_with(end));
        let old = entry
            .metadata()
            .and_then(|found| found.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn run_archive_with_policy(
    config: &AppConfig,
    plan: &BackupPlan,
    target: &Path,
    password: Option<&str>,
    candidates: &[PathBuf],
    control: &Arc<JobControl>,
    events: &Sender<JobEvent>,
    warnings: &mut Vec<String>,
) -> std::result::Result<BackupOutcome, EngineError> {
    let mut candidates: std::collections::VecDeque<PathBuf> = candidates.iter().cloned().collect();
    run_with_disk_full_policy(
        config.backup.on_disk_full,
        &mut candidates,
        || run_archive_once(plan, target, password, control, events),
        events,
        warnings,
    )
}

/// How long to wait, in turn, for freed space to show.
const ROOM_WAITS: [u64; 4] = [5, 15, 30, 60];

/// Whether copies were deleted for room at `connector` and none has got through
/// since. `transfers` is newest first.
fn deleted_without_success(transfers: &[TransferRecord], connector: &str) -> bool {
    transfers
        .iter()
        .filter(|one| one.connector_id == connector)
        .take_while(|one| one.status != RunStatus::Success)
        .any(|one| !one.freed.is_empty())
}

/// Copy, and where the destination is full and `policy` allows, make room once
/// and try again, waiting between tries. Nothing is deleted a second time: a
/// service can take a while to count freed space, and reads as still full.
fn upload_making_room<T>(
    policy: DiskFullPolicy,
    mut upload: impl FnMut() -> std::result::Result<T, ConnectorError>,
    make_room: impl FnOnce(Option<i64>) -> std::result::Result<bool, ConnectorError>,
    mut wait: impl FnMut(Duration) -> std::result::Result<(), ConnectorError>,
) -> std::result::Result<T, ConnectorError> {
    let (message, free) = match upload() {
        Err(ConnectorError::Full { message, free }) if policy == DiskFullPolicy::DeleteOldest => {
            (message, free)
        }
        other => return other,
    };
    let why = match make_room(free) {
        Ok(true) => {
            for seconds in ROOM_WAITS {
                wait(Duration::from_secs(seconds))?;
                match upload() {
                    Err(ConnectorError::Full { .. }) => {}
                    other => return other,
                }
            }
            "It still reads as full. Freed space can take a while to show, so try again later."
                .to_string()
        }
        Ok(false) => "Deleting old copies wouldn't make enough room.".to_string(),
        Err(err) => format!("An old copy couldn't be deleted: {err}"),
    };
    let message = format!("{message} {why}");
    Err(ConnectorError::Full { message, free })
}

/// Retry an archive-producing attempt after a storage-full error by deleting
/// the oldest managed snapshot one at a time. The retry loop is generic over
/// the attempt so its policy can be tested deterministically without filling
/// a real disk.
fn run_with_disk_full_policy<T>(
    policy: DiskFullPolicy,
    candidates: &mut std::collections::VecDeque<PathBuf>,
    mut attempt: impl FnMut() -> std::result::Result<T, EngineError>,
    events: &Sender<JobEvent>,
    warnings: &mut Vec<String>,
) -> std::result::Result<T, EngineError> {
    loop {
        match attempt() {
            Ok(outcome) => return Ok(outcome),
            Err(err) if err.is_storage_full() && policy == DiskFullPolicy::DeleteOldest => {
                let Some(oldest) = candidates.pop_front() else {
                    return Err(err);
                };
                match fs::remove_file(&oldest) {
                    Ok(()) => {
                        let message = format!(
                            "Storage full; removed the oldest snapshot {} and retrying.",
                            oldest.display()
                        );
                        emit_info(events, message.clone());
                        warnings.push(message);
                    }
                    Err(remove_error) => {
                        let message = format!(
                            "Storage full, and the oldest snapshot {} could not be removed: {remove_error}",
                            oldest.display()
                        );
                        emit_info(events, message.clone());
                        warnings.push(message);
                        return Err(err);
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Default persistent data folder. `BACKITUP_DATA_DIR` overrides it for
/// portable installs and automated tests.
pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("BACKITUP_DATA_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    // Portable mode: place `backitup-data-dir.txt` next to the executable
    // containing an absolute path or a path relative to the executable folder.
    if let Ok(executable) = std::env::current_exe() {
        if let Some(folder) = executable.parent() {
            if let Ok(raw) = std::fs::read_to_string(folder.join("backitup-data-dir.txt")) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let path = PathBuf::from(trimmed);
                    return if path.is_absolute() {
                        path
                    } else {
                        folder.join(path)
                    };
                }
            }
        }
    }
    #[cfg(windows)]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            let local = PathBuf::from(local);
            let data_dir = local.join("BackItUp-v3").join("data");
            adopt_earlier_data(&local.join("BackItUp").join("data"), &data_dir);
            return data_dir;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/backitup");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("backitup-data")
}

/// Version 0.1.0 kept its database in the old app's folder, which the old app's
/// uninstaller deletes. Copy it across once; the original is left where it is.
fn adopt_earlier_data(earlier: &Path, data_dir: &Path) {
    let database = data_dir.join("backitup.db");
    if database.exists() || !earlier.join("backitup.db").is_file() {
        return;
    }
    if std::fs::create_dir_all(data_dir).is_err() {
        return;
    }
    // The write-ahead files go first: the database appearing marks the copy done.
    for name in ["backitup.db-wal", "backitup.db-shm"] {
        let _ = std::fs::copy(earlier.join(name), data_dir.join(name));
    }
    let part = data_dir.join(format!("backitup.db.{}.part", std::process::id()));
    if std::fs::copy(earlier.join("backitup.db"), &part).is_ok() {
        let _ = std::fs::rename(&part, &database);
    }
    let _ = std::fs::remove_file(&part);
}

/// Resolve a user supplied source path, require that it exists, and strip the
/// Windows verbatim prefix for clean display in SQLite and the UI.
pub fn normalize_source_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err(ServiceError::InvalidInput(
            "source path cannot be empty".into(),
        ));
    }
    let absolute = std::path::absolute(trimmed)?;
    if !absolute.exists() {
        return Err(ServiceError::InvalidInput(format!(
            "path does not exist: {}",
            absolute.display()
        )));
    }
    let canonical = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    Ok(strip_verbatim_prefix(&canonical))
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    text.to_string()
}

/// What Windows should start on the user's behalf: the windowless launcher
/// beside `current`, when there is one.
pub fn windowless_exe(current: PathBuf) -> PathBuf {
    let launcher = current.with_file_name("backitupw.exe");
    if launcher.is_file() {
        launcher
    } else {
        current
    }
}

/// Choose the remote archive extension from the actual file being uploaded.
/// Automatic uploads use the configured format, while a one-off CLI override
/// (for example `backup --format zip`) can leave a differently shaped latest
/// archive; the remote copy must still have an honest extension.
fn remote_file_name_for_source(config: &AppConfig, source: &Path) -> Result<String> {
    config.validate()?;
    let base = backitup_core::strip_archive_extensions(config.upload.remote_name.trim());
    let file_name = source
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (inner, encrypted) = match file_name.strip_suffix(".age") {
        Some(inner) => (inner, true),
        None => (file_name.as_str(), false),
    };
    let extension = if inner.ends_with(".tar.zst") {
        "tar.zst"
    } else if inner.ends_with(".tar.zstd") {
        "tar.zstd"
    } else if inner.ends_with(".zip") {
        "zip"
    } else {
        config.backup.format.extension()
    };
    // Kept versions need their own names, or each copy overwrites the last.
    // Every copy is dated. A file without a date gets the time it was written.
    let version = source
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| backitup_core::version_stamp(name, &config.archive_stem()))
        .or_else(|| {
            let written = fs::metadata(source).ok()?.modified().ok()?;
            let local: DateTime<Local> = written.into();
            Some(local.format("%Y%m%d-%H%M%S").to_string())
        });
    let base = match version {
        Some(stamp) => format!("{base} {stamp}"),
        None => base,
    };
    Ok(if encrypted {
        format!("{base}.{extension}.age")
    } else {
        format!("{base}.{extension}")
    })
}

fn run_hook(hook: &HookConfig) -> std::result::Result<(), String> {
    if !hook.is_configured() {
        return Ok(());
    }
    let program = hook.program.trim();
    let args = shell_words::split(&hook.args)
        .map_err(|err| format!("could not parse arguments for {program}: {err}"))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .map(|_child| ())
        .map_err(|err| format!("could not start {program}: {err}"))
}

/// Default archive name re-exported for front ends that build config drafts.
pub fn default_archive_name() -> &'static str {
    DEFAULT_ARCHIVE_NAME
}

#[cfg(test)]
mod retention_tests {
    #[test]
    fn a_destination_slow_to_free_space_is_cleared_only_once() {
        use super::{upload_making_room, ConnectorError, DiskFullPolicy};
        // `refused`: how many tries read as full before one gets through.
        let run = |policy, refused: u32, enough: bool| {
            let (mut tried, mut cleared, mut waited) = (0, 0, 0);
            let result = upload_making_room(
                policy,
                || {
                    tried += 1;
                    if tried > refused {
                        return Ok(());
                    }
                    Err(ConnectorError::Full {
                        message: "Full.".into(),
                        free: None,
                    })
                },
                |_| {
                    cleared += 1;
                    Ok(enough)
                },
                |delay| {
                    waited += delay.as_secs();
                    Ok(())
                },
            );
            (result.map_err(|err| err.to_string()), cleared, waited)
        };
        let delete = DiskFullPolicy::DeleteOldest;
        assert_eq!(run(delete, 3, true), (Ok(()), 1, 50));
        let (result, cleared, waited) = run(delete, 99, true);
        assert_eq!((cleared, waited), (1, 110));
        assert!(result.unwrap_err().contains("try again later"));
        let (result, cleared, waited) = run(delete, 99, false);
        assert_eq!((cleared, waited), (1, 0));
        assert!(result.unwrap_err().contains("enough room"));
        assert_eq!(
            run(DiskFullPolicy::Fail, 1, true),
            (Err("Full.".into()), 0, 0)
        );
    }

    #[test]
    fn nothing_more_is_deleted_until_a_copy_gets_through() {
        let store = Store::open_in_memory().unwrap();
        let copy = |status, freed: bool| {
            let path = Path::new("a.zip");
            let id = store
                .begin_transfer(None, "google-drive", path, "a.zip", 1)
                .unwrap();
            if freed {
                store.note_freed(Freed::Copy, id, "old.zip").unwrap();
            }
            let finish = FinishTransfer {
                status,
                ..Default::default()
            };
            store.finish_transfer(id, &finish).unwrap();
        };
        let blocked = || {
            let all = store.list_transfers(50).unwrap();
            deleted_without_success(&all, "google-drive")
        };
        copy(RunStatus::Failed, false);
        assert!(!blocked());
        copy(RunStatus::Failed, true);
        copy(RunStatus::Failed, false);
        assert!(blocked());
        assert!(!deleted_without_success(
            &store.list_transfers(50).unwrap(),
            "local-folder"
        ));
        copy(RunStatus::Success, false);
        assert!(!blocked());
    }

    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn making_room_on_the_drive_never_takes_the_newest_backup() {
        let root = std::env::temp_dir().join(format!("backitup-spare-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let store = Store::open_in_memory().unwrap();
        let mut config = AppConfig::default();
        config.backup.save_location = root.clone();
        let names = ["20261201-090000", "20261202-090000", "20261203-090000"];
        let paths = names.map(|stamp| {
            let name = format!("{} {stamp}.zip", config.backup.archive_name);
            let path = root.join(name);
            fs::write(&path, b"x").unwrap();
            path
        });
        for (at, path) in paths.iter().enumerate() {
            let id = store.begin_backup(at as i64 + 1, "zip", path).unwrap();
            let finish = FinishBackup {
                status: RunStatus::Success,
                ..Default::default()
            };
            store.finish_backup(id, &finish).unwrap();
        }
        let spare = spare_for_room(&store, &config, &root.join("next.zip")).unwrap();
        assert_eq!(spare, paths[..2]);
        fs::remove_dir_all(&root).unwrap();
    }
    use std::sync::mpsc;

    #[test]
    fn copies_are_named_after_their_backup() {
        let mut config = AppConfig::default();
        config.upload.remote_name = "Cloud".into();
        let source = config
            .backup
            .save_location
            .join(format!("{} 20261228-142910.zip", config.archive_stem()));
        let name = |config: &AppConfig| remote_file_name_for_source(config, &source).unwrap();
        config.backup.keep_snapshots = 3;
        assert_eq!(name(&config), "Cloud 20261228-142910.zip");
    }

    fn storage_full() -> EngineError {
        EngineError::Io(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "simulated full disk",
        ))
    }

    #[test]
    fn delete_oldest_retries_only_after_a_real_storage_full_error() {
        let dir = tempfile::tempdir().unwrap();
        let oldest = dir.path().join("oldest.zip");
        let next = dir.path().join("next.zip");
        fs::write(&oldest, b"oldest").unwrap();
        fs::write(&next, b"next").unwrap();
        let mut candidates = VecDeque::from([oldest.clone(), next.clone()]);
        let (tx, rx) = mpsc::channel();
        let mut warnings = Vec::new();
        let mut attempts = 0;
        let result = run_with_disk_full_policy(
            DiskFullPolicy::DeleteOldest,
            &mut candidates,
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(storage_full())
                } else {
                    Ok("written")
                }
            },
            &tx,
            &mut warnings,
        );
        assert_eq!(result.unwrap(), "written");
        assert_eq!(attempts, 2);
        assert!(!oldest.exists());
        assert!(next.exists());
        assert_eq!(warnings.len(), 1);
        assert!(matches!(rx.try_recv().unwrap(), JobEvent::Info(_)));
    }

    #[test]
    fn fail_policy_never_deletes_and_an_empty_candidate_list_still_fails() {
        for (policy, with_candidate) in [
            (DiskFullPolicy::Fail, true),
            (DiskFullPolicy::Fail, false),
            (DiskFullPolicy::DeleteOldest, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let candidate = dir.path().join("old.zip");
            fs::write(&candidate, b"old").unwrap();
            let mut candidates = if with_candidate {
                VecDeque::from([candidate.clone()])
            } else {
                VecDeque::new()
            };
            let (tx, _rx) = mpsc::channel();
            let mut warnings = Vec::new();
            let mut attempts = 0;
            let result: std::result::Result<&str, EngineError> = run_with_disk_full_policy(
                policy,
                &mut candidates,
                || {
                    attempts += 1;
                    Err(storage_full())
                },
                &tx,
                &mut warnings,
            );
            assert!(result.is_err());
            assert_eq!(attempts, 1);
            assert!(candidate.exists());
            assert!(warnings.is_empty());
        }
    }

    #[test]
    fn snapshot_name_matching_is_strict_and_format_independent() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.backup.save_location = dir.path().to_path_buf();
        config.backup.archive_name = "Nightly backup".into();
        for name in [
            "Nightly backup 20261227-170102.zip",
            "Nightly backup 20261227-170102-2.tar.zst",
            "Nightly backup 20261227-170102.zip.age",
        ] {
            assert!(
                is_managed_snapshot(&config, &dir.path().join(name)),
                "{name}"
            );
        }
        // What older versions wrote when one backup was kept.
        assert!(is_managed_snapshot(
            &config,
            &dir.path().join("Nightly backup.zip")
        ));
        for name in [
            "Nightly backup notes.zip",
            "Nightly backup notes 20261227-170102.zip",
            "Other 20261227-170102.zip",
            "Nightly backup bad-timestamp.zip",
            "Nightly backup 20261227-170102.txt",
        ] {
            assert!(
                !is_managed_snapshot(&config, &dir.path().join(name)),
                "{name}"
            );
        }
        let outside = dir
            .path()
            .join("elsewhere")
            .join("Nightly backup 20261227-170102.zip");
        assert!(!is_managed_snapshot(&config, &outside));
    }
}

#[cfg(test)]
mod data_folder_tests {
    use super::adopt_earlier_data;

    #[test]
    fn earlier_data_is_copied_once_and_kept() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join("old"), root.path().join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("backitup.db"), b"first").unwrap();
        adopt_earlier_data(&old, &new);
        assert_eq!(std::fs::read(new.join("backitup.db")).unwrap(), b"first");
        std::fs::write(old.join("backitup.db"), b"later").unwrap();
        adopt_earlier_data(&old, &new);
        assert_eq!(std::fs::read(new.join("backitup.db")).unwrap(), b"first");
        assert!(old.join("backitup.db").is_file());
    }
}

#[cfg(test)]
mod partial_file_tests {
    use super::*;

    #[test]
    fn only_old_partial_backups_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, hours_old: u64| {
            let file = std::fs::File::create(dir.path().join(name)).unwrap();
            let age = std::time::Duration::from_secs(hours_old * 60 * 60);
            file.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
        };
        make(".~Mine 2026.tar.zst", 48);
        make(".~Mine.zip", 1);
        make("Mine.tar.zst", 48);
        make(".~Other.zip", 48);
        remove_stale_partials(dir.path(), "Mine");
        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, [".~Mine.zip", ".~Other.zip", "Mine.tar.zst"]);
    }
}
