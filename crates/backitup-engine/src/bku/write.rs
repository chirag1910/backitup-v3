//! One backup run: find what changed, add it to the end of the file, and make
//! it current by writing the catalog and footer.

use super::format::{self, damaged, hex, sha, Header, Key, Packed, CHUNK, HEADER_LEN};
use super::{keep, BlockMeta, Catalog, Chunk, Entry, List, Point, Root, DAY_MS};
use crate::scanner::{name_key, scan_sources};
use crate::types::{
    ArchiveEntry, BackupPhase, BackupPlan, BackupProgress, EntryKind, SkippedEntry,
};
use crate::{temp_output_path, EngineError, JobControl};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
/// Every file is read again, and every block checked, this often.
const CHECK_EVERY_MS: i64 = 30 * DAY_MS;

pub struct BackupRequest<'a> {
    pub keep_days: u32,
    pub now_ms: i64,
    pub password: Option<&'a str>,
    /// Password cost, `KDF_LOG_N` outside tests.
    pub log_n: u8,
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// The new restore point, or `None` when nothing had changed.
    pub point: Option<Point>,
    pub total_files: u64,
    pub total_bytes: u64,
    pub total_directories: u64,
    /// Files whose content had to be read.
    pub read_files: u64,
    pub read_bytes: u64,
    /// Size of the backup file afterwards.
    pub file_bytes: u64,
    pub added_bytes: u64,
    pub skipped: Vec<SkippedEntry>,
    pub expired: usize,
    pub warnings: Vec<String>,
}

struct Job {
    /// Index of the entry being built.
    entry: usize,
    path: PathBuf,
}

enum Message {
    Block {
        packed: Packed,
        /// Hash, offset and length of each chunk inside.
        chunks: Vec<(String, u32, u32)>,
    },
    File {
        entry: usize,
        result: Result<(Vec<String>, u64, i64), String>,
    },
    Fatal(EngineError),
}

fn nanos(time: Option<SystemTime>) -> i64 {
    match time.map(|time| time.duration_since(UNIX_EPOCH)) {
        Some(Ok(after)) => after.as_nanos().min(i64::MAX as u128) as i64,
        Some(Err(before)) => -(before.duration().as_nanos().min(i64::MAX as u128) as i64),
        None => 0,
    }
}

const ONLINE_ONLY: &str = "only stored online, so it was not downloaded";

/// Reading a file that only exists in the cloud would download it.
#[cfg(windows)]
fn online_only(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_attributes() & (OFFLINE | RECALL_ON_DATA_ACCESS) != 0)
}

#[cfg(not(windows))]
fn online_only(_path: &Path) -> bool {
    false
}

/// Others may read the file while it is written, but not write or delete it.
pub(super) fn open_for_writing(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.open(path)
}

/// Removes a half-written new file.
struct Unfinished(Option<PathBuf>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

struct Opened {
    file: File,
    header: Header,
    key: Option<Key>,
    catalog: Catalog,
    /// Where the next block goes.
    end: u64,
    sequence: u64,
}

/// Open the file for adding to, or start a new one beside its final name.
fn open(
    path: &Path,
    request: &BackupRequest<'_>,
    unfinished: &mut Unfinished,
) -> Result<Opened, EngineError> {
    if path.exists() {
        let mut file = open_for_writing(path)?;
        let header = Header::read(&mut file)?;
        if header.encrypted != request.password.is_some() {
            return Err(EngineError::EncryptionDiffers {
                file_encrypted: header.encrypted,
            });
        }
        let key = header.unlock(request.password)?;
        let (footer, bytes) = format::last_footer(&mut file, &header.id)?;
        let catalog = format::decode_meta(&bytes, key.as_ref(), &header.id)?;
        // Whatever follows the last good footer is never cut off: it may be
        // a damaged newer part. New data goes after it, and tidying drops it.
        let end = file.metadata()?.len().max(footer.end());
        return Ok(Opened {
            file,
            header,
            key,
            catalog,
            end,
            sequence: footer.sequence,
        });
    }
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp = temp_output_path(path);
    let mut file = File::create(&temp)?;
    unfinished.0 = Some(temp.clone());
    let (header, key) = Header::new(request.password, request.log_n)?;
    file.write_all(&header.bytes())?;
    drop(file);
    Ok(Opened {
        file: open_for_writing(&temp)?,
        header,
        key,
        catalog: Catalog::default(),
        end: HEADER_LEN,
        sequence: 0,
    })
}

pub(super) fn load_list(
    file: &mut File,
    catalog: &Catalog,
    point: &Point,
    key: Option<&Key>,
    id: &format::FileId,
) -> Result<List, EngineError> {
    let mut bytes = Vec::new();
    for &index in &point.list {
        let meta = catalog
            .blocks
            .get(index as usize)
            .ok_or_else(|| damaged("a file list is missing"))?;
        bytes.extend(format::read_block(file, meta, key, id)?);
        // A made-up file could name one block over and over.
        if bytes.len() > 1 << 30 {
            return Err(damaged("a file list is too large"));
        }
    }
    serde_json::from_slice(&bytes).map_err(|_| damaged("a file list cannot be read"))
}

/// Append a block and record it. Returns its index.
pub(super) fn append(
    file: &mut File,
    end: &mut u64,
    blocks: &mut Vec<BlockMeta>,
    packed: &Packed,
) -> Result<u32, EngineError> {
    file.seek(SeekFrom::Start(*end))?;
    file.write_all(&packed.bytes)?;
    blocks.push(BlockMeta {
        o: *end,
        n: packed.bytes.len() as u32,
        r: packed.raw,
        z: packed.compressed,
        h: hex(&sha(&packed.bytes)),
    });
    *end += packed.bytes.len() as u64;
    Ok((blocks.len() - 1) as u32)
}

/// Store a file list in as many blocks as it needs.
pub(super) fn append_list(
    file: &mut File,
    end: &mut u64,
    blocks: &mut Vec<BlockMeta>,
    list: &List,
    key: Option<&Key>,
    id: &format::FileId,
) -> Result<Vec<u32>, EngineError> {
    let json = serde_json::to_vec(list).map_err(|err| EngineError::Io(err.into()))?;
    json.chunks(CHUNK)
        .map(|piece| append(file, end, blocks, &format::pack(piece, key, id)?))
        .collect()
}

/// Run a backup into `plan.output_path`. On any error the file is left as it
/// was, and a new file is not left behind.
pub fn backup(
    plan: &BackupPlan,
    request: &BackupRequest<'_>,
    control: &JobControl,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<Outcome, EngineError> {
    if plan.sources.is_empty() {
        return Err(EngineError::InvalidPlan(
            "no files or folders are selected for backup".into(),
        ));
    }
    let mut unfinished = Unfinished(None);
    let mut opened = open(&plan.output_path, request, &mut unfinished)?;
    let start = opened.end;
    let mut last = None;
    let result = run(
        plan,
        request,
        control,
        &mut |state| {
            last = Some(state.clone());
            progress(state);
        },
        &mut opened,
    );
    match result {
        Ok(mut outcome) => {
            if outcome.point.is_none() && unfinished.0.is_none() {
                outcome.file_bytes = opened.file.metadata()?.len();
            }
            if let Some(temp) = unfinished.0.clone() {
                drop(opened);
                crate::replace_file(&temp, &plan.output_path)?;
                unfinished.0 = None;
            }
            // Only now is the backup in place.
            if let Some(mut state) = last {
                state.phase = BackupPhase::Completed;
                state.current_file = None;
                state.archive_bytes = outcome.file_bytes;
                progress(state);
            }
            Ok(outcome)
        }
        Err(err) => {
            if unfinished.0.is_none() {
                let _ = opened.file.set_len(start);
            }
            Err(err)
        }
    }
}

fn run(
    plan: &BackupPlan,
    request: &BackupRequest<'_>,
    control: &JobControl,
    progress: &mut dyn FnMut(BackupProgress),
    opened: &mut Opened,
) -> Result<Outcome, EngineError> {
    let started = Instant::now();
    let mut report = BackupProgress {
        phase: BackupPhase::Scanning,
        files_done: 0,
        files_total: 0,
        bytes_done: 0,
        bytes_total: 0,
        current_file: None,
        elapsed: Duration::ZERO,
        speed_bytes_per_sec: 0.0,
        archive_bytes: opened.end,
        preload_hit_files: 0,
        preload_hit_bytes: 0,
    };
    progress(report.clone());
    let start = opened.end;
    let id = opened.header.id;
    let key = opened.key;
    let mut outcome = Outcome::default();

    let previous_point = opened.catalog.points.last().cloned();
    let previous = match &previous_point {
        Some(point) => match load_list(&mut opened.file, &opened.catalog, point, key.as_ref(), &id)
        {
            Ok(list) => list,
            // Start the comparison afresh rather than never backing up again.
            Err(EngineError::DamagedArchive(_)) => {
                outcome
                    .warnings
                    .push("The latest file list was damaged, so every file was read again.".into());
                List::default()
            }
            Err(err) => return Err(err),
        },
        None => List::default(),
    };

    let check = request.now_ms - opened.catalog.checked_ms >= CHECK_EVERY_MS;
    if opened.catalog.points.is_empty() {
        opened.catalog.checked_ms = request.now_ms;
    } else if check {
        drop_damaged(opened, &mut outcome.warnings, control)?;
        opened.catalog.checked_ms = request.now_ms;
    }

    let mut last_emit = Instant::now();
    // Names given on earlier dates, including by files written before they
    // were recorded.
    let known: HashMap<String, String> = previous
        .roots
        .iter()
        .chain(&opened.catalog.names)
        .map(|root| (name_key(&root.path), root.name.clone()))
        .collect();
    let scan = scan_sources(plan, &known, control, &mut |files, bytes, path| {
        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            report.files_done = files;
            report.bytes_done = bytes;
            report.current_file = path;
            progress(report.clone());
            last_emit = Instant::now();
        }
    })?;
    outcome.skipped = scan.skipped;

    // Match files by where they are on disk, not by their name in the list.
    let before: HashMap<String, &Entry> = previous
        .entries
        .iter()
        .map(|entry| (previous.original(entry).to_lowercase(), entry))
        .collect();
    let stored: HashSet<String> = opened.catalog.chunks.iter().map(|c| c.h.clone()).collect();
    // A file edited in the same instant as the last run could keep its time.
    let recent = previous_point.as_ref().map_or(i64::MIN, |point| {
        (point.time_ms - 2000).saturating_mul(1_000_000)
    });

    let mut roots: Vec<Root> = Vec::new();
    let mut entries: Vec<Option<Entry>> = Vec::with_capacity(scan.entries.len());
    let mut sources: Vec<&ArchiveEntry> = Vec::with_capacity(scan.entries.len());
    let mut jobs = Vec::new();
    let mut read_total = 0u64;
    for item in &scan.entries {
        control.checkpoint()?;
        let (name, below) = item
            .archive_path
            .split_once('/')
            .unwrap_or((item.archive_path.as_str(), ""));
        let root = match roots.iter().position(|root| root.name == name) {
            Some(index) => index,
            None => {
                let mut path = item.source.as_path();
                for _ in below.split('/').filter(|part| !part.is_empty()) {
                    path = path.parent().unwrap_or(path);
                }
                roots.push(Root {
                    name: name.to_string(),
                    path: path.to_string_lossy().to_string(),
                });
                roots.len() - 1
            }
        };
        // A folder's own time changes whenever anything is created in it, and
        // is not restored, so it does not count as a change.
        let folder = item.kind == EntryKind::Directory;
        let modified = if folder { 0 } else { nanos(item.modified) };
        let mut entry = Entry {
            r: root as u32,
            p: below.to_string(),
            d: folder,
            s: if folder { 0 } else { item.size },
            m: modified,
            c: Vec::new(),
            old: None,
        };
        let found = before.get(&item.source.to_string_lossy().to_lowercase());
        if entry.d {
            entries.push(Some(entry));
        } else if let Some(old) = found.filter(|old| {
            !check
                && !old.d
                && old.old.is_none()
                && old.s == item.size
                && old.m == modified
                && modified < recent
                && old.c.iter().all(|hash| stored.contains(hash))
        }) {
            entry.c = old.c.clone();
            entries.push(Some(entry));
        } else {
            jobs.push(Job {
                entry: entries.len(),
                path: item.source.clone(),
            });
            read_total = read_total.saturating_add(item.size);
            entries.push(Some(entry));
        }
        sources.push(item);
    }

    report.phase = BackupPhase::Compressing;
    report.files_done = 0;
    report.files_total = jobs.len() as u64;
    report.bytes_done = 0;
    report.bytes_total = read_total;
    report.current_file = None;
    progress(report.clone());

    let failed = read_files(
        plan,
        control,
        progress,
        &mut report,
        opened,
        &jobs,
        &mut entries,
        started,
    )?;
    outcome.read_files = report.files_done;
    outcome.read_bytes = report.bytes_done;

    // A file that could not be read keeps its last stored version, marked.
    let carried = |old: &Entry| {
        let mut entry = old.clone();
        entry.old = old
            .old
            .or(previous_point.as_ref().map(|point| point.time_ms));
        entry
    };
    for (index, reason) in failed {
        let path = sources[index].source.clone();
        // Never downloading these is our own choice, not a fault to stop for.
        if !plan.skip_files_on_error && reason != ONLINE_ONLY {
            return Err(EngineError::Io(io::Error::other(format!(
                "cannot read {}: {reason}",
                path.display()
            ))));
        }
        let root = entries[index].as_ref().map_or(0, |entry| entry.r);
        entries[index] = before
            .get(&path.to_string_lossy().to_lowercase())
            .filter(|old| !old.d)
            .map(|old| Entry {
                r: root,
                ..carried(old)
            });
        outcome.skipped.push(SkippedEntry { path, reason });
    }
    let mut entries: Vec<Entry> = entries.into_iter().flatten().collect();

    // So does everything under a folder or drive that is not available.
    let mut present: HashSet<String> = HashSet::new();
    let mut list = List {
        roots,
        entries: Vec::new(),
    };
    for entry in &entries {
        present.insert(list.original(entry).to_lowercase());
    }
    for skipped in &outcome.skipped {
        let lost = skipped.path.to_string_lossy().to_lowercase();
        let lost = lost.trim_end_matches('\\');
        for old in &previous.entries {
            let original = previous.original(old).to_lowercase();
            let under = original == lost || original.starts_with(&format!("{lost}\\"));
            if !under || !present.insert(original) {
                continue;
            }
            let Some(root) = previous.roots.get(old.r as usize) else {
                continue;
            };
            let index = match list.roots.iter().position(|r| r.path == root.path) {
                Some(index) => index,
                None => {
                    let mut root = root.clone();
                    let base = root.name.clone();
                    let mut number = 2;
                    while list.roots.iter().any(|r| r.name == root.name) {
                        root.name = format!("{base} ({number})");
                        number += 1;
                    }
                    list.roots.push(root);
                    list.roots.len() - 1
                }
            };
            entries.push(Entry {
                r: index as u32,
                ..carried(old)
            });
        }
    }
    entries.sort_by(|a, b| (a.r, &a.p).cmp(&(b.r, &b.p)));
    list.entries = entries;

    let files = list.entries.iter().filter(|entry| !entry.d);
    outcome.total_files = files.clone().count() as u64;
    outcome.total_directories = list.entries.iter().filter(|entry| entry.d).count() as u64;
    outcome.total_bytes = files.fold(0, |total, entry| total.saturating_add(entry.s));

    let unchanged = previous_point.is_some() && list == previous && opened.end == start;
    if unchanged && !check {
        opened.file.set_len(start)?;
        outcome.file_bytes = start;
        return Ok(outcome);
    }

    control.checkpoint()?;
    report.phase = BackupPhase::Finalizing;
    report.current_file = None;
    progress(report.clone());

    let catalog = &mut opened.catalog;
    if !unchanged {
        for root in &list.roots {
            let key = name_key(&root.path);
            if !catalog.names.iter().any(|one| name_key(&one.path) == key) {
                catalog.names.push(root.clone());
            }
        }
        let blocks = append_list(
            &mut opened.file,
            &mut opened.end,
            &mut catalog.blocks,
            &list,
            key.as_ref(),
            &id,
        )?;
        let point = Point {
            id: catalog.next_id,
            time_ms: request.now_ms,
            files: outcome.total_files,
            bytes: outcome.total_bytes,
            list: blocks,
        };
        catalog.next_id += 1;
        catalog.points.push(point.clone());
        outcome.point = Some(point);

        // Expiry waits once when the clock is far ahead of the last backup,
        // so one wrong date cannot empty the history.
        let gap = previous_point
            .as_ref()
            .map_or(0, |last| request.now_ms - last.time_ms);
        if gap > i64::from(request.keep_days) * DAY_MS {
            outcome.warnings.push(
                "It is a long time since the last backup, so nothing old was removed this time."
                    .into(),
            );
        } else {
            let kept = keep(&catalog.points, request.now_ms, request.keep_days);
            outcome.expired = kept.iter().filter(|kept| !**kept).count();
            let mut kept = kept.into_iter();
            catalog.points.retain(|_| kept.next().unwrap_or(true));
        }
    }

    opened.sequence += 1;
    let bytes = format::encode_meta(&opened.catalog, key.as_ref(), &id)?;
    // The new data reaches the disk before anything points at it.
    opened.file.sync_data()?;
    let footer = format::write_end(&mut opened.file, opened.end, &bytes, opened.sequence, &id)?;
    // Read the new part back.
    for meta in opened.catalog.blocks.iter().filter(|meta| meta.o >= start) {
        format::read_block(&mut opened.file, meta, key.as_ref(), &id)?;
    }
    outcome.file_bytes = footer.end();
    outcome.added_bytes = footer.end() - start;
    Ok(outcome)
}

/// Forget blocks that no longer read back, so their content is stored again.
fn drop_damaged(
    opened: &mut Opened,
    warnings: &mut Vec<String>,
    control: &JobControl,
) -> Result<(), EngineError> {
    let mut bad = HashSet::new();
    for (index, meta) in opened.catalog.blocks.iter().enumerate() {
        control.checkpoint()?;
        if format::read_block(
            &mut opened.file,
            meta,
            opened.key.as_ref(),
            &opened.header.id,
        )
        .is_err()
        {
            bad.insert(index as u32);
        }
    }
    if !bad.is_empty() {
        opened
            .catalog
            .chunks
            .retain(|chunk| !bad.contains(&chunk.b));
        warnings.push(
            "Part of the backup file was damaged. Files that still exist were stored again; \
             older dates may be incomplete."
                .into(),
        );
    }
    Ok(())
}

/// Read, hash, compress and append the files in `jobs`. Returns those that
/// could not be read.
#[allow(clippy::too_many_arguments)]
fn read_files(
    plan: &BackupPlan,
    control: &JobControl,
    progress: &mut dyn FnMut(BackupProgress),
    report: &mut BackupProgress,
    opened: &mut Opened,
    jobs: &[Job],
    entries: &mut [Option<Entry>],
    started: Instant,
) -> Result<Vec<(usize, String)>, EngineError> {
    let id = opened.header.id;
    let key = opened.key;
    // Chunks whose blocks were dropped as damaged are not in the catalog.
    let known: Mutex<HashSet<String>> = Mutex::new(
        opened
            .catalog
            .chunks
            .iter()
            .map(|chunk| chunk.h.clone())
            .collect(),
    );
    let readers = match &plan.preload {
        Some(config) => {
            // Each reader can hold about two blocks and one waiting.
            let fits = (config.capacity_bytes / (3 * CHUNK as u64)).max(1);
            (config.workers as u64).min(fits).max(1) as usize
        }
        None => 1,
    };
    let next = AtomicUsize::new(0);
    let read = AtomicU64::new(0);
    let current = Mutex::new(None::<String>);
    let mut failed = Vec::new();

    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel::<Message>(readers);
        for _ in 0..readers {
            let sender = sender.clone();
            let (known, next, read, current) = (&known, &next, &read, &current);
            let key = key.as_ref();
            scope.spawn(move || {
                let mut reader = Reader {
                    sender,
                    known,
                    read,
                    control,
                    key,
                    id,
                    block: Vec::new(),
                    chunks: Vec::new(),
                };
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::SeqCst)) {
                    if let Ok(mut current) = current.lock() {
                        *current = Some(job.path.to_string_lossy().to_string());
                    }
                    if reader.file(job).is_err() {
                        return;
                    }
                }
                let _ = reader.flush();
            });
        }
        drop(sender);

        let mut result = Ok(());
        loop {
            // Stop receiving on an error; the readers then stop sending.
            if result.is_err() {
                break;
            }
            let message = receiver.recv_timeout(PROGRESS_INTERVAL);
            report.bytes_done = read.load(Ordering::SeqCst);
            report.elapsed = started.elapsed();
            report.speed_bytes_per_sec =
                report.bytes_done as f64 / report.elapsed.as_secs_f64().max(0.001);
            report.current_file = current.lock().ok().and_then(|current| current.clone());
            report.archive_bytes = opened.end;
            progress(report.clone());
            match message {
                Ok(Message::Block { packed, chunks }) => {
                    result =
                        append(
                            &mut opened.file,
                            &mut opened.end,
                            &mut opened.catalog.blocks,
                            &packed,
                        )
                        .map(|block| {
                            opened.catalog.chunks.extend(
                                chunks
                                    .into_iter()
                                    .map(|(h, o, n)| Chunk { h, b: block, o, n }),
                            );
                        });
                }
                Ok(Message::File {
                    entry,
                    result: file,
                }) => {
                    report.files_done += 1;
                    match file {
                        Ok((chunks, size, modified)) => {
                            if let Some(entry) = entries[entry].as_mut() {
                                entry.c = chunks;
                                entry.s = size;
                                entry.m = modified;
                            }
                        }
                        Err(reason) => failed.push((entry, reason)),
                    }
                }
                Ok(Message::Fatal(err)) => result = Err(err),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(receiver);
        result
    })?;
    control.checkpoint()?;
    Ok(failed)
}

struct Reader<'a> {
    sender: mpsc::SyncSender<Message>,
    known: &'a Mutex<HashSet<String>>,
    read: &'a AtomicU64,
    control: &'a JobControl,
    key: Option<&'a Key>,
    id: format::FileId,
    /// New content not yet packed, and where each chunk is in it.
    block: Vec<u8>,
    chunks: Vec<(String, u32, u32)>,
}

/// The run is over: nothing is listening any more.
struct Stopped;

impl Reader<'_> {
    fn send(&self, message: Message) -> Result<(), Stopped> {
        self.sender.send(message).map_err(|_| Stopped)
    }

    fn flush(&mut self) -> Result<(), Stopped> {
        if self.chunks.is_empty() {
            return Ok(());
        }
        let raw = std::mem::take(&mut self.block);
        let chunks = std::mem::take(&mut self.chunks);
        match format::pack(&raw, self.key, &self.id) {
            Ok(packed) => self.send(Message::Block { packed, chunks }),
            Err(err) => self.send(Message::Fatal(err)),
        }
    }

    fn file(&mut self, job: &Job) -> Result<(), Stopped> {
        if self.control.checkpoint().is_err() {
            return Err(Stopped);
        }
        let result = self.content(&job.path)?;
        self.send(Message::File {
            entry: job.entry,
            result,
        })
    }

    /// The chunk hashes, size and modified time of a file.
    #[allow(clippy::type_complexity)]
    fn content(&mut self, path: &Path) -> Result<Result<(Vec<String>, u64, i64), String>, Stopped> {
        if online_only(path) {
            return Ok(Err(ONLINE_ONLY.into()));
        }
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(err) => return Ok(Err(err.to_string())),
        };
        let before = file.metadata().ok();
        let mut hashes = Vec::new();
        let mut size = 0u64;
        loop {
            if self.control.checkpoint().is_err() {
                return Err(Stopped);
            }
            let mut piece = Vec::new();
            if let Err(err) = (&mut file).take(CHUNK as u64).read_to_end(&mut piece) {
                return Ok(Err(err.to_string()));
            }
            if piece.is_empty() {
                break;
            }
            size += piece.len() as u64;
            self.read.fetch_add(piece.len() as u64, Ordering::SeqCst);
            let hash = hex(&sha(&piece));
            hashes.push(hash.clone());
            let new = self
                .known
                .lock()
                .is_ok_and(|mut known| known.insert(hash.clone()));
            if new {
                self.chunks
                    .push((hash, self.block.len() as u32, piece.len() as u32));
                self.block.extend_from_slice(&piece);
                if self.block.len() >= CHUNK {
                    self.flush()?;
                }
            }
        }
        let after = file.metadata().ok();
        let modified = nanos(before.as_ref().and_then(|meta| meta.modified().ok()));
        let changed = after
            .as_ref()
            .is_none_or(|meta| meta.len() != size || nanos(meta.modified().ok()) != modified);
        // A file that changed while it was read is read again next time.
        Ok(Ok((hashes, size, if changed { 0 } else { modified })))
    }
}
