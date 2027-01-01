//! SQLite persistence for settings, tracked sources, connectors and run history.
//!
//! Every table is created and upgraded through numbered schema versions.

use backitup_core::{
    strip_archive_extensions, validate_archive_name, AppConfig, BackupConfig, CoreError,
    ScheduleConfig, TimestampMs, UploadConfig, DATABASE_FILE, SCHEMA_VERSION,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid stored JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("record not found")]
    NotFound,
    #[error("database schema version {found} is newer than this app supports ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Running,
    Success,
    Failed,
    Cancelled,
    Interrupted,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "success" => Self::Success,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            _ => Self::Running,
        }
    }
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SkippedPath {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupRun {
    pub id: i64,
    /// The plan it was made by, which may since have been deleted.
    pub plan_id: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: RunStatus,
    pub format: String,
    pub archive_path: Option<String>,
    pub total_files: u64,
    pub backed_up_files: u64,
    pub skipped_files_count: u64,
    pub bytes_total: u64,
    pub bytes_processed: u64,
    pub archive_bytes: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub skipped: Vec<SkippedPath>,
    pub preload_hit_files: u64,
    pub preload_hit_bytes: u64,
    /// Older backups deleted so that this one would fit.
    pub freed: Vec<String>,
}

/// One thing to back up, with its own files, options and schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub id: i64,
    pub name: String,
}

/// The parts of the settings each plan has its own copy of.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct PlanParts {
    backup: BackupConfig,
    upload: UploadConfig,
    schedule: ScheduleConfig,
}

/// What something was deleted to make room for.
#[derive(Clone, Copy, Debug)]
pub enum Freed {
    Backup,
    Copy,
}

impl Freed {
    fn as_str(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Copy => "copy",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferRecord {
    pub id: i64,
    pub backup_run_id: Option<i64>,
    pub connector_id: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: RunStatus,
    pub source_path: String,
    pub remote_name: String,
    pub remote_id: Option<String>,
    pub remote_url: Option<String>,
    pub bytes_total: u64,
    pub bytes_sent: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
    /// Cloud account the upload went to, when the provider has one.
    pub account: Option<String>,
    /// Older copies deleted so that this one would fit.
    pub freed: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectorRecord {
    pub id: String,
    pub kind: String,
    pub enabled: bool,
    pub settings: serde_json::Value,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryFilter {
    #[default]
    All,
    Success,
    Failed,
}

/// Data supplied when a backup finishes.
#[derive(Clone, Debug, Default)]
pub struct FinishBackup {
    pub finished_at: i64,
    pub status: RunStatus,
    pub total_files: u64,
    pub backed_up_files: u64,
    pub bytes_total: u64,
    pub bytes_processed: u64,
    pub archive_bytes: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub skipped: Vec<SkippedPath>,
    pub preload_hit_files: u64,
    pub preload_hit_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct FinishTransfer {
    pub finished_at: i64,
    pub status: RunStatus,
    pub remote_id: Option<String>,
    pub remote_url: Option<String>,
    pub bytes_sent: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
}

const HISTORY_KEPT: usize = 2000;
const SKIPPED_LISTED: usize = 500;
/// Older runs keep only the count, so the lists don't grow the database.
const SKIPPED_LISTS_KEPT: usize = 30;

pub struct Store {
    conn: Connection,
    path: PathBuf,
    /// Whose files, options and runs the calls below are about.
    plan: i64,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path)?;
        let mut store = Self {
            conn,
            path,
            plan: 1,
        };
        store.configure()?;
        store.migrate()?;
        store.plan = store.plans()?.first().map_or(1, |plan| plan.id);
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let mut store = Self {
            conn,
            path: PathBuf::from(":memory:"),
            plan: 1,
        };
        store.configure()?;
        store.migrate()?;
        store.plan = store.plans()?.first().map_or(1, |plan| plan.id);
        Ok(store)
    }

    /// Open the database inside a BackItUp data directory.
    pub fn open_in_data_dir(data_dir: impl AsRef<Path>) -> Result<Self> {
        Self::open(data_dir.as_ref().join(DATABASE_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn configure(&self) -> Result<()> {
        self.conn.busy_timeout(std::time::Duration::from_secs(8))?;
        self.conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        // WAL is persistent for file-backed databases. Memory databases report
        // 'memory' and keep their default journal mode.
        let _: String = self
            .conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        Ok(())
    }

    fn migrate(&mut self) -> Result<()> {
        let found: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if found > SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        if found < 1 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS sources (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS exclusions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    pattern TEXT NOT NULL UNIQUE,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS connectors (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 0,
                    settings_json TEXT NOT NULL DEFAULT '{}',
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS backup_runs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER,
                    status TEXT NOT NULL,
                    format TEXT NOT NULL DEFAULT '',
                    archive_path TEXT,
                    total_files INTEGER NOT NULL DEFAULT 0,
                    backed_up_files INTEGER NOT NULL DEFAULT 0,
                    skipped_files_count INTEGER NOT NULL DEFAULT 0,
                    bytes_total INTEGER NOT NULL DEFAULT 0,
                    bytes_processed INTEGER NOT NULL DEFAULT 0,
                    archive_bytes INTEGER NOT NULL DEFAULT 0,
                    duration_ms INTEGER NOT NULL DEFAULT 0,
                    error TEXT,
                    skipped_json TEXT NOT NULL DEFAULT '[]',
                    preload_hit_files INTEGER NOT NULL DEFAULT 0,
                    preload_hit_bytes INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_backup_runs_started
                    ON backup_runs(started_at DESC);
                CREATE TABLE IF NOT EXISTS transfers (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    backup_run_id INTEGER REFERENCES backup_runs(id) ON DELETE SET NULL,
                    connector_id TEXT NOT NULL,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER,
                    status TEXT NOT NULL,
                    source_path TEXT NOT NULL,
                    remote_name TEXT NOT NULL,
                    remote_id TEXT,
                    remote_url TEXT,
                    bytes_total INTEGER NOT NULL DEFAULT 0,
                    bytes_sent INTEGER NOT NULL DEFAULT 0,
                    duration_ms INTEGER NOT NULL DEFAULT 0,
                    error TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_transfers_started
                    ON transfers(started_at DESC);
                PRAGMA user_version = 1;
                "#,
            )?;
            tx.commit()?;
        }
        if found < 2 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(
                "ALTER TABLE transfers ADD COLUMN account TEXT; PRAGMA user_version = 2;",
            )?;
            tx.commit()?;
        }
        if found < 3 {
            // Cleared from History, but still a backup the app may remove later.
            let tx = self.conn.transaction()?;
            tx.execute_batch(
                "ALTER TABLE backup_runs ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 3;",
            )?;
            tx.commit()?;
        }
        if found < 4 {
            // Plans: what was set up before becomes the first one.
            let tx = self.conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE plans(
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     name TEXT NOT NULL,
                     config TEXT NOT NULL
                 );
                 INSERT INTO plans(id, name, config) VALUES(1, 'My backup',
                     COALESCE((SELECT value FROM settings WHERE key = 'app'), '{}'));
                 ALTER TABLE backup_runs ADD COLUMN plan_id INTEGER NOT NULL DEFAULT 1;
                 CREATE TABLE sources_4(
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     plan_id INTEGER NOT NULL,
                     path TEXT NOT NULL,
                     created_at INTEGER NOT NULL,
                     UNIQUE(plan_id, path)
                 );
                 INSERT INTO sources_4 SELECT id, 1, path, created_at FROM sources;
                 DROP TABLE sources;
                 ALTER TABLE sources_4 RENAME TO sources;
                 CREATE TABLE exclusions_4(
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     plan_id INTEGER NOT NULL,
                     pattern TEXT NOT NULL,
                     created_at INTEGER NOT NULL,
                     UNIQUE(plan_id, pattern)
                 );
                 INSERT INTO exclusions_4 SELECT id, 1, pattern, created_at FROM exclusions;
                 DROP TABLE exclusions;
                 ALTER TABLE exclusions_4 RENAME TO exclusions;
                 PRAGMA user_version = 4;",
            )?;
            tx.commit()?;
        }
        // Not a new schema version: earlier releases simply don't read it, and
        // can still open the database.
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS freed(
                 kind TEXT NOT NULL,
                 id INTEGER NOT NULL,
                 name TEXT NOT NULL
             );",
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Work on another plan from here on.
    pub fn set_plan(&mut self, id: i64) -> Result<()> {
        let found: Option<i64> = self
            .conn
            .query_row("SELECT id FROM plans WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        self.plan = found.ok_or(StoreError::NotFound)?;
        Ok(())
    }

    pub fn plan(&self) -> i64 {
        self.plan
    }

    pub fn plans(&self) -> Result<Vec<Plan>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM plans ORDER BY id ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(Plan {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn settings_of_app(&self) -> Result<AppConfig> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM settings WHERE key = 'app'", [], |row| {
                row.get(0)
            })
            .optional()?;
        match raw {
            Some(raw) => Ok(serde_json::from_str(&raw)?),
            None => Ok(AppConfig::default()),
        }
    }

    fn parts_of(&self, plan: i64) -> Result<PlanParts> {
        let raw: String =
            self.conn
                .query_row("SELECT config FROM plans WHERE id = ?1", [plan], |row| {
                    row.get(0)
                })?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// The app's settings with those of the current plan.
    pub fn load_config(&self) -> Result<AppConfig> {
        let mut config = self.settings_of_app()?;
        let parts = self.parts_of(self.plan)?;
        config.backup = parts.backup;
        config.upload = parts.upload;
        config.schedule = parts.schedule;
        Ok(config)
    }

    /// Whether `save_config` would accept this, so that nothing is moved or
    /// renamed on disk for settings that are then refused.
    pub fn check_config(&self, config: &AppConfig) -> Result<()> {
        config.validate()?;
        // Old backups are found by name, so two plans must not share one.
        for other in self.plans()? {
            if other.id == self.plan {
                continue;
            }
            let theirs = self.parts_of(other.id)?;
            let same = |a: &str, b: &str| {
                strip_archive_extensions(a.trim()).to_lowercase()
                    == strip_archive_extensions(b.trim()).to_lowercase()
            };
            if same(&config.backup.archive_name, &theirs.backup.archive_name)
                || same(&config.upload.remote_name, &theirs.upload.remote_name)
            {
                return Err(StoreError::Core(CoreError::InvalidConfig(format!(
                    "the plan \"{}\" already uses this backup name",
                    other.name
                ))));
            }
        }
        Ok(())
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        self.check_config(config)?;
        let parts = PlanParts {
            backup: config.backup.clone(),
            upload: config.upload.clone(),
            schedule: config.schedule.clone(),
        };
        self.conn.execute(
            "UPDATE plans SET config = ?2 WHERE id = ?1",
            params![self.plan, serde_json::to_string(&parts)?],
        )?;
        self.conn.execute(
            "INSERT INTO settings(key, value) VALUES('app', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![serde_json::to_string(config)?],
        )?;
        Ok(())
    }

    /// Add a plan. With `copy_of`, it starts with that plan's files, options
    /// and destinations. Either way it gets its own backup name and no
    /// schedule.
    pub fn create_plan(&self, name: &str, copy_of: Option<i64>) -> Result<i64> {
        let name = plan_name(name)?;
        let mut parts = match copy_of {
            Some(id) => self.parts_of(id)?,
            None => PlanParts::default(),
        };
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO plans(name, config) VALUES(?1, '{}')",
            params![name],
        )?;
        let id = tx.last_insert_rowid();
        let mut taken = Vec::new();
        for other in self.plans()? {
            if other.id != id {
                let theirs = self.parts_of(other.id)?;
                taken.push(theirs.backup.archive_name.to_lowercase());
                taken.push(theirs.upload.remote_name.to_lowercase());
            }
        }
        let wanted = if validate_archive_name(&name).is_ok() {
            strip_archive_extensions(&name)
        } else {
            format!("Backup {id}")
        };
        let mut file = wanted.clone();
        let mut number = 2;
        while taken.contains(&file.to_lowercase()) {
            file = format!("{wanted} {number}");
            number += 1;
        }
        parts.backup.archive_name = file.clone();
        parts.upload.remote_name = file;
        parts.schedule.enabled = false;
        tx.execute(
            "UPDATE plans SET config = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&parts)?],
        )?;
        if let Some(from) = copy_of {
            for (table, column) in [("sources", "path"), ("exclusions", "pattern")] {
                tx.execute(
                    &format!(
                        "INSERT INTO {table}(plan_id, {column}, created_at)
                         SELECT ?1, {column}, created_at FROM {table}
                         WHERE plan_id = ?2 ORDER BY id"
                    ),
                    params![id, from],
                )?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn rename_plan(&self, id: i64, name: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE plans SET name = ?2 WHERE id = ?1",
            params![id, plan_name(name)?],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Remove a plan and its lists. Its backup files and history stay. The
    /// last plan can't be removed.
    pub fn delete_plan(&self, id: i64) -> Result<()> {
        if self.plans()?.len() <= 1 {
            return Err(StoreError::Core(CoreError::InvalidConfig(
                "the only plan can't be deleted".into(),
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM sources WHERE plan_id = ?1", [id])?;
        tx.execute("DELETE FROM exclusions WHERE plan_id = ?1", [id])?;
        tx.execute("DELETE FROM plans WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_sources(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM sources WHERE plan_id = ?1 ORDER BY id ASC")?;
        let rows = stmt.query_map([self.plan], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<Vec<String>, _>>()?)
    }

    pub fn add_source(&self, path: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO sources(plan_id, path, created_at) VALUES(?1, ?2, ?3)",
            params![self.plan, path, TimestampMs::now().0],
        )?;
        Ok(changed > 0)
    }

    pub fn remove_source(&self, path: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM sources WHERE plan_id = ?1 AND path = ?2",
            params![self.plan, path],
        )? > 0)
    }

    pub fn clear_sources(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM sources WHERE plan_id = ?1", [self.plan])?;
        Ok(())
    }

    pub fn list_exclusions(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pattern FROM exclusions WHERE plan_id = ?1 ORDER BY id ASC")?;
        let rows = stmt.query_map([self.plan], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn add_exclusion(&self, pattern: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO exclusions(plan_id, pattern, created_at) VALUES(?1, ?2, ?3)",
            params![self.plan, pattern, TimestampMs::now().0],
        )?;
        Ok(changed > 0)
    }

    /// Change a pattern where it stands, since the order matters for `!`. A
    /// change to one that is already listed just drops the old one.
    pub fn replace_exclusion(&self, old: &str, new: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE OR IGNORE exclusions SET pattern = ?3 WHERE plan_id = ?1 AND pattern = ?2",
            params![self.plan, old, new],
        )?;
        if changed > 0 {
            return Ok(true);
        }
        if self.list_exclusions()?.iter().any(|listed| listed == new) {
            self.remove_exclusion(old)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn remove_exclusion(&self, pattern: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM exclusions WHERE plan_id = ?1 AND pattern = ?2",
            params![self.plan, pattern],
        )? > 0)
    }

    pub fn clear_exclusions(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM exclusions WHERE plan_id = ?1", [self.plan])?;
        Ok(())
    }

    pub fn list_connectors(&self) -> Result<Vec<ConnectorRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, enabled, settings_json, updated_at
             FROM connectors ORDER BY kind ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let raw: String = row.get(3)?;
            let settings = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
            Ok(ConnectorRecord {
                id: row.get(0)?,
                kind: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                settings,
                updated_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_connector(&self, id: &str) -> Result<Option<ConnectorRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, kind, enabled, settings_json, updated_at
                 FROM connectors WHERE id = ?1",
                params![id],
                |row| {
                    let raw: String = row.get(3)?;
                    let settings = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
                    Ok(ConnectorRecord {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        enabled: row.get::<_, i64>(2)? != 0,
                        settings,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_connector(
        &self,
        id: &str,
        kind: &str,
        enabled: bool,
        settings: &serde_json::Value,
    ) -> Result<()> {
        let raw = serde_json::to_string(settings)?;
        self.conn.execute(
            "INSERT INTO connectors(id, kind, enabled, settings_json, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                enabled = excluded.enabled,
                settings_json = excluded.settings_json,
                updated_at = excluded.updated_at",
            params![id, kind, enabled as i64, raw, TimestampMs::now().0],
        )?;
        Ok(())
    }

    pub fn delete_connector(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM connectors WHERE id = ?1", params![id])?
            > 0)
    }

    /// Mark runs left in the running state by a crash or forced exit.
    pub fn recover_interrupted_runs(&self) -> Result<usize> {
        let now = TimestampMs::now().0;
        self.conn.execute(
            "UPDATE transfers
             SET status = 'interrupted',
                 finished_at = COALESCE(finished_at, ?1),
                 error = COALESCE(error, 'The app closed before this copy finished.')
             WHERE status = 'running'",
            params![now],
        )?;
        Ok(self.conn.execute(
            "UPDATE backup_runs
             SET status = 'interrupted',
                 finished_at = COALESCE(finished_at, ?1),
                 error = COALESCE(error, 'The app closed before this backup finished.')
             WHERE status = 'running'",
            params![now],
        )?)
    }

    pub fn begin_backup(&self, started_at: i64, format: &str, archive_path: &Path) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO backup_runs(plan_id, started_at, status, format, archive_path)
             VALUES(?4, ?1, 'running', ?2, ?3)",
            params![
                started_at,
                format,
                archive_path.to_string_lossy(),
                self.plan
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_backup(&self, id: i64, finish: &FinishBackup) -> Result<()> {
        // The full count is kept, however long the list is.
        let listed = &finish.skipped[..finish.skipped.len().min(SKIPPED_LISTED)];
        let skipped = serde_json::to_string(listed)?;
        let changed = self.conn.execute(
            "UPDATE backup_runs SET
                finished_at = ?2,
                status = ?3,
                total_files = ?4,
                backed_up_files = ?5,
                skipped_files_count = ?6,
                bytes_total = ?7,
                bytes_processed = ?8,
                archive_bytes = ?9,
                duration_ms = ?10,
                error = ?11,
                skipped_json = ?12,
                preload_hit_files = ?13,
                preload_hit_bytes = ?14
             WHERE id = ?1",
            params![
                id,
                finish.finished_at,
                finish.status.as_str(),
                finish.total_files as i64,
                finish.backed_up_files as i64,
                finish.skipped.len() as i64,
                finish.bytes_total as i64,
                finish.bytes_processed as i64,
                finish.archive_bytes as i64,
                finish.duration_ms as i64,
                finish.error,
                skipped,
                finish.preload_hit_files as i64,
                finish.preload_hit_bytes as i64,
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        self.conn.execute(
            &format!(
                "UPDATE backup_runs SET skipped_json = '[]'
                 WHERE skipped_json <> '[]' AND id NOT IN
                 (SELECT id FROM backup_runs WHERE skipped_json <> '[]'
                  ORDER BY id DESC LIMIT {SKIPPED_LISTS_KEPT})"
            ),
            [],
        )?;
        for table in ["backup_runs", "transfers"] {
            self.conn.execute(
                &format!(
                    "DELETE FROM {table} WHERE id NOT IN
                     (SELECT id FROM {table} ORDER BY id DESC LIMIT {HISTORY_KEPT})"
                ),
                [],
            )?;
        }
        self.forget_freed()?;
        Ok(())
    }

    /// Backup files the app has made, newest first, cleared history included.
    pub fn archive_paths(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare(
            "SELECT archive_path FROM backup_runs
             WHERE status = 'success' AND archive_path IS NOT NULL AND plan_id = ?1
             ORDER BY started_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([self.plan], |row| row.get::<_, String>(0))?;
        Ok(rows
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(PathBuf::from)
            .collect())
    }

    pub fn list_backups(&self, limit: usize, filter: HistoryFilter) -> Result<Vec<BackupRun>> {
        self.list_backups_from(0, limit, filter)
    }

    pub fn count_backups(&self, filter: HistoryFilter) -> Result<usize> {
        let sql = format!("SELECT COUNT(*) FROM backup_runs {}", run_clause(filter));
        let count: i64 = self.conn.query_row(&sql, [], |row| row.get(0))?;
        Ok(count as usize)
    }

    /// Newest first, leaving out the first `skip`.
    pub fn list_backups_from(
        &self,
        skip: usize,
        limit: usize,
        filter: HistoryFilter,
    ) -> Result<Vec<BackupRun>> {
        let status_clause = run_clause(filter);
        let sql = format!(
            "SELECT id, started_at, finished_at, status, format, archive_path,
                    total_files, backed_up_files, skipped_files_count,
                    bytes_total, bytes_processed, archive_bytes, duration_ms,
                    error, skipped_json, preload_hit_files, preload_hit_bytes, plan_id,
                    (SELECT group_concat(name, char(10)) FROM freed
                     WHERE kind = 'backup' AND freed.id = backup_runs.id)
             FROM backup_runs {status_clause}
             ORDER BY started_at DESC, id DESC LIMIT ?1 OFFSET ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit as i64, skip as i64], map_backup_run)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// The current plan's newest run that History lists, however many runs
    /// other plans have had since.
    pub fn latest_backup(&self, filter: HistoryFilter) -> Result<Option<BackupRun>> {
        let sql = format!(
            "SELECT id FROM backup_runs {} AND plan_id = ?1
             ORDER BY started_at DESC, id DESC LIMIT 1",
            run_clause(filter)
        );
        let id: Option<i64> = self
            .conn
            .query_row(&sql, [self.plan], |row| row.get(0))
            .optional()?;
        match id {
            Some(id) => self.get_backup(id),
            None => Ok(None),
        }
    }

    pub fn get_backup(&self, id: i64) -> Result<Option<BackupRun>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, started_at, finished_at, status, format, archive_path,
                        total_files, backed_up_files, skipped_files_count,
                        bytes_total, bytes_processed, archive_bytes, duration_ms,
                        error, skipped_json, preload_hit_files, preload_hit_bytes, plan_id,
                    (SELECT group_concat(name, char(10)) FROM freed
                     WHERE kind = 'backup' AND freed.id = backup_runs.id)
                 FROM backup_runs WHERE id = ?1",
                params![id],
                map_backup_run,
            )
            .optional()?)
    }

    pub fn clear_backup_history(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM transfers", [])?;
        // Runs whose backup file is still there are only hidden, so that the
        // number of backups kept still counts them.
        let present: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT id, archive_path FROM backup_runs
                 WHERE status = 'success' AND archive_path IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|(_, path)| Path::new(path).is_file())
                .map(|(id, _)| id)
                .collect()
        };
        tx.execute("UPDATE backup_runs SET hidden = 1", [])?;
        for id in &present {
            tx.execute(
                "UPDATE backup_runs SET hidden = 2, skipped_json = '[]' WHERE id = ?1",
                params![id],
            )?;
        }
        tx.execute("DELETE FROM backup_runs WHERE hidden = 1", [])?;
        tx.execute("UPDATE backup_runs SET hidden = 1 WHERE hidden = 2", [])?;
        tx.commit()?;
        self.forget_freed()?;
        Ok(())
    }

    pub fn clear_transfers(&self) -> Result<()> {
        self.conn.execute("DELETE FROM transfers", [])?;
        self.forget_freed()
    }

    pub fn begin_transfer(
        &self,
        backup_run_id: Option<i64>,
        connector_id: &str,
        source_path: &Path,
        remote_name: &str,
        bytes_total: u64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO transfers(backup_run_id, connector_id, started_at, status,
                                   source_path, remote_name, bytes_total)
             VALUES(?1, ?2, ?3, 'running', ?4, ?5, ?6)",
            params![
                backup_run_id,
                connector_id,
                TimestampMs::now().0,
                source_path.to_string_lossy(),
                remote_name,
                bytes_total as i64
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Note that `name` was deleted to make room for a backup run or a copy.
    pub fn note_freed(&self, what: Freed, id: i64, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO freed(kind, id, name) VALUES(?1, ?2, ?3)",
            params![what.as_str(), id, name],
        )?;
        Ok(())
    }

    /// Drop the notes of runs and copies that are gone.
    fn forget_freed(&self) -> Result<()> {
        self.conn.execute_batch(
            "DELETE FROM freed WHERE
                 (kind = 'backup' AND id NOT IN (SELECT id FROM backup_runs)) OR
                 (kind = 'copy' AND id NOT IN (SELECT id FROM transfers));",
        )?;
        Ok(())
    }

    pub fn finish_transfer(&self, id: i64, finish: &FinishTransfer) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE transfers SET
                finished_at = ?2, status = ?3, remote_id = ?4, remote_url = ?5,
                bytes_sent = ?6, duration_ms = ?7, error = ?8
             WHERE id = ?1",
            params![
                id,
                finish.finished_at,
                finish.status.as_str(),
                finish.remote_id,
                finish.remote_url,
                finish.bytes_sent as i64,
                finish.duration_ms as i64,
                finish.error
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    pub fn set_transfer_account(&self, id: i64, account: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE transfers SET account = ?2 WHERE id = ?1",
            params![id, account],
        )?;
        Ok(())
    }

    pub fn list_transfers(&self, limit: usize) -> Result<Vec<TransferRecord>> {
        self.list_transfers_filtered(limit, HistoryFilter::All)
    }

    /// "Failed" includes cancelled and interrupted uploads, like backup runs.
    pub fn list_transfers_filtered(
        &self,
        limit: usize,
        filter: HistoryFilter,
    ) -> Result<Vec<TransferRecord>> {
        self.list_transfers_from(0, limit, filter)
    }

    pub fn count_transfers(&self, filter: HistoryFilter) -> Result<usize> {
        let condition = transfer_condition(filter);
        let sql = format!("SELECT COUNT(*) FROM transfers WHERE {condition}");
        let count: i64 = self.conn.query_row(&sql, [], |row| row.get(0))?;
        Ok(count as usize)
    }

    pub fn list_transfers_from(
        &self,
        skip: usize,
        limit: usize,
        filter: HistoryFilter,
    ) -> Result<Vec<TransferRecord>> {
        let condition = transfer_condition(filter);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, backup_run_id, connector_id, started_at, finished_at, status,
                    source_path, remote_name, remote_id, remote_url,
                    bytes_total, bytes_sent, duration_ms, error, account,
                    (SELECT group_concat(name, char(10)) FROM freed
                     WHERE kind = 'copy' AND freed.id = transfers.id)
             FROM transfers WHERE {condition} ORDER BY started_at DESC, id DESC LIMIT ?1 OFFSET ?2"
        ))?;
        let rows = stmt.query_map(params![limit as i64, skip as i64], map_transfer)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

fn run_clause(filter: HistoryFilter) -> &'static str {
    match filter {
        HistoryFilter::All => "WHERE hidden = 0",
        HistoryFilter::Success => "WHERE hidden = 0 AND status = 'success'",
        HistoryFilter::Failed => {
            "WHERE hidden = 0 AND status IN ('failed', 'cancelled', 'interrupted')"
        }
    }
}

fn transfer_condition(filter: HistoryFilter) -> &'static str {
    match filter {
        HistoryFilter::All => "1",
        HistoryFilter::Success => "status = 'success'",
        HistoryFilter::Failed => "status NOT IN ('success', 'running')",
    }
}

/// A plan's name as it is kept.
fn plan_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(StoreError::Core(CoreError::InvalidConfig(
            "give the plan a name of up to 40 letters".into(),
        )));
    }
    Ok(name.to_string())
}

fn map_backup_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<BackupRun> {
    let status: String = row.get(3)?;
    let skipped_raw: String = row.get(14)?;
    let skipped = serde_json::from_str(&skipped_raw).unwrap_or_default();
    Ok(BackupRun {
        id: row.get(0)?,
        started_at: row.get(1)?,
        finished_at: row.get(2)?,
        status: RunStatus::parse(&status),
        format: row.get(4)?,
        archive_path: row.get(5)?,
        total_files: row.get::<_, i64>(6)? as u64,
        backed_up_files: row.get::<_, i64>(7)? as u64,
        skipped_files_count: row.get::<_, i64>(8)? as u64,
        bytes_total: row.get::<_, i64>(9)? as u64,
        bytes_processed: row.get::<_, i64>(10)? as u64,
        archive_bytes: row.get::<_, i64>(11)? as u64,
        duration_ms: row.get::<_, i64>(12)? as u64,
        error: row.get(13)?,
        skipped,
        preload_hit_files: row.get::<_, i64>(15)? as u64,
        preload_hit_bytes: row.get::<_, i64>(16)? as u64,
        plan_id: row.get(17)?,
        freed: names(row.get(18)?),
    })
}

fn names(joined: Option<String>) -> Vec<String> {
    joined.map_or_else(Vec::new, |text| text.lines().map(str::to_string).collect())
}

fn map_transfer(row: &rusqlite::Row<'_>) -> rusqlite::Result<TransferRecord> {
    let status: String = row.get(5)?;
    Ok(TransferRecord {
        id: row.get(0)?,
        backup_run_id: row.get(1)?,
        connector_id: row.get(2)?,
        started_at: row.get(3)?,
        finished_at: row.get(4)?,
        status: RunStatus::parse(&status),
        source_path: row.get(6)?,
        remote_name: row.get(7)?,
        remote_id: row.get(8)?,
        remote_url: row.get(9)?,
        bytes_total: row.get::<_, i64>(10)? as u64,
        bytes_sent: row.get::<_, i64>(11)? as u64,
        duration_ms: row.get::<_, i64>(12)? as u64,
        error: row.get(13)?,
        account: row.get(14)?,
        freed: names(row.get(15)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_1_database_gains_the_account_column_and_filters_uploads() {
        let dir = std::env::temp_dir().join(format!("backitup-v1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v1.db");
        let _ = std::fs::remove_file(&path);
        {
            let store = Store::open(&path).unwrap();
            store
                .conn
                .execute_batch(
                    "ALTER TABLE transfers DROP COLUMN account;
                     ALTER TABLE backup_runs DROP COLUMN hidden;
                     ALTER TABLE backup_runs DROP COLUMN plan_id;
                     DROP TABLE plans;
                     PRAGMA user_version = 1;",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let id = store
            .begin_transfer(None, "local-folder", Path::new("a.zip"), "a.zip", 1)
            .unwrap();
        store
            .set_transfer_account(id, "person@example.com")
            .unwrap();
        let all = store.list_transfers(10).unwrap();
        assert_eq!(all[0].account.as_deref(), Some("person@example.com"));
        for filter in [HistoryFilter::Success, HistoryFilter::Failed] {
            assert!(store
                .list_transfers_filtered(10, filter)
                .unwrap()
                .is_empty());
        }
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_plan_has_its_own_files_options_and_history() {
        let mut store = Store::open_in_memory().unwrap();
        let first = store.plan();
        let mut config = AppConfig::default();
        config.backup.archive_name = "Laptop".into();
        config.upload.remote_name = "Laptop".into();
        config.schedule.enabled = true;
        store.save_config(&config).unwrap();
        store.add_source("C:/a").unwrap();
        store.add_exclusion("*.tmp").unwrap();
        store.begin_backup(1, "zip", Path::new("a.zip")).unwrap();

        let copy = store.create_plan("Photos", Some(first)).unwrap();
        store.set_plan(copy).unwrap();
        assert_eq!(store.list_sources().unwrap(), ["C:/a"]);
        assert_eq!(store.list_exclusions().unwrap(), ["*.tmp"]);
        let theirs = store.load_config().unwrap();
        assert_eq!(theirs.backup.archive_name, "Photos");
        assert!(!theirs.schedule.enabled, "a copy doesn't run on its own");
        store.clear_sources().unwrap();
        store.add_source("C:/b").unwrap();

        // A name another plan uses would mix up their old backups.
        let mut clash = theirs.clone();
        clash.backup.archive_name = "laptop.zip".into();
        assert!(store.save_config(&clash).is_err());
        let same_name = store.create_plan("Photos", None).unwrap();
        store.set_plan(same_name).unwrap();
        assert_eq!(store.load_config().unwrap().backup.archive_name, "Photos 2");

        store.set_plan(first).unwrap();
        assert_eq!(store.list_sources().unwrap(), ["C:/a"]);
        assert_eq!(store.load_config().unwrap().backup.archive_name, "Laptop");

        let latest = |store: &Store| store.latest_backup(HistoryFilter::All).unwrap();
        assert_eq!(latest(&store).unwrap().plan_id, first);
        store.set_plan(copy).unwrap();
        assert!(latest(&store).is_none(), "it has not run");
        store.set_plan(first).unwrap();

        store.delete_plan(copy).unwrap();
        store.delete_plan(same_name).unwrap();
        assert!(store.delete_plan(first).is_err(), "the last one stays");
        assert!(store.set_plan(copy).is_err());
        assert_eq!(
            store.list_backups(10, HistoryFilter::All).unwrap()[0].plan_id,
            first
        );
    }

    #[test]
    fn what_was_deleted_for_room_shows_until_history_is_cleared() {
        let store = Store::open_in_memory().unwrap();
        let run = store.begin_backup(1, "zip", Path::new("a.zip")).unwrap();
        let copy = store
            .begin_transfer(None, "google-drive", Path::new("a.zip"), "a.zip", 1)
            .unwrap();
        store.note_freed(Freed::Backup, run, "old.zip").unwrap();
        store.note_freed(Freed::Backup, run, "older.zip").unwrap();
        store.note_freed(Freed::Copy, copy, "far.zip").unwrap();
        let runs = store.list_backups(5, HistoryFilter::All).unwrap();
        assert_eq!(runs[0].freed, ["old.zip", "older.zip"]);
        assert_eq!(store.list_transfers(5).unwrap()[0].freed, ["far.zip"]);

        store.clear_backup_history().unwrap();
        let left: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM freed", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn config_round_trips_in_sqlite() {
        let store = Store::open_in_memory().unwrap();
        let mut config = AppConfig::default();
        config.backup.archive_name = "Laptop".into();
        config.backup.allow_file_preload = true;
        config.backup.preload_cache_gb = 2.5;
        store.save_config(&config).unwrap();
        assert_eq!(store.load_config().unwrap(), config);
    }

    #[test]
    fn sources_and_exclusions_are_unique() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.add_source("D:\\data").unwrap());
        assert!(!store.add_source("D:\\data").unwrap());
        assert_eq!(store.list_sources().unwrap(), vec!["D:\\data"]);
        store.add_exclusion("*.tmp").unwrap();
        store.add_exclusion("*.tmp").unwrap();
        assert_eq!(store.list_exclusions().unwrap(), vec!["*.tmp"]);
        assert!(store.remove_exclusion("*.tmp").unwrap());
        assert!(store.list_exclusions().unwrap().is_empty());
    }

    #[test]
    fn a_changed_exclusion_keeps_its_place() {
        let store = Store::open_in_memory().unwrap();
        for pattern in ["a", "b", "c"] {
            store.add_exclusion(pattern).unwrap();
        }
        assert!(store.replace_exclusion("b", "B2").unwrap());
        assert_eq!(store.list_exclusions().unwrap(), ["a", "B2", "c"]);
        assert!(store.replace_exclusion("B2", "c").unwrap());
        assert_eq!(store.list_exclusions().unwrap(), ["a", "c"]);
        assert!(store.replace_exclusion("a", "a").unwrap());
        assert!(!store.replace_exclusion("missing", "x").unwrap());
    }

    #[test]
    fn backup_history_records_stats_and_recover_interrupted() {
        let store = Store::open_in_memory().unwrap();
        let id = store
            .begin_backup(1_000, "zip", Path::new("D:\\out\\backup.zip"))
            .unwrap();
        assert_eq!(store.recover_interrupted_runs().unwrap(), 1);
        let run = store.get_backup(id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Interrupted);
        let id2 = store
            .begin_backup(2_000, "zip", Path::new("D:\\out\\backup.zip"))
            .unwrap();
        store
            .finish_backup(
                id2,
                &FinishBackup {
                    finished_at: 3_500,
                    status: RunStatus::Success,
                    total_files: 10,
                    backed_up_files: 9,
                    bytes_total: 100,
                    bytes_processed: 90,
                    archive_bytes: 42,
                    duration_ms: 1_500,
                    skipped: vec![SkippedPath {
                        path: "D:\\data\\locked.txt".into(),
                        reason: "access denied".into(),
                    }],
                    preload_hit_files: 3,
                    preload_hit_bytes: 30,
                    ..Default::default()
                },
            )
            .unwrap();
        let passed = store.list_backups(10, HistoryFilter::Success).unwrap();
        assert_eq!(passed.len(), 1);
        assert_eq!(passed[0].preload_hit_files, 3);
        assert_eq!(passed[0].skipped.len(), 1);
        assert_eq!(
            store.list_backups(10, HistoryFilter::Failed).unwrap().len(),
            1
        );
    }

    #[test]
    fn transfers_link_to_backups() {
        let store = Store::open_in_memory().unwrap();
        let backup_id = store
            .begin_backup(100, "zip", Path::new("D:\\out\\backup.zip"))
            .unwrap();
        let id = store
            .begin_transfer(
                Some(backup_id),
                "local-folder",
                Path::new("D:\\out\\backup.zip"),
                "backup.zip",
                99,
            )
            .unwrap();
        store
            .finish_transfer(
                id,
                &FinishTransfer {
                    finished_at: 200,
                    status: RunStatus::Success,
                    bytes_sent: 99,
                    duration_ms: 100,
                    ..Default::default()
                },
            )
            .unwrap();
        let transfers = store.list_transfers(10).unwrap();
        assert_eq!(transfers[0].backup_run_id, Some(backup_id));
        store.clear_backup_history().unwrap();
        assert!(store
            .list_backups(10, HistoryFilter::All)
            .unwrap()
            .is_empty());
        assert!(store.list_transfers(10).unwrap().is_empty());
    }
}

#[cfg(test)]
mod growth_tests {
    use super::*;

    #[test]
    fn history_stops_growing() {
        let store = Store::open_in_memory().unwrap();
        for at in 0..HISTORY_KEPT + 5 {
            store
                .begin_backup(at as i64, "zip", Path::new("a.zip"))
                .unwrap();
        }
        let last = store
            .begin_backup(9_999, "zip", Path::new("a.zip"))
            .unwrap();
        let skipped = SkippedPath {
            path: "x".into(),
            reason: "locked".into(),
        };
        store
            .finish_backup(
                last,
                &FinishBackup {
                    finished_at: 10_000,
                    status: RunStatus::Success,
                    total_files: 0,
                    backed_up_files: 0,
                    bytes_total: 0,
                    bytes_processed: 0,
                    archive_bytes: 0,
                    duration_ms: 0,
                    skipped: vec![skipped; SKIPPED_LISTED + 50],
                    error: None,
                    preload_hit_files: 0,
                    preload_hit_bytes: 0,
                },
            )
            .unwrap();
        let all = store.list_backups(10_000, HistoryFilter::All).unwrap();
        assert_eq!(all.len(), HISTORY_KEPT);
        assert_eq!(
            store.count_backups(HistoryFilter::All).unwrap(),
            HISTORY_KEPT
        );
        let second = store.list_backups_from(25, 25, HistoryFilter::All).unwrap();
        assert_eq!(second.len(), 25);
        assert_eq!(second[0].id, all[25].id);
        let last = store
            .list_backups_from(HISTORY_KEPT - 3, 25, HistoryFilter::All)
            .unwrap();
        assert_eq!(last.len(), 3);
        assert_eq!(all[0].skipped.len(), SKIPPED_LISTED);
        assert_eq!(all[0].skipped_files_count, SKIPPED_LISTED as u64 + 50);
    }
}
