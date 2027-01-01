use crate::types::{
    ArchiveFormat, ArchiveInfo, ExtractOutcome, ExtractProgress, VerifyProgress, VerifyReport,
};
use crate::{EngineError, JobControl};
use chrono::{Local, TimeZone};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const BUFFER_SIZE: usize = 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

fn io_context(err: io::Error, action: &str, path: &Path) -> EngineError {
    EngineError::Io(io::Error::new(
        err.kind(),
        format!("{action} {}: {err}", path.display()),
    ))
}

fn detect_format(path: &Path) -> Result<ArchiveFormat, EngineError> {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".zip") {
        Ok(ArchiveFormat::Zip)
    } else if name.ends_with(".tar.zst") || name.ends_with(".tar.zstd") || name.ends_with(".zst") {
        Ok(ArchiveFormat::TarZst)
    } else {
        Err(EngineError::UnsupportedArchive(format!(
            "{} (expected .zip or .tar.zst)",
            path.display()
        )))
    }
}

/// Convert an archive-internal name into a strictly relative, cross-platform
/// safe path. Rejects traversal, absolute paths, drive letters, NTFS streams,
/// control characters and reserved Windows device names.
pub(crate) fn sanitize_archive_path(raw: &str) -> Result<PathBuf, EngineError> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(PathBuf::new());
    }
    if trimmed.starts_with('/') {
        return Err(EngineError::UnsafeArchivePath(raw.into()));
    }
    let mut output = PathBuf::new();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    for component in trimmed.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            return Err(EngineError::UnsafeArchivePath(raw.into()));
        }
        if component.chars().any(|ch| {
            ch == ':' || ch.is_control() || matches!(ch, '<' | '>' | '"' | '|' | '?' | '*')
        }) {
            return Err(EngineError::UnsafeArchivePath(raw.into()));
        }
        if component.ends_with(' ') || component.ends_with('.') {
            return Err(EngineError::UnsafeArchivePath(raw.into()));
        }
        let stem = component
            .split('.')
            .next()
            .unwrap_or(component)
            .trim()
            .to_ascii_uppercase();
        if reserved.contains(&stem.as_str()) {
            return Err(EngineError::UnsafeArchivePath(raw.into()));
        }
        output.push(component);
    }
    if output.as_os_str().is_empty() {
        return Err(EngineError::UnsafeArchivePath(raw.into()));
    }
    Ok(output)
}

fn zip_time_to_system_time(value: Option<zip::DateTime>) -> Option<SystemTime> {
    let dt = value?;
    let date =
        chrono::NaiveDate::from_ymd_opt(dt.year() as i32, dt.month() as u32, dt.day() as u32)?;
    let time =
        chrono::NaiveTime::from_hms_opt(dt.hour() as u32, dt.minute() as u32, dt.second() as u32)?;
    Local
        .from_local_datetime(&chrono::NaiveDateTime::new(date, time))
        .earliest()
        .map(SystemTime::from)
}

pub fn inspect_archive(path: impl AsRef<Path>) -> Result<ArchiveInfo, EngineError> {
    let path = path.as_ref();
    let format = detect_format(path)?;
    let archive_bytes = fs::metadata(path)?.len();
    let mut info = ArchiveInfo {
        format: format.label().to_string(),
        archive_bytes,
        ..Default::default()
    };
    match format {
        ArchiveFormat::Zip => {
            let file = File::open(path)?;
            let mut archive = zip::ZipArchive::new(file)?;
            for index in 0..archive.len() {
                let entry = archive.by_index(index)?;
                info.entries += 1;
                if entry.is_dir() || entry.name().ends_with('/') {
                    info.directories += 1;
                } else {
                    info.files += 1;
                    info.total_uncompressed_bytes =
                        info.total_uncompressed_bytes.saturating_add(entry.size());
                }
            }
        }
        ArchiveFormat::TarZst => {
            let file = File::open(path)?;
            let decoder =
                zstd::stream::read::Decoder::new(BufReader::with_capacity(BUFFER_SIZE, file))?;
            let mut archive = tar::Archive::new(decoder);
            for entry in archive.entries()? {
                let entry = entry?;
                info.entries += 1;
                if entry.header().entry_type().is_dir() {
                    info.directories += 1;
                } else if entry.header().entry_type().is_file() {
                    info.files += 1;
                    info.total_uncompressed_bytes =
                        info.total_uncompressed_bytes.saturating_add(entry.size());
                }
            }
        }
    }
    Ok(info)
}

/// Read every byte of every regular file, validating ZIP CRCs / Zstandard
/// framing and checking that no archive entry would escape the destination.
pub fn verify_archive(
    path: impl AsRef<Path>,
    control: &JobControl,
    progress: &mut dyn FnMut(VerifyProgress),
) -> Result<VerifyReport, EngineError> {
    let path = path.as_ref();
    let format = detect_format(path)?;
    let started = Instant::now();
    let info = inspect_archive(path)?;
    let mut entries_done = 0u64;
    let mut bytes_checked = 0u64;
    let mut warnings = Vec::new();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut last_emit = started - PROGRESS_INTERVAL;
    let mut emit = |control: &JobControl,
                    entries_done: u64,
                    bytes_checked: u64,
                    current: Option<String>,
                    force: bool| {
        if force || last_emit.elapsed() >= PROGRESS_INTERVAL {
            control.checkpoint().ok();
            progress(VerifyProgress {
                phase: "Verifying",
                entries_done,
                entries_total: info.entries,
                bytes_done: bytes_checked,
                bytes_total: info.total_uncompressed_bytes,
                current_file: current,
                elapsed: started.elapsed(),
            });
            last_emit = Instant::now();
        }
    };

    match format {
        ArchiveFormat::Zip => {
            let file = File::open(path)?;
            let mut archive = zip::ZipArchive::new(file)?;
            for index in 0..archive.len() {
                control.checkpoint()?;
                let mut entry = archive.by_index(index)?;
                let name = entry.name().to_string();
                sanitize_archive_path(&name)?;
                if let Some(mode) = entry.unix_mode() {
                    if mode & 0o170000 == 0o120000 {
                        warnings.push(format!("symbolic link skipped: {name}"));
                    }
                }
                if !entry.is_dir() && !name.ends_with('/') {
                    loop {
                        control.checkpoint()?;
                        let read = entry.read(&mut buffer)?;
                        if read == 0 {
                            break;
                        }
                        bytes_checked = bytes_checked.saturating_add(read as u64);
                        emit(
                            control,
                            entries_done,
                            bytes_checked,
                            Some(name.clone()),
                            false,
                        );
                    }
                }
                entries_done += 1;
                emit(control, entries_done, bytes_checked, Some(name), false);
            }
        }
        ArchiveFormat::TarZst => {
            let file = File::open(path)?;
            let decoder =
                zstd::stream::read::Decoder::new(BufReader::with_capacity(BUFFER_SIZE, file))?;
            let mut archive = tar::Archive::new(decoder);
            for entry in archive.entries()? {
                control.checkpoint()?;
                let mut entry = entry?;
                let entry_type = entry.header().entry_type();
                if !entry_type.is_file() && !entry_type.is_dir() {
                    // GNU long-name / PAX extension records are consumed by
                    // tar-rs when the real entry is decoded; anything else is
                    // outside the regular-file/directory subset.
                    warnings.push(format!(
                        "unsupported tar entry type {:?} skipped",
                        entry_type
                    ));
                    entries_done += 1;
                    continue;
                }
                let name = entry.path()?.to_string_lossy().to_string();
                sanitize_archive_path(&name)?;
                if entry_type.is_file() {
                    loop {
                        control.checkpoint()?;
                        let read = entry.read(&mut buffer)?;
                        if read == 0 {
                            break;
                        }
                        bytes_checked = bytes_checked.saturating_add(read as u64);
                        emit(
                            control,
                            entries_done,
                            bytes_checked,
                            Some(name.clone()),
                            false,
                        );
                    }
                }
                entries_done += 1;
                emit(control, entries_done, bytes_checked, Some(name), false);
            }
        }
    }
    emit(control, entries_done, bytes_checked, None, true);
    Ok(VerifyReport {
        info,
        duration: started.elapsed(),
        bytes_checked,
        warnings,
    })
}

struct RestoreTempGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for RestoreTempGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) enum FileWriteOutcome {
    Extracted,
    SkippedExisting,
}

pub(crate) fn write_regular_file<R: Read>(
    reader: &mut R,
    destination: &Path,
    relative: &Path,
    overwrite: bool,
    modified: Option<SystemTime>,
    unix_mode: Option<u32>,
    control: &JobControl,
    buffer: &mut [u8],
    on_bytes: &mut dyn FnMut(u64),
) -> Result<FileWriteOutcome, EngineError> {
    if let Ok(metadata) = fs::symlink_metadata(destination) {
        if metadata.is_dir() {
            return Err(EngineError::InvalidPlan(format!(
                "cannot replace directory {} with a file",
                destination.display()
            )));
        }
        if !overwrite {
            return Ok(FileWriteOutcome::SkippedExisting);
        }
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| io_context(err, "cannot create folder", parent))?;
    let file_name = relative
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let temp = parent.join(format!(".~{file_name}.restoring"));
    if temp.exists() {
        fs::remove_file(&temp)?;
    }
    let mut guard = RestoreTempGuard {
        path: temp.clone(),
        committed: false,
    };
    {
        let file =
            File::create(&temp).map_err(|err| io_context(err, "cannot create file", &temp))?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, file);
        loop {
            control.checkpoint()?;
            let read = reader.read(buffer)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
            on_bytes(read as u64);
        }
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|err| EngineError::Io(err.into_error()))?;
        // Flush data before the atomic rename. Restores are usually smaller
        // than backups, but durability without a full disk cache flush is
        // still worthwhile here.
        file.sync_data()?;
    }
    if let Some(time) = modified {
        let file = fs::OpenOptions::new().write(true).open(&temp)?;
        file.set_times(fs::FileTimes::new().set_modified(time))?;
    }
    #[cfg(unix)]
    if let Some(mode) = unix_mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(mode & 0o777));
    }
    #[cfg(not(unix))]
    let _ = unix_mode;
    crate::replace_file(&temp, destination)?;
    guard.committed = true;
    Ok(FileWriteOutcome::Extracted)
}

/// Extract a ZIP or TAR.ZST archive with path-traversal protection. Existing
/// files are preserved unless `overwrite` is true; each file is written to a
/// sibling temporary file first.
struct ExtractReporter<'a> {
    callback: &'a mut dyn FnMut(ExtractProgress),
    started: Instant,
    last_emit: Instant,
    files_total: u64,
    bytes_total: u64,
    files_done: u64,
    bytes_done: u64,
    current: Option<String>,
}

impl ExtractReporter<'_> {
    fn add_bytes(&mut self, count: u64) {
        self.bytes_done = self.bytes_done.saturating_add(count);
        self.maybe_emit(false);
    }

    fn emit(&mut self, force: bool) {
        if force || self.last_emit.elapsed() >= PROGRESS_INTERVAL {
            (self.callback)(ExtractProgress {
                phase: "Extracting",
                files_done: self.files_done,
                files_total: self.files_total,
                bytes_done: self.bytes_done,
                bytes_total: self.bytes_total,
                current_file: self.current.clone(),
                elapsed: self.started.elapsed(),
            });
            self.last_emit = Instant::now();
        }
    }

    fn maybe_emit(&mut self, force: bool) {
        self.emit(force);
    }
}

pub fn extract_archive(
    path: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    overwrite: bool,
    control: &JobControl,
    progress: &mut dyn FnMut(ExtractProgress),
) -> Result<ExtractOutcome, EngineError> {
    let path = path.as_ref();
    let destination = destination.as_ref().to_path_buf();
    let format = detect_format(path)?;
    let started = Instant::now();
    let info = inspect_archive(path)?;
    fs::create_dir_all(&destination)?;
    let mut outcome = ExtractOutcome {
        destination: destination.clone(),
        ..Default::default()
    };
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut reporter = ExtractReporter {
        callback: progress,
        started,
        last_emit: started - PROGRESS_INTERVAL,
        files_total: info.files,
        bytes_total: info.total_uncompressed_bytes,
        files_done: 0,
        bytes_done: 0,
        current: None,
    };

    match format {
        ArchiveFormat::Zip => {
            let file = File::open(path)?;
            let mut archive = zip::ZipArchive::new(file)?;
            for index in 0..archive.len() {
                control.checkpoint()?;
                let mut entry = archive.by_index(index)?;
                let raw_name = entry.name().to_string();
                let relative = sanitize_archive_path(&raw_name)?;
                if relative.as_os_str().is_empty() {
                    continue;
                }
                let target = destination.join(&relative);
                reporter.current = Some(raw_name.clone());
                reporter.emit(false);
                if entry.is_dir() || raw_name.ends_with('/') {
                    fs::create_dir_all(&target)
                        .map_err(|err| io_context(err, "cannot create folder", &target))?;
                    outcome.directories_created += 1;
                    continue;
                }
                let unix_mode = entry.unix_mode();
                if let Some(mode) = unix_mode {
                    if mode & 0o170000 == 0o120000 {
                        return Err(EngineError::UnsupportedArchive(format!(
                            "archive contains a symbolic link: {raw_name}"
                        )));
                    }
                }
                let modified = zip_time_to_system_time(entry.last_modified());
                let write_outcome = write_regular_file(
                    &mut entry,
                    &target,
                    &relative,
                    overwrite,
                    modified,
                    unix_mode,
                    control,
                    &mut buffer,
                    &mut |count| reporter.add_bytes(count),
                )?;
                match write_outcome {
                    FileWriteOutcome::Extracted => {
                        reporter.files_done += 1;
                        outcome.files_extracted += 1;
                        outcome.bytes_extracted = reporter.bytes_done;
                        reporter.emit(true);
                    }
                    FileWriteOutcome::SkippedExisting => outcome.skipped_existing += 1,
                }
            }
        }
        ArchiveFormat::TarZst => {
            let file = File::open(path)?;
            let decoder =
                zstd::stream::read::Decoder::new(BufReader::with_capacity(BUFFER_SIZE, file))?;
            let mut archive = tar::Archive::new(decoder);
            for entry in archive.entries()? {
                control.checkpoint()?;
                let mut entry = entry?;
                let entry_type = entry.header().entry_type();
                let raw_name = entry.path()?.to_string_lossy().to_string();
                let relative = sanitize_archive_path(&raw_name)?;
                if relative.as_os_str().is_empty() {
                    continue;
                }
                if !entry_type.is_file() && !entry_type.is_dir() {
                    return Err(EngineError::UnsupportedArchive(format!(
                        "unsupported tar entry type {:?}: {raw_name}",
                        entry_type
                    )));
                }
                let target = destination.join(&relative);
                reporter.current = Some(raw_name.clone());
                reporter.emit(false);
                if entry_type.is_dir() {
                    fs::create_dir_all(&target)
                        .map_err(|err| io_context(err, "cannot create folder", &target))?;
                    outcome.directories_created += 1;
                    continue;
                }
                let mtime = entry
                    .header()
                    .mtime()
                    .ok()
                    .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
                let mode = entry.header().mode().ok();
                let write_outcome = write_regular_file(
                    &mut entry,
                    &target,
                    &relative,
                    overwrite,
                    mtime,
                    mode,
                    control,
                    &mut buffer,
                    &mut |count| reporter.add_bytes(count),
                )?;
                match write_outcome {
                    FileWriteOutcome::Extracted => {
                        reporter.files_done += 1;
                        outcome.files_extracted += 1;
                        outcome.bytes_extracted = reporter.bytes_done;
                        reporter.emit(true);
                    }
                    FileWriteOutcome::SkippedExisting => outcome.skipped_existing += 1,
                }
            }
        }
    }
    reporter.current = None;
    reporter.emit(true);
    outcome.bytes_extracted = reporter.bytes_done;
    outcome.duration = started.elapsed();
    Ok(outcome)
}

const UNIX_EPOCH: SystemTime = SystemTime::UNIX_EPOCH;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_names_are_rejected() {
        for raw in [
            "../evil.txt",
            "a/../../evil.txt",
            "..\\evil.txt",
            "C:\\Windows\\evil.txt",
            "/etc/passwd",
            "safe.txt:stream",
            "CON",
            "a/NUL.txt",
            "trailing./x",
        ] {
            assert!(
                matches!(
                    sanitize_archive_path(raw),
                    Err(EngineError::UnsafeArchivePath(_))
                ),
                "expected rejection for {raw}"
            );
        }
        assert_eq!(
            sanitize_archive_path("folder/sub/file.txt").unwrap(),
            PathBuf::from("folder").join("sub").join("file.txt")
        );
    }
}
