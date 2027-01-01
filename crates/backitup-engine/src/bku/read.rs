//! Opening a backup file: looking through it, restoring and checking.

use super::format::{self, damaged, hex, sha, Header, Key, MAX_BLOCK};
use super::write::load_list;
use super::{Catalog, Chunk, Entry, List, Point};
use crate::restore::{sanitize_archive_path, write_regular_file, FileWriteOutcome};
use crate::{EngineError, ExtractProgress, JobControl};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// A file or folder as it was at one restore point.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemInfo {
    /// `folder/sub/file.txt`, starting with the chosen file or folder.
    pub path: String,
    /// Where it was on the PC.
    pub original: String,
    pub folder: bool,
    pub size: u64,
    pub modified_ms: i64,
    /// Set when this is an earlier version, kept because it could not be read.
    pub old_since_ms: Option<i64>,
}

/// One of the forms a file has had.
#[derive(Clone, Debug)]
pub struct Version {
    /// The first restore point that holds it.
    pub point: Point,
    pub size: u64,
    pub modified_ms: i64,
}

/// Where restored files go.
#[derive(Clone, Debug)]
pub enum Restore {
    Folder(PathBuf),
    /// Back where each file was.
    Original,
}

#[derive(Clone, Debug)]
pub struct RestoreOptions {
    pub point: u64,
    /// Paths as shown; a folder brings everything in it. Empty means all.
    pub paths: Vec<String>,
    /// Files taken from another restore point in place of how they were at
    /// `point`. Everything is restored only when this and `paths` are empty.
    pub versions: Vec<(u64, String)>,
    pub to: Restore,
    pub overwrite: bool,
}

#[derive(Debug, Default)]
pub struct RestoreReport {
    pub restored: u64,
    pub bytes: u64,
    pub kept_existing: u64,
    /// Files given another name because theirs differs from one already
    /// restored only by letter case.
    pub renamed: Vec<String>,
    /// Path and reason for each file that could not be restored.
    pub failed: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct CheckReport {
    pub bytes_checked: u64,
    /// Restore points with files that can no longer be read, and how many.
    pub damaged: Vec<(Point, u64)>,
}

pub struct Archive {
    pub(super) file: File,
    pub(super) header: Header,
    pub(super) key: Option<Key>,
    pub(super) catalog: Catalog,
    pub(super) sequence: u64,
    /// Size of the contents page in use.
    pub(super) catalog_bytes: u64,
    path: PathBuf,
}

/// Unpacked blocks kept while restoring. Files were read several at a time,
/// so neighbours in a list are spread over many blocks; keeping only one
/// would unpack the same block again for almost every file.
const BLOCKS_KEPT: usize = 32;

/// The contents of one file, unpacked a block at a time.
struct Content<'a> {
    file: &'a mut File,
    catalog: &'a Catalog,
    chunks: &'a HashMap<&'a str, &'a Chunk>,
    key: Option<&'a Key>,
    id: &'a format::FileId,
    wanted: std::slice::Iter<'a, String>,
    /// Blocks unpacked lately, the one in use last.
    blocks: &'a mut Vec<(u32, Vec<u8>)>,
    /// Range of the current chunk still to hand out.
    left: std::ops::Range<usize>,
}

impl Content<'_> {
    fn next_chunk(&mut self) -> Result<bool, EngineError> {
        let Some(hash) = self.wanted.next() else {
            return Ok(false);
        };
        let chunk = self
            .chunks
            .get(hash.as_str())
            .ok_or_else(|| damaged("part of this file is no longer in the backup"))?;
        if let Some(at) = self.blocks.iter().position(|(index, _)| *index == chunk.b) {
            let found = self.blocks.remove(at);
            self.blocks.push(found);
        } else {
            let meta = self
                .catalog
                .blocks
                .get(chunk.b as usize)
                .ok_or_else(|| damaged("a block is missing"))?;
            let raw = format::read_block(self.file, meta, self.key, self.id)?;
            if self.blocks.len() >= BLOCKS_KEPT {
                self.blocks.remove(0);
            }
            self.blocks.push((chunk.b, raw));
        }
        let (start, length) = (chunk.o as usize, chunk.n as usize);
        let data = self.blocks.last().map_or(&[][..], |(_, data)| data);
        let end = start.saturating_add(length);
        if length > MAX_BLOCK || end > data.len() || hex(&sha(&data[start..end])) != *hash {
            return Err(damaged("part of this file does not match its check value"));
        }
        self.left = start..end;
        Ok(true)
    }
}

impl Read for Content<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        while self.left.is_empty() {
            if !self.next_chunk().map_err(io::Error::other)? {
                return Ok(0);
            }
        }
        let data = &self.blocks.last().expect("a chunk is loaded").1[self.left.clone()];
        let count = data.len().min(output.len());
        output[..count].copy_from_slice(&data[..count]);
        self.left.start += count;
        Ok(count)
    }
}

/// True when `path` is `chosen` or inside it.
pub(super) fn within(path: &str, chosen: &str) -> bool {
    let (path, chosen) = (path.to_lowercase(), chosen.to_lowercase());
    let chosen = chosen.trim_end_matches(['/', '\\']);
    path.strip_prefix(chosen)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

/// A name not yet used, for two files that differ only in letter case.
fn unused(path: PathBuf, used: &mut HashSet<String>) -> PathBuf {
    let mut candidate = path.clone();
    let mut number = 2;
    while !used.insert(candidate.to_string_lossy().to_lowercase()) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = match path.extension() {
            Some(extension) => format!("{stem} ({number}).{}", extension.to_string_lossy()),
            None => format!("{stem} ({number})"),
        };
        candidate = path.with_file_name(name);
        number += 1;
    }
    candidate
}

impl Archive {
    pub fn open(path: impl AsRef<Path>, password: Option<&str>) -> Result<Self, EngineError> {
        let path = path.as_ref();
        let mut file = File::open(path)?;
        let header = Header::read(&mut file)?;
        let key = header.unlock(password)?;
        let (footer, bytes) = format::last_footer(&mut file, &header.id)?;
        let catalog = format::decode_meta(&bytes, key.as_ref(), &header.id)?;
        Ok(Self {
            file,
            header,
            key,
            catalog,
            sequence: footer.sequence,
            catalog_bytes: footer.catalog_len,
            path: path.to_path_buf(),
        })
    }

    /// Which file this is and how often it has been written, read without a
    /// password, to tell copies apart.
    pub fn identity(path: impl AsRef<Path>) -> Result<(String, u64, bool), EngineError> {
        let mut file = File::open(path)?;
        let header = Header::read(&mut file)?;
        let (footer, _) = format::last_footer(&mut file, &header.id)?;
        Ok((hex(&header.id), footer.sequence, header.encrypted))
    }

    pub fn encrypted(&self) -> bool {
        self.header.encrypted
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Restore points, oldest first.
    pub fn points(&self) -> &[Point] {
        &self.catalog.points
    }

    pub(super) fn list(&mut self, point: u64) -> Result<List, EngineError> {
        let point = self
            .catalog
            .points
            .iter()
            .find(|found| found.id == point)
            .cloned()
            .ok_or_else(|| EngineError::InvalidPlan("that date is no longer kept".into()))?;
        load_list(
            &mut self.file,
            &self.catalog,
            &point,
            self.key.as_ref(),
            &self.header.id,
        )
    }

    /// Everything in one restore point.
    pub fn items(&mut self, point: u64) -> Result<Vec<ItemInfo>, EngineError> {
        let list = self.list(point)?;
        Ok(list
            .entries
            .iter()
            .map(|entry| ItemInfo {
                path: list.shown(entry),
                original: list.original(entry),
                folder: entry.d,
                size: entry.s,
                modified_ms: entry.m / 1_000_000,
                old_since_ms: entry.old,
            })
            .collect())
    }

    /// The restore points at which `path` (a file or folder, as shown) was
    /// different from the one before, oldest first.
    pub fn versions(&mut self, path: &str) -> Result<Vec<u64>, EngineError> {
        let ids: Vec<u64> = self.catalog.points.iter().map(|point| point.id).collect();
        let mut last: Vec<(String, Vec<String>, bool)> = Vec::new();
        let mut changed = Vec::new();
        for id in ids {
            let list = self.list(id)?;
            let now: Vec<_> = list
                .entries
                .iter()
                .filter(|entry| within(&list.shown(entry), path))
                .map(|entry| (list.shown(entry), entry.c.clone(), entry.d))
                .collect();
            if now != last {
                if !now.is_empty() {
                    changed.push(id);
                }
                last = now;
            }
        }
        Ok(changed)
    }

    /// Every different form the file at `path` has had, oldest first.
    pub fn history(&mut self, path: &str) -> Result<Vec<Version>, EngineError> {
        let mut found = Vec::new();
        for id in self.versions(path)? {
            let list = self.list(id)?;
            let entry = list
                .entries
                .iter()
                .find(|entry| !entry.d && list.shown(entry) == path);
            let point = self.catalog.points.iter().find(|point| point.id == id);
            if let (Some(entry), Some(point)) = (entry, point) {
                found.push(Version {
                    point: point.clone(),
                    size: entry.s,
                    modified_ms: entry.m / 1_000_000,
                });
            }
        }
        Ok(found)
    }

    pub fn restore(
        &mut self,
        options: &RestoreOptions,
        control: &JobControl,
        progress: &mut dyn FnMut(ExtractProgress),
    ) -> Result<RestoreReport, EngineError> {
        let list = self.list(options.point)?;
        let mut others = Vec::new();
        for (point, path) in &options.versions {
            others.push((path, self.list(*point)?));
        }
        let all = options.paths.is_empty() && options.versions.is_empty();
        let mut chosen: Vec<(&List, &Entry)> = list
            .entries
            .iter()
            .filter(|entry| {
                let shown = list.shown(entry);
                (all || options.paths.iter().any(|path| within(&shown, path)))
                    && !options.versions.iter().any(|(_, path)| *path == shown)
            })
            .map(|entry| (&list, entry))
            .collect();
        let mut missing = Vec::new();
        for (path, other) in &others {
            match other.entries.iter().find(|e| other.shown(e) == **path) {
                Some(entry) => chosen.push((other, entry)),
                None => missing.push(((*path).clone(), "not in that date".to_string())),
            }
        }
        let backup = fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        let started = Instant::now();
        let mut state = ExtractProgress {
            phase: "Extracting",
            files_total: chosen.iter().filter(|(_, entry)| !entry.d).count() as u64,
            bytes_total: chosen
                .iter()
                .fold(0, |total, (_, entry)| total.saturating_add(entry.s)),
            ..Default::default()
        };
        let mut last_emit = started - PROGRESS_INTERVAL;
        let mut report = RestoreReport {
            failed: missing,
            ..Default::default()
        };
        let chunks = self.catalog.chunk_map();
        let mut blocks = Vec::new();
        let mut buffer = vec![0u8; 1 << 20];
        let mut used = HashSet::new();
        if let Restore::Folder(folder) = &options.to {
            fs::create_dir_all(folder)?;
        }

        for (list, entry) in chosen {
            control.checkpoint()?;
            let shown = list.shown(entry);
            // Names from a file are never trusted to stay inside the folder.
            let safe = sanitize_archive_path(&shown)
                .ok()
                .filter(|path| !path.as_os_str().is_empty());
            let Some(relative) = safe else {
                report.failed.push((shown, "the name is not safe".into()));
                continue;
            };
            let destination = match &options.to {
                Restore::Folder(folder) => folder.join(&relative),
                Restore::Original => {
                    let original = PathBuf::from(list.original(entry));
                    let climbs = original
                        .components()
                        .any(|part| part == std::path::Component::ParentDir);
                    if !original.is_absolute() || climbs {
                        report
                            .failed
                            .push((shown, "its old place is not valid".into()));
                        continue;
                    }
                    original
                }
            };
            if entry.d {
                if let Err(err) = fs::create_dir_all(&destination) {
                    report.failed.push((shown, err.to_string()));
                }
                continue;
            }
            let wanted = destination;
            let destination = unused(wanted.clone(), &mut used);
            if destination != wanted {
                report.renamed.push(shown.clone());
            }
            if fs::canonicalize(&destination).is_ok_and(|real| real == backup) {
                report
                    .failed
                    .push((shown, "this is the backup file being read".into()));
                continue;
            }
            state.current_file = Some(shown.clone());
            let mut content = Content {
                file: &mut self.file,
                catalog: &self.catalog,
                chunks: &chunks,
                key: self.key.as_ref(),
                id: &self.header.id,
                wanted: entry.c.iter(),
                blocks: &mut blocks,
                left: 0..0,
            };
            let modified = (entry.m > 0).then(|| UNIX_EPOCH + Duration::from_nanos(entry.m as u64));
            let result = write_regular_file(
                &mut content,
                &destination,
                &relative,
                options.overwrite,
                modified,
                None,
                control,
                &mut buffer,
                &mut |count| {
                    state.bytes_done += count;
                    if last_emit.elapsed() >= PROGRESS_INTERVAL {
                        state.elapsed = started.elapsed();
                        progress(state.clone());
                        last_emit = Instant::now();
                    }
                },
            );
            match result {
                Ok(FileWriteOutcome::Extracted) => {
                    report.restored += 1;
                    report.bytes = report.bytes.saturating_add(entry.s);
                }
                Ok(FileWriteOutcome::SkippedExisting) => report.kept_existing += 1,
                Err(EngineError::Cancelled) => return Err(EngineError::Cancelled),
                Err(err) => report.failed.push((shown, err.to_string())),
            }
            state.files_done += 1;
        }
        state.elapsed = started.elapsed();
        state.current_file = None;
        progress(state);
        Ok(report)
    }

    /// Read every stored byte and say which dates are affected by damage.
    pub fn check(
        &mut self,
        control: &JobControl,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<CheckReport, EngineError> {
        let total: u64 = self.catalog.blocks.iter().map(|b| u64::from(b.r)).sum();
        let mut report = CheckReport::default();
        let mut by_block: HashMap<u32, Vec<&Chunk>> = HashMap::new();
        for chunk in &self.catalog.chunks {
            by_block.entry(chunk.b).or_default().push(chunk);
        }
        let mut good: HashSet<String> = HashSet::new();
        for (index, meta) in self.catalog.blocks.iter().enumerate() {
            control.checkpoint()?;
            if let Ok(raw) =
                format::read_block(&mut self.file, meta, self.key.as_ref(), &self.header.id)
            {
                for chunk in by_block.get(&(index as u32)).into_iter().flatten() {
                    let end = (chunk.o as usize).saturating_add(chunk.n as usize);
                    let data = raw.get(chunk.o as usize..end);
                    if data.is_some_and(|data| hex(&sha(data)) == chunk.h) {
                        good.insert(chunk.h.clone());
                    }
                }
            }
            report.bytes_checked += u64::from(meta.r);
            progress(report.bytes_checked, total);
        }
        for point in self.catalog.points.clone() {
            let lost = match self.list(point.id) {
                Ok(list) => list
                    .entries
                    .iter()
                    .filter(|entry| !entry.c.iter().all(|hash| good.contains(hash)))
                    .count() as u64,
                Err(_) => point.files.max(1),
            };
            if lost > 0 {
                report.damaged.push((point, lost));
            }
        }
        Ok(report)
    }
}
