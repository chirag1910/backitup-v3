use crate::preload::RamPreloader;
use crate::scanner::scan_sources;
use crate::types::{
    ArchiveEntry, ArchiveFormat, BackupOutcome, BackupPhase, BackupPlan, BackupProgress, EntryKind,
    PreloadStats, SkippedEntry,
};
use crate::{temp_output_path, EngineError, JobControl};
use chrono::{DateTime, Datelike, Local, Timelike};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tar::{Builder as TarBuilder, EntryType, Header as TarHeader};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const BUFFER_SIZE: usize = 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

struct Reporter<'a> {
    callback: &'a mut dyn FnMut(BackupProgress),
    started: Instant,
    last_emit: Instant,
    files_done: u64,
    files_total: u64,
    bytes_done: u64,
    bytes_total: u64,
    current_file: Option<String>,
    archive_bytes: u64,
    preload_hit_files: u64,
    preload_hit_bytes: u64,
}

impl<'a> Reporter<'a> {
    fn new(callback: &'a mut dyn FnMut(BackupProgress), started: Instant) -> Self {
        Self {
            callback,
            started,
            last_emit: started,
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            current_file: None,
            archive_bytes: 0,
            preload_hit_files: 0,
            preload_hit_bytes: 0,
        }
    }

    fn snapshot(&self, phase: BackupPhase) -> BackupProgress {
        let elapsed = self.started.elapsed();
        let seconds = elapsed.as_secs_f64();
        let speed = if seconds > 0.001 {
            self.bytes_done as f64 / seconds
        } else {
            0.0
        };
        BackupProgress {
            phase,
            files_done: self.files_done,
            files_total: self.files_total,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            current_file: self.current_file.clone(),
            elapsed,
            speed_bytes_per_sec: speed,
            archive_bytes: self.archive_bytes,
            preload_hit_files: self.preload_hit_files,
            preload_hit_bytes: self.preload_hit_bytes,
        }
    }

    fn force(&mut self, phase: BackupPhase) {
        let snapshot = self.snapshot(phase);
        (self.callback)(snapshot);
        self.last_emit = Instant::now();
    }

    fn maybe_emit(&mut self, phase: BackupPhase) {
        if self.last_emit.elapsed() >= PROGRESS_INTERVAL {
            self.force(phase);
        }
    }

    fn update_preload(&mut self, preloader: Option<&RamPreloader>) {
        if let Some(cache) = preloader {
            let (files, bytes) = cache.hits();
            self.preload_hit_files = files;
            self.preload_hit_bytes = bytes;
        }
    }
}

struct TempGuard {
    path: PathBuf,
    committed: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    fn commit(&mut self, destination: &Path) -> Result<(), EngineError> {
        crate::replace_file(&self.path, destination)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Run a complete backup. Archive errors are returned as `Err`; a temporary
/// file is always removed and an existing destination archive is left intact.
pub fn run_backup(
    plan: &BackupPlan,
    control: Arc<JobControl>,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<BackupOutcome, EngineError> {
    validate_plan(plan)?;
    let started = Instant::now();
    let mut reporter = Reporter::new(progress, started);
    reporter.force(BackupPhase::Scanning);
    let result = run_backup_inner(plan, &control, started, &mut reporter);
    match &result {
        Ok(outcome) => {
            reporter.files_done = outcome.backed_up_files;
            reporter.bytes_done = outcome.bytes_processed;
            reporter.archive_bytes = outcome.archive_bytes;
            reporter.current_file = None;
            reporter.preload_hit_files = outcome.preload.hit_files;
            reporter.preload_hit_bytes = outcome.preload.hit_bytes;
            reporter.force(BackupPhase::Completed);
        }
        Err(err) => {
            reporter.current_file = None;
            if err.is_cancelled() {
                reporter.force(BackupPhase::Cancelled);
            } else {
                reporter.force(BackupPhase::Failed);
            }
        }
    }
    result
}

fn validate_plan(plan: &BackupPlan) -> Result<(), EngineError> {
    if plan.sources.is_empty() {
        return Err(EngineError::InvalidPlan(
            "no files or folders are selected for backup".into(),
        ));
    }
    if plan.output_path.file_name().is_none() {
        return Err(EngineError::InvalidPlan(
            "the backup destination needs a file name".into(),
        ));
    }
    if plan.output_path.is_dir() {
        return Err(EngineError::InvalidPlan(format!(
            "the backup destination is a directory: {}",
            plan.output_path.display()
        )));
    }
    Ok(())
}

fn run_backup_inner(
    plan: &BackupPlan,
    control: &Arc<JobControl>,
    started: Instant,
    reporter: &mut Reporter<'_>,
) -> Result<BackupOutcome, EngineError> {
    let scan = {
        let control_ref = control.as_ref();
        let mut on_scan = |files: u64, bytes: u64, path: Option<String>| {
            reporter.files_done = files;
            reporter.bytes_done = bytes;
            reporter.current_file = path;
            reporter.maybe_emit(BackupPhase::Scanning);
        };
        scan_sources(plan, &Default::default(), control_ref, &mut on_scan)?
    };

    reporter.files_done = 0;
    reporter.files_total = scan.total_files;
    reporter.bytes_done = 0;
    reporter.bytes_total = scan.total_bytes;
    reporter.current_file = None;
    reporter.archive_bytes = 0;
    reporter.force(BackupPhase::Compressing);

    let parent = plan
        .output_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let temp = temp_output_path(&plan.output_path);
    if temp.exists() {
        if temp.is_dir() {
            return Err(EngineError::InvalidPlan(format!(
                "temporary archive path is a directory: {}",
                temp.display()
            )));
        }
        fs::remove_file(&temp)?;
    }
    let mut guard = TempGuard::new(temp.clone());

    let preloader = match &plan.preload {
        Some(config) => Some(RamPreloader::start(
            &scan.entries,
            config,
            Arc::clone(control),
        )?),
        None => None,
    };

    let mut skipped = scan.skipped;
    match plan.format {
        ArchiveFormat::Zip => write_zip(
            plan,
            &scan.entries,
            reporter,
            control,
            preloader.as_ref(),
            &temp,
            &mut skipped,
        )?,
        ArchiveFormat::TarZst => write_tar_zst(
            plan,
            &scan.entries,
            reporter,
            control,
            preloader.as_ref(),
            &temp,
            &mut skipped,
        )?,
    }

    reporter.current_file = None;
    reporter.force(BackupPhase::Finalizing);
    guard.commit(&plan.output_path)?;
    let archive_bytes = fs::metadata(&plan.output_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let preload_stats = preloader
        .as_ref()
        .map(RamPreloader::stats)
        .unwrap_or_else(|| PreloadStats::default());
    drop(preloader);
    let duration = started.elapsed();
    Ok(BackupOutcome {
        archive_path: plan.output_path.clone(),
        format: plan.format,
        total_files: scan.total_files,
        backed_up_files: reporter.files_done,
        total_directories: scan.total_directories,
        bytes_total: scan.total_bytes,
        bytes_processed: reporter.bytes_done,
        archive_bytes,
        duration,
        skipped,
        preload: preload_stats,
    })
}

enum FileData {
    Memory(Arc<[u8]>),
    Disk(File),
}

fn acquire_file(
    index: usize,
    entry: &ArchiveEntry,
    preloader: Option<&RamPreloader>,
    control: &JobControl,
    reporter: &mut Reporter<'_>,
    skip_on_error: bool,
    skipped: &mut Vec<SkippedEntry>,
) -> Result<Option<FileData>, EngineError> {
    if let Some(cache) = preloader {
        if let Some(data) = cache.take(index, control)? {
            reporter.update_preload(preloader);
            return Ok(Some(FileData::Memory(data)));
        }
        reporter.update_preload(preloader);
    }
    control.checkpoint()?;
    match File::open(&entry.source) {
        Ok(file) => Ok(Some(FileData::Disk(file))),
        Err(err) if skip_on_error => {
            skipped.push(SkippedEntry {
                path: entry.source.clone(),
                reason: err.to_string(),
            });
            Ok(None)
        }
        Err(err) => Err(EngineError::Io(io::Error::new(
            err.kind(),
            format!("cannot open {}: {err}", entry.source.display()),
        ))),
    }
}

fn zip_timestamp(modified: Option<SystemTime>) -> zip::DateTime {
    if let Some(time) = modified {
        let local: DateTime<Local> = time.into();
        if let Ok(value) = zip::DateTime::from_date_and_time(
            local.year() as u16,
            local.month() as u8,
            local.day() as u8,
            local.hour() as u8,
            local.minute() as u8,
            local.second() as u8,
        ) {
            return value;
        }
    }
    zip::DateTime::default()
}

fn write_zip(
    plan: &BackupPlan,
    entries: &[ArchiveEntry],
    reporter: &mut Reporter<'_>,
    control: &JobControl,
    preloader: Option<&RamPreloader>,
    temp: &Path,
    skipped: &mut Vec<SkippedEntry>,
) -> Result<(), EngineError> {
    let file = File::create(temp)?;
    let mut writer = ZipWriter::new(BufWriter::with_capacity(BUFFER_SIZE, file));
    let deflate_level = plan.compression.zip_level();
    let method = if deflate_level.is_some() {
        CompressionMethod::Deflated
    } else {
        CompressionMethod::Stored
    };
    let mut buffer = vec![0u8; BUFFER_SIZE];

    for (index, entry) in entries.iter().enumerate() {
        control.checkpoint()?;
        reporter.current_file = Some(entry.archive_path.clone());
        let timestamp = zip_timestamp(entry.modified);
        match entry.kind {
            EntryKind::Directory => {
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .last_modified_time(timestamp)
                    .unix_permissions(0o755);
                writer.add_directory(entry.archive_path.clone(), options)?;
            }
            EntryKind::File => {
                let Some(data) = acquire_file(
                    index,
                    entry,
                    preloader,
                    control,
                    reporter,
                    plan.skip_files_on_error,
                    skipped,
                )?
                else {
                    continue;
                };
                let actual_size = match &data {
                    FileData::Memory(bytes) => bytes.len() as u64,
                    FileData::Disk(file) => {
                        file.metadata().map(|meta| meta.len()).unwrap_or(entry.size)
                    }
                };
                let options = SimpleFileOptions::default()
                    .compression_method(method)
                    .compression_level(deflate_level)
                    .last_modified_time(timestamp)
                    .unix_permissions(0o644)
                    .large_file(actual_size >= u32::MAX as u64);
                writer.start_file(entry.archive_path.clone(), options)?;
                match data {
                    FileData::Memory(bytes) => {
                        control.checkpoint()?;
                        reporter.maybe_emit(BackupPhase::Compressing);
                        writer.write_all(&bytes)?;
                        reporter.bytes_done =
                            reporter.bytes_done.saturating_add(bytes.len() as u64);
                    }
                    FileData::Disk(mut source) => loop {
                        control.checkpoint()?;
                        let read = source.read(&mut buffer)?;
                        if read == 0 {
                            break;
                        }
                        writer.write_all(&buffer[..read])?;
                        reporter.bytes_done = reporter.bytes_done.saturating_add(read as u64);
                        reporter.maybe_emit(BackupPhase::Compressing);
                    },
                }
                reporter.files_done += 1;
                reporter.maybe_emit(BackupPhase::Compressing);
            }
        }
    }
    let buffered = writer.finish()?;
    let file = buffered
        .into_inner()
        .map_err(|err| EngineError::Io(err.into_error()))?;
    file.sync_all()?;
    Ok(())
}

/// Reads the source in large chunks, checks pause/cancel before every disk
/// read, and reports progress before tar copies its smaller 8 KB blocks.
struct ChunkReader<'a, 'b> {
    file: File,
    buffer: Vec<u8>,
    position: usize,
    filled: usize,
    control: &'a JobControl,
    on_bytes: &'b mut dyn FnMut(u64),
}

impl Read for ChunkReader<'_, '_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.filled {
            self.control
                .checkpoint()
                // Not `Interrupted`: copy loops retry that one forever.
                .map_err(|_| io::Error::other("backup cancelled"))?;
            self.filled = self.file.read(&mut self.buffer)?;
            self.position = 0;
            if self.filled == 0 {
                return Ok(0);
            }
            (self.on_bytes)(self.filled as u64);
        }
        let available = self.filled - self.position;
        let count = available.min(output.len());
        output[..count].copy_from_slice(&self.buffer[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

fn unix_mtime(modified: Option<SystemTime>) -> u64 {
    modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn write_tar_zst(
    plan: &BackupPlan,
    entries: &[ArchiveEntry],
    reporter: &mut Reporter<'_>,
    control: &JobControl,
    preloader: Option<&RamPreloader>,
    temp: &Path,
    skipped: &mut Vec<SkippedEntry>,
) -> Result<(), EngineError> {
    let file = File::create(temp)?;
    let buffered = BufWriter::with_capacity(BUFFER_SIZE, file);
    let encoder = zstd::stream::write::Encoder::new(buffered, plan.compression.zstd_level())?;
    let mut builder = TarBuilder::new(encoder);

    for (index, entry) in entries.iter().enumerate() {
        control.checkpoint()?;
        reporter.current_file = Some(entry.archive_path.clone());
        let mtime = unix_mtime(entry.modified);
        match entry.kind {
            EntryKind::Directory => {
                let mut header = TarHeader::new_gnu();
                header.set_entry_type(EntryType::Directory);
                header.set_size(0);
                header.set_mode(0o755);
                header.set_uid(0);
                header.set_gid(0);
                header.set_mtime(mtime);
                builder.append_data(
                    &mut header,
                    format!("{}/", entry.archive_path.trim_end_matches('/')),
                    io::empty(),
                )?;
            }
            EntryKind::File => {
                let Some(data) = acquire_file(
                    index,
                    entry,
                    preloader,
                    control,
                    reporter,
                    plan.skip_files_on_error,
                    skipped,
                )?
                else {
                    continue;
                };
                let size = match &data {
                    FileData::Memory(bytes) => bytes.len() as u64,
                    FileData::Disk(file) => {
                        file.metadata().map(|meta| meta.len()).unwrap_or(entry.size)
                    }
                };
                let mut header = TarHeader::new_gnu();
                header.set_entry_type(EntryType::Regular);
                header.set_size(size);
                header.set_mode(0o644);
                header.set_uid(0);
                header.set_gid(0);
                header.set_mtime(mtime);
                match data {
                    FileData::Memory(bytes) => {
                        control.checkpoint()?;
                        reporter.maybe_emit(BackupPhase::Compressing);
                        builder.append_data(&mut header, &entry.archive_path, bytes.as_ref())?;
                        reporter.bytes_done =
                            reporter.bytes_done.saturating_add(bytes.len() as u64);
                    }
                    FileData::Disk(file) => {
                        let mut on_bytes = |count: u64| {
                            reporter.bytes_done = reporter.bytes_done.saturating_add(count);
                            reporter.maybe_emit(BackupPhase::Compressing);
                        };
                        {
                            let mut reader = ChunkReader {
                                file,
                                buffer: vec![0u8; BUFFER_SIZE],
                                position: 0,
                                filled: 0,
                                control,
                                on_bytes: &mut on_bytes,
                            };
                            if let Err(err) =
                                builder.append_data(&mut header, &entry.archive_path, &mut reader)
                            {
                                if control.is_cancelled() {
                                    return Err(EngineError::Cancelled);
                                }
                                return Err(EngineError::Io(err));
                            }
                        }
                    }
                }
                reporter.files_done += 1;
                reporter.maybe_emit(BackupPhase::Compressing);
            }
        }
    }
    builder.finish()?;
    let encoder = builder.into_inner()?;
    let buffered = encoder.finish()?;
    let file = buffered
        .into_inner()
        .map_err(|err| EngineError::Io(err.into_error()))?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod cancel_tests {
    use super::*;

    #[test]
    fn a_cancelled_read_ends_the_copy_instead_of_retrying() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        fs::write(&path, vec![7u8; 1024]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let control = JobControl::new();
            control.cancel();
            let mut reader = ChunkReader {
                file: File::open(path).unwrap(),
                buffer: vec![0u8; 64],
                position: 0,
                filled: 0,
                control: &control,
                on_bytes: &mut |_| {},
            };
            let _ = tx.send(io::copy(&mut reader, &mut io::sink()).is_err());
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }
}
