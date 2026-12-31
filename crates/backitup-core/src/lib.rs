//! Domain types shared by the engine, store, service, CLI and desktop app.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "BackItUp";
pub const DEFAULT_ARCHIVE_NAME: &str = "BackItUp Backup";
pub const DATABASE_FILE: &str = "backitup.db";
pub const SCHEMA_VERSION: i64 = 4;
/// Upper bound for retained snapshots per archive name. One means the
/// historical single-file overwrite behaviour.
pub const MAX_KEEP_SNAPSHOTS: u32 = 1000;
/// The most times a day one plan can run: Windows allows a task this many.
pub const MAX_TIMES: usize = 48;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid archive name: {0}")]
    InvalidArchiveName(String),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid archive path")]
    InvalidArchivePath,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArchiveFormat {
    /// Standard ZIP archive with per-entry deflate compression.
    #[default]
    Zip,
    /// POSIX tar stream compressed with Zstandard.
    TarZst,
}

impl ArchiveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarZst => "tar.zst",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::TarZst => "TAR.ZST",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Zip => "Opens anywhere. Fast to browse and extract.",
            Self::TarZst => "Better compression for large backups. Needs Zstandard to inspect.",
        }
    }

    pub fn from_legacy(value: i64) -> Self {
        match value {
            1 => Self::TarZst,
            _ => Self::Zip,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompressionLevel {
    /// Stored / minimum. This is the default so backups stay fast.
    #[default]
    None,
    Fast,
    Normal,
    High,
}

impl CompressionLevel {
    pub const ALL: [Self; 4] = [Self::None, Self::Fast, Self::Normal, Self::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Fast => "Fast",
            Self::Normal => "Normal",
            Self::High => "High",
        }
    }

    /// ZIP deflate level. `None` stores entries without compression.
    pub fn zip_level(self) -> Option<i64> {
        match self {
            Self::None => None,
            Self::Fast => Some(1),
            Self::Normal => Some(6),
            Self::High => Some(9),
        }
    }

    /// Zstandard levels chosen to mirror the original application's mapping.
    pub fn zstd_level(self) -> i32 {
        match self {
            Self::None => -7,
            Self::Fast => 2,
            Self::Normal => 7,
            Self::High => 22,
        }
    }

    pub fn from_legacy(value: i64) -> Self {
        match value {
            0 => Self::None,
            1 => Self::Fast,
            9 => Self::High,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
}

/// What draws the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsApi {
    #[default]
    OpenGl,
    /// Draws on the built-in graphics chip where there is one.
    DirectX,
}

impl GraphicsApi {
    pub const ALL: [Self; 2] = [Self::OpenGl, Self::DirectX];

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenGl => "OpenGL",
            Self::DirectX => "DirectX",
        }
    }
}

/// Window backdrop materials exposed by the desktop UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowMaterial {
    /// Windows 11 Mica: the desktop wallpaper, softly tinted. Settings saved
    /// by earlier versions as `mica-alt` load as this.
    #[default]
    #[serde(alias = "mica-alt")]
    Mica,
    /// Windows 11 Acrylic: a tinted blur of whatever is behind the window.
    Acrylic,
    /// The same blur with a much thinner tint, so more shows through.
    Glass,
    /// An opaque window.
    Solid,
}

impl WindowMaterial {
    pub const ALL: [Self; 4] = [Self::Acrylic, Self::Mica, Self::Glass, Self::Solid];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mica => "Mica",
            Self::Acrylic => "Acrylic",
            Self::Glass => "Glass",
            Self::Solid => "Solid",
        }
    }
}

/// What to do when a backup runs out of space while writing, and older
/// snapshots of the same archive base are available to reclaim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskFullPolicy {
    /// Leave every existing archive intact and report the failed run.
    #[default]
    Fail,
    /// Remove the oldest retained snapshot(s) only after a write actually
    /// fails with a storage-full error, then retry; never pre-emptively.
    DeleteOldest,
}

impl DiskFullPolicy {
    pub const ALL: [Self; 2] = [Self::Fail, Self::DeleteOldest];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fail => "Fail current backup",
            Self::DeleteOldest => "Delete oldest snapshot",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HookConfig {
    pub program: String,
    pub args: String,
}

impl HookConfig {
    pub fn is_configured(&self) -> bool {
        !self.program.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupConfig {
    pub save_location: PathBuf,
    pub archive_name: String,
    pub format: ArchiveFormat,
    pub compression: CompressionLevel,
    pub skip_files_on_error: bool,
    pub allow_file_preload: bool,
    pub preload_cache_gb: f64,
    /// Respect the repository's `.gitignore` hierarchy and `.git/info/exclude`
    /// while walking folders. Explicit selected files are still included.
    pub respect_gitignore: bool,
    /// Number of successful snapshots to keep for this archive base. `1`
    /// overwrites one fixed name, matching the pre-snapshot behaviour.
    pub keep_snapshots: u32,
    /// Action to take if writing an archive or its encrypted container fails
    /// because storage is full.
    pub on_disk_full: DiskFullPolicy,
    /// Wrap finished archives in a password-encrypted age container.
    pub encrypt: bool,
    pub on_success: HookConfig,
    pub on_failure: HookConfig,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            save_location: default_downloads_dir(),
            archive_name: DEFAULT_ARCHIVE_NAME.to_string(),
            format: ArchiveFormat::Zip,
            compression: CompressionLevel::None,
            skip_files_on_error: false,
            allow_file_preload: false,
            preload_cache_gb: 1.0,
            respect_gitignore: false,
            keep_snapshots: 1,
            on_disk_full: DiskFullPolicy::Fail,
            encrypt: false,
            on_success: HookConfig::default(),
            on_failure: HookConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub theme: ThemePreference,
    pub window_material: WindowMaterial,
    /// Show Windows notifications for backup/upload start, completion and
    /// failure. Defaults to the old app's enabled-by-default behaviour.
    pub allow_notifications: bool,
    /// Open the result folder and exit after a successful compress or extract
    /// started in the app (the old "Close Zip/Unzip window" option).
    pub close_after_archive_task: bool,
    /// Which of the two to try first. The other is the fallback.
    pub graphics: GraphicsApi,
    /// The first-run guide has been finished or skipped.
    pub guide_seen: bool,
    /// Take the button that replays the guide out of the sidebar.
    pub hide_guide_button: bool,
    /// Look for a newer release when the app starts.
    pub check_updates: bool,
    /// GitHub `owner/name` that publishes releases. Empty uses the repository
    /// the program was built from, if any.
    pub update_repo: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            theme: ThemePreference::Dark,
            window_material: WindowMaterial::Mica,
            allow_notifications: true,
            close_after_archive_task: false,
            graphics: GraphicsApi::OpenGl,
            guide_seen: false,
            hide_guide_button: false,
            check_updates: true,
            update_repo: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleConfig {
    pub enabled: bool,
    /// Local time of day in minutes since midnight (0..=1439).
    pub time_minutes: u16,
    /// Other times of day the same backup also runs.
    pub more_times: Vec<u16>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            time_minutes: 0,
            more_times: Vec::new(),
        }
    }
}

impl ScheduleConfig {
    pub fn check(&self) -> Result<(), CoreError> {
        let times = self.times();
        if times.iter().any(|time| *time >= 24 * 60) {
            return Err(CoreError::InvalidConfig(
                "scheduled time must be within a day".into(),
            ));
        }
        if times.len() > MAX_TIMES {
            return Err(CoreError::InvalidConfig(format!(
                "a plan can run at up to {MAX_TIMES} times a day"
            )));
        }
        Ok(())
    }

    pub fn set_times(&mut self, times: &[u16]) {
        let mut times = times.to_vec();
        times.sort_unstable();
        times.dedup();
        if !times.is_empty() {
            self.time_minutes = times.remove(0);
            self.more_times = times;
        }
    }

    /// The times as they are typed and shown: `09:00, 18:30`.
    pub fn times_text(&self) -> String {
        let times: Vec<String> = self
            .times()
            .iter()
            .map(|time| format!("{:02}:{:02}", time / 60, time % 60))
            .collect();
        times.join(", ")
    }

    /// Every time of day the backup runs, earliest first.
    pub fn times(&self) -> Vec<u16> {
        let mut times = self.more_times.clone();
        times.push(self.time_minutes);
        times.sort_unstable();
        times.dedup();
        times
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadConfig {
    pub auto_upload: bool,
    /// Every destination a finished backup is copied to. Version 0.2.0 saved
    /// a single `connector_id`, which is still read.
    #[serde(alias = "connector_id", deserialize_with = "one_or_many")]
    pub connector_ids: Vec<String>,
    pub remote_name: String,
    /// Destinations that keep their own number of copies. The others follow
    /// the number of backups kept.
    pub keep: std::collections::BTreeMap<String, u32>,
    /// What a destination does when it is full. The others do what the backup
    /// does when its drive is full.
    pub on_full: std::collections::BTreeMap<String, DiskFullPolicy>,
    pub on_success: HookConfig,
    pub on_failure: HookConfig,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            auto_upload: false,
            connector_ids: Vec::new(),
            remote_name: DEFAULT_ARCHIVE_NAME.to_string(),
            keep: Default::default(),
            on_full: Default::default(),
            on_success: HookConfig::default(),
            on_failure: HookConfig::default(),
        }
    }
}

impl UploadConfig {
    pub fn copies_to(&self, id: &str) -> bool {
        self.auto_upload && self.connector_ids.iter().any(|one| one == id)
    }

    /// How many copies `id` keeps, when `backups` backups are kept.
    pub fn keep_for(&self, id: &str, backups: u32) -> u32 {
        self.keep.get(id).copied().unwrap_or(backups)
    }

    /// What `id` does when full, when the backup's own drive does `backups`.
    pub fn full_policy(&self, id: &str, backups: DiskFullPolicy) -> DiskFullPolicy {
        self.on_full.get(id).copied().unwrap_or(backups)
    }

    /// Turn copying to one destination on or off, leaving the others alone.
    pub fn set_copy(&mut self, id: &str, on: bool) {
        // With copying off, the list is only a remembered choice.
        if !self.auto_upload {
            self.connector_ids.clear();
        }
        self.connector_ids.retain(|one| one != id);
        if on {
            self.connector_ids.push(id.to_string());
        }
        self.auto_upload = !self.connector_ids.is_empty();
    }
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Many(Vec<String>),
        One(Option<String>),
    }
    Ok(match Saved::deserialize(input)? {
        Saved::Many(ids) => ids,
        Saved::One(id) => id.into_iter().collect(),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub backup: BackupConfig,
    pub general: GeneralConfig,
    pub schedule: ScheduleConfig,
    pub upload: UploadConfig,
}

impl AppConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_archive_name(&self.backup.archive_name)?;
        if self.backup.save_location.as_os_str().is_empty() {
            return Err(CoreError::InvalidConfig(
                "choose a folder for local backups".into(),
            ));
        }
        if !self.backup.preload_cache_gb.is_finite()
            || self.backup.preload_cache_gb <= 0.0
            || self.backup.preload_cache_gb > 256.0
        {
            return Err(CoreError::InvalidConfig(
                "RAM preload cache must be between 0 and 256 GB".into(),
            ));
        }
        self.schedule.check()?;
        let kept = 1..=MAX_KEEP_SNAPSHOTS;
        if self.upload.keep.values().any(|keep| !kept.contains(keep)) {
            return Err(CoreError::InvalidConfig(format!(
                "copies to keep must be between 1 and {MAX_KEEP_SNAPSHOTS}"
            )));
        }
        if self.backup.keep_snapshots == 0 || self.backup.keep_snapshots > MAX_KEEP_SNAPSHOTS {
            return Err(CoreError::InvalidConfig(format!(
                "snapshots to keep must be between 1 and {MAX_KEEP_SNAPSHOTS}"
            )));
        }
        validate_archive_name(&self.upload.remote_name)?;
        Ok(())
    }

    /// Archive base name, without a known archive extension.
    pub fn archive_stem(&self) -> String {
        strip_archive_extensions(self.backup.archive_name.trim())
    }

    /// Extension of the archive produced with the current settings, including
    /// the `.age` container extension when encryption is enabled.
    pub fn archive_extension(&self) -> String {
        let base = self.backup.format.extension();
        if self.backup.encrypt {
            format!("{base}.age")
        } else {
            base.to_string()
        }
    }

    /// Absolute or relative path of the fixed local backup archive. For
    /// multi-snapshot plans this is the plan's base target; each run actually
    /// receives a timestamped sibling chosen by the service.
    pub fn archive_path(&self) -> PathBuf {
        self.backup.save_location.join(format!(
            "{}.{}",
            self.archive_stem(),
            self.archive_extension()
        ))
    }

    pub fn archive_file_name(&self) -> String {
        format!("{}.{}", self.archive_stem(), self.archive_extension())
    }

    pub fn remote_file_name(&self) -> String {
        format!(
            "{}.{}",
            strip_archive_extensions(self.upload.remote_name.trim()),
            self.archive_extension()
        )
    }
}

/// Default user Downloads folder without platform-specific dependencies.
pub fn default_downloads_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let downloads = PathBuf::from(profile).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let downloads = PathBuf::from(home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// The `YYYYMMDD-HHMMSS[-n]` stamp of a dated copy of the archive called
/// `base`. Anything else returns `None`, so it is never treated as ours.
pub fn version_stamp(name: &str, base: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let rest = lower.strip_prefix(&format!("{} ", base.to_ascii_lowercase()))?;
    let stamp = [
        ".tar.zst.age",
        ".tar.zstd.age",
        ".zip.age",
        ".tar.zst",
        ".tar.zstd",
        ".zip",
    ]
    .iter()
    .find_map(|suffix| rest.strip_suffix(suffix))?;
    let bytes = stamp.as_bytes();
    let digits = |part: &[u8]| !part.is_empty() && part.iter().all(u8::is_ascii_digit);
    let valid = bytes.len() >= 15
        && digits(&bytes[0..8])
        && bytes[8] == b'-'
        && digits(&bytes[9..15])
        && (bytes.len() == 15 || (bytes[15] == b'-' && digits(&bytes[16..])));
    valid.then(|| stamp.to_string())
}

pub fn strip_archive_extensions(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for suffix in [".tar.zst", ".tar.zstd", ".zip", ".tar", ".zst"] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    if let Some(stem) = Path::new(name).file_stem().and_then(|s| s.to_str()) {
        if !stem.is_empty() && Path::new(name).extension().is_some() {
            return stem.to_string();
        }
    }
    name.to_string()
}

pub fn validate_archive_name(name: &str) -> Result<(), CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArchiveName(
            "the name cannot be empty".into(),
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err(CoreError::InvalidArchiveName(
            "the name cannot end with a dot or space".into(),
        ));
    }
    let bad = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    if let Some(ch) = trimmed.chars().find(|c| bad.contains(c) || c.is_control()) {
        return Err(CoreError::InvalidArchiveName(format!(
            "the character {ch:?} is not allowed"
        )));
    }
    let stem_upper = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if reserved.contains(&stem_upper.as_str()) {
        return Err(CoreError::InvalidArchiveName(
            "that name is reserved by Windows".into(),
        ));
    }
    Ok(())
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub fn format_duration(duration: std::time::Duration) -> String {
    let total_ms = duration.as_millis();
    if total_ms < 1000 {
        return format!("{total_ms} ms");
    }
    let total_secs = duration.as_secs();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}.{:01}s", duration.subsec_millis() / 100)
    }
}

pub fn format_speed(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "—".into();
    }
    format!("{}/s", format_bytes(bytes_per_sec.round() as u64))
}

/// An epoch timestamp in milliseconds, used by the SQLite store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimestampMs(pub i64);

impl TimestampMs {
    pub fn now() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        Self(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
        )
    }
}

impl fmt::Display for TimestampMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_name_gets_one_known_extension() {
        let mut config = AppConfig::default();
        config.backup.archive_name = "Nightly.zip".into();
        config.backup.format = ArchiveFormat::TarZst;
        assert_eq!(config.archive_file_name(), "Nightly.tar.zst");
        config.backup.archive_name = "Nightly.tar.zst".into();
        assert_eq!(config.archive_stem(), "Nightly");
    }

    #[test]
    fn invalid_windows_names_are_rejected() {
        for name in ["", "..", "a/b", "CON", "NUL.txt", "bad*name"] {
            assert!(validate_archive_name(name).is_err(), "{name}");
        }
        assert!(validate_archive_name("Client backups 2026").is_ok());
    }

    #[test]
    fn legacy_levels_keep_their_meaning() {
        assert_eq!(CompressionLevel::from_legacy(0), CompressionLevel::None);
        assert_eq!(CompressionLevel::from_legacy(1), CompressionLevel::Fast);
        assert_eq!(CompressionLevel::from_legacy(-1), CompressionLevel::Normal);
        assert_eq!(CompressionLevel::from_legacy(9), CompressionLevel::High);
        assert_eq!(ArchiveFormat::from_legacy(1), ArchiveFormat::TarZst);
    }

    #[test]
    fn new_defaults_preserve_old_behavior() {
        let config = AppConfig::default();
        assert!(!config.backup.respect_gitignore);
        assert_eq!(config.backup.keep_snapshots, 1);
        assert_eq!(config.backup.on_disk_full, DiskFullPolicy::Fail);
        assert!(!config.backup.encrypt);
        assert!(config.general.allow_notifications);
        assert_eq!(config.general.window_material, WindowMaterial::Mica);
        assert_eq!(config.archive_file_name(), "BackItUp Backup.zip");
    }

    #[test]
    fn retention_and_material_settings_validate() {
        let mut config = AppConfig::default();
        config.backup.keep_snapshots = 0;
        assert!(config.validate().is_err());
        config.backup.keep_snapshots = MAX_KEEP_SNAPSHOTS + 1;
        assert!(config.validate().is_err());
        config.backup.keep_snapshots = 5;
        assert!(config.validate().is_ok());
        assert_eq!(config.upload.keep_for("google-drive", 5), 5);
        config.upload.keep.insert("google-drive".into(), 2);
        assert_eq!(config.upload.keep_for("google-drive", 5), 2);
        config.upload.keep.insert("google-drive".into(), 0);
        assert!(config.validate().is_err());
        config.upload.keep.clear();
        let times: Vec<u16> = (0..=MAX_TIMES as u16).collect();
        config.schedule.set_times(&times);
        assert!(config.validate().is_err(), "one time too many");
        config.schedule.set_times(&times[1..]);
        assert!(config.validate().is_ok());
        assert_eq!(
            WindowMaterial::ALL.map(WindowMaterial::label),
            ["Acrylic", "Mica", "Glass", "Solid"]
        );
        assert_eq!(
            DiskFullPolicy::ALL.map(DiskFullPolicy::label),
            ["Fail current backup", "Delete oldest snapshot"]
        );
    }
}

#[cfg(test)]
mod destination_tests {
    use super::*;

    fn read(json: &str) -> UploadConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn the_single_destination_of_0_2_0_is_kept() {
        let old = read(r#"{"auto_upload":true,"connector_id":"google-drive"}"#);
        assert_eq!(old.connector_ids, ["google-drive"]);
        assert!(read(r#"{"connector_id":null}"#).connector_ids.is_empty());
    }

    #[test]
    fn destinations_switch_on_and_off_separately() {
        // With copying off, a remembered choice does not come back on by itself.
        let mut upload = read(r#"{"auto_upload":false,"connector_ids":["google-drive"]}"#);
        upload.set_copy("local-folder", true);
        assert_eq!(upload.connector_ids, ["local-folder"]);
        upload.set_copy("google-drive", true);
        assert!(upload.copies_to("local-folder") && upload.copies_to("google-drive"));
        upload.set_copy("local-folder", false);
        assert!(upload.copies_to("google-drive"));
        upload.set_copy("google-drive", false);
        assert!(!upload.auto_upload);
    }
}
