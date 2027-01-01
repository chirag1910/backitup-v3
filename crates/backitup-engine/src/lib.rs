//! Fast backup engine: scan once, optionally preload into a bounded RAM cache,
//! then stream into ZIP or TAR.ZST through an atomic temporary file.
//!
//! The engine has no UI or database dependency and can be used from the CLI,
//! desktop app, tests or another front end.

mod archive;
pub mod bku;
mod control;
mod exclude;
mod preload;
mod restore;
mod scanner;
mod size;
mod types;

pub use archive::run_backup;
pub use control::JobControl;
pub use exclude::{check_exclusion, preview_exclusion, tidy_exclusion, ExclusionPreview};
pub use restore::{extract_archive, inspect_archive, verify_archive};
pub use size::{measure, SizeFolder, SizeItem, SizeReport};
pub use types::{
    ArchiveEntry, ArchiveFormat, ArchiveInfo, BackupOutcome, BackupPhase, BackupPlan,
    BackupProgress, CompressionLevel, EntryKind, ExtractOutcome, ExtractProgress, PreloadConfig,
    PreloadStats, SkippedEntry, VerifyProgress, VerifyReport,
};

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("backup cancelled")]
    Cancelled,
    #[error("invalid backup plan: {0}")]
    InvalidPlan(String),
    #[error("unsafe path inside archive: {0}")]
    UnsafeArchivePath(String),
    #[error("unsupported archive format: {0}")]
    UnsupportedArchive(String),
    #[error("archive is damaged or unsupported: {0}")]
    DamagedArchive(String),
    #[error("a password is needed to open this backup")]
    PasswordNeeded,
    #[error("that password is not right")]
    WrongPassword,
    #[error("the backup file and the password setting do not match")]
    EncryptionDiffers { file_encrypted: bool },
}

impl EngineError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// True when writing the archive failed because the destination volume
    /// ran out of space. Windows surfaces this as error 112/39 and Rust may
    /// classify it as `ErrorKind::StorageFull`.
    pub fn is_storage_full(&self) -> bool {
        match self {
            Self::Io(err) => is_storage_full_io(err),
            Self::Zip(zip::result::ZipError::Io(err)) => is_storage_full_io(err),
            _ => false,
        }
    }
}

fn is_storage_full_io(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_DISK_FULL and ERROR_HANDLE_DISK_FULL.
        if matches!(err.raw_os_error(), Some(112) | Some(39)) {
            return true;
        }
    }
    false
}

/// Returns the hidden sibling path used while an archive is being written.
pub(crate) fn temp_output_path(output: &Path) -> std::path::PathBuf {
    let file_name = output
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "backup".into());
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join(format!(".~{file_name}"))
}

/// Atomically replace `destination` with a fully written sibling temp file.
///
/// On Windows this uses `MoveFileExW` with an extended-length path so long
/// backup/restore paths work and a failed replacement never truncates the
/// previous archive.
/// Installed and free physical memory in bytes, or zeros if unknown.
#[cfg(windows)]
pub fn memory() -> (u64, u64) {
    #[repr(C)]
    struct Status {
        length: u32,
        load: u32,
        total: u64,
        free: u64,
        rest: [u64; 5],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut Status) -> i32;
    }
    let mut status = Status {
        length: std::mem::size_of::<Status>() as u32,
        load: 0,
        total: 0,
        free: 0,
        rest: [0; 5],
    };
    // SAFETY: the structure has the layout and length Windows expects.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return (0, 0);
    }
    (status.total, status.free)
}

#[cfg(not(windows))]
pub fn memory() -> (u64, u64) {
    (0, 0)
}

#[cfg(windows)]
pub fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let source_abs = std::fs::canonicalize(source)?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = destination.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "replacement destination has no file name",
        )
    })?;
    // Canonicalizing the parent gives us an extended-length, normalized path;
    // appending the final component keeps working when the destination does
    // not exist yet.
    let destination_abs = std::fs::canonicalize(parent)?.join(file_name);
    let from: Vec<u16> = source_abs
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let to: Vec<u16> = destination_abs
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(source, destination)
}
