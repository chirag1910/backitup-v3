pub use backitup_core::{ArchiveFormat, CompressionLevel};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug)]
pub struct ArchiveEntry {
    pub source: PathBuf,
    /// Forward-slash separated path inside the archive.
    pub archive_path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct SkippedEntry {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct PreloadConfig {
    /// Total bytes allowed in the RAM cache at any instant.
    pub capacity_bytes: u64,
    /// Largest individual file that is eligible for preloading.
    pub max_file_bytes: u64,
    /// Number of background reader threads.
    pub workers: usize,
}

impl PreloadConfig {
    /// Mirrors the original app's rule: at most 10 MB per file, or 1% of the
    /// configured cache for small caches, with a 1 MB floor.
    pub fn from_gb(gb: f64) -> Self {
        let capacity_bytes = (gb.max(0.0) * 1024.0 * 1024.0 * 1024.0).round() as u64;
        let one_percent = capacity_bytes / 100;
        let max_file_bytes = one_percent.clamp(1024 * 1024, 10 * 1024 * 1024);
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            capacity_bytes,
            max_file_bytes,
            workers: cores.clamp(2, 8),
        }
    }

    pub fn for_tests(capacity_bytes: u64, max_file_bytes: u64, workers: usize) -> Self {
        Self {
            capacity_bytes,
            max_file_bytes,
            workers: workers.max(1),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BackupPlan {
    pub sources: Vec<PathBuf>,
    pub exclusions: Vec<String>,
    pub output_path: PathBuf,
    pub format: ArchiveFormat,
    pub compression: CompressionLevel,
    pub skip_files_on_error: bool,
    /// When true, folder walks use the repository's `.gitignore` hierarchy
    /// (and `.git/info/exclude`) in addition to BackItUp's own exclusions.
    pub respect_gitignore: bool,
    pub preload: Option<PreloadConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupPhase {
    Scanning,
    Compressing,
    Finalizing,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct BackupProgress {
    pub phase: BackupPhase,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file: Option<String>,
    pub elapsed: Duration,
    pub speed_bytes_per_sec: f64,
    pub archive_bytes: u64,
    pub preload_hit_files: u64,
    pub preload_hit_bytes: u64,
}

impl BackupProgress {
    /// Fraction complete in 0.0..=1.0, blending bytes and file counts so
    /// directories and zero-byte files still advance smoothly.
    pub fn fraction(&self) -> f32 {
        if self.phase == BackupPhase::Completed || self.phase == BackupPhase::Finalizing {
            return 1.0;
        }
        let by_bytes = if self.bytes_total > 0 {
            self.bytes_done as f64 / self.bytes_total as f64
        } else {
            0.0
        };
        let by_files = if self.files_total > 0 {
            self.files_done as f64 / self.files_total as f64
        } else {
            0.0
        };
        let value = if self.bytes_total > 0 && self.files_total > 0 {
            (by_bytes + by_files) / 2.0
        } else if self.bytes_total > 0 {
            by_bytes
        } else {
            by_files
        };
        value.clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Debug, Default)]
pub struct PreloadStats {
    pub enabled: bool,
    pub capacity_bytes: u64,
    pub max_file_bytes: u64,
    pub candidate_files: u64,
    /// Files served from RAM without re-reading the disk.
    pub hit_files: u64,
    pub hit_bytes: u64,
    /// Files actually read into RAM (including ones not consumed before the
    /// writer finished).
    pub preloaded_files: u64,
    pub preloaded_bytes: u64,
    /// Candidate files whose preload failed and fell back to a direct read.
    pub failed_files: u64,
    pub peak_reserved_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct BackupOutcome {
    pub archive_path: PathBuf,
    pub format: ArchiveFormat,
    pub total_files: u64,
    pub backed_up_files: u64,
    pub total_directories: u64,
    pub bytes_total: u64,
    pub bytes_processed: u64,
    pub archive_bytes: u64,
    pub duration: Duration,
    pub skipped: Vec<SkippedEntry>,
    pub preload: PreloadStats,
}

#[derive(Clone, Debug, Default)]
pub struct ArchiveInfo {
    pub format: String,
    pub entries: u64,
    pub files: u64,
    pub directories: u64,
    pub total_uncompressed_bytes: u64,
    pub archive_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub info: ArchiveInfo,
    pub duration: Duration,
    pub bytes_checked: u64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractOutcome {
    pub files_extracted: u64,
    pub directories_created: u64,
    pub bytes_extracted: u64,
    pub skipped_existing: u64,
    pub duration: Duration,
    pub destination: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct VerifyProgress {
    pub phase: &'static str,
    pub entries_done: u64,
    pub entries_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file: Option<String>,
    pub elapsed: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractProgress {
    pub phase: &'static str,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file: Option<String>,
    pub elapsed: Duration,
}
