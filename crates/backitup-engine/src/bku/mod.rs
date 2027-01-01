//! Incremental backups kept in one `.bku` file.
//!
//! Content is stored once, as chunks known by their SHA-256. Every restore
//! point has a complete list of its files, so nothing is replayed to restore.

mod format;
mod read;
mod rewrite;
mod write;

#[cfg(test)]
mod tests;

pub use format::KDF_LOG_N;
pub use read::{Archive, CheckReport, ItemInfo, Restore, RestoreOptions, RestoreReport, Version};
pub use rewrite::{change_password, rewrite, Rewrite};
pub use write::{backup, BackupRequest, Outcome};

use format::BlockMeta;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The extension of a backup file.
pub const EXTENSION: &str = "bku";

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Catalog {
    pub points: Vec<Point>,
    pub blocks: Vec<BlockMeta>,
    pub chunks: Vec<Chunk>,
    pub next_id: u64,
    /// When every file was last read again and every block checked.
    pub checked_ms: i64,
    /// Every chosen path and the name it was given, kept so neither changes.
    #[serde(default)]
    pub names: Vec<Root>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Chunk {
    /// SHA-256 of the content.
    pub h: String,
    /// Index into `blocks`, offset in the unpacked block, and length.
    pub b: u32,
    pub o: u32,
    pub n: u32,
}

/// One moment that can be restored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Point {
    pub id: u64,
    pub time_ms: i64,
    pub files: u64,
    pub bytes: u64,
    /// Blocks holding the file list.
    pub(crate) list: Vec<u32>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct List {
    pub roots: Vec<Root>,
    pub entries: Vec<Entry>,
}

/// A chosen file or folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Root {
    /// The top folder it appears as when restored elsewhere.
    pub name: String,
    /// Where it was.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// Index into `roots`.
    pub r: u32,
    /// Path below the root with `/`; empty for the root itself.
    pub p: String,
    pub d: bool,
    pub s: u64,
    /// Modified time in nanoseconds since 1970.
    pub m: i64,
    /// Content, as chunk hashes in order.
    pub c: Vec<String>,
    /// Set when this is an earlier version kept because the file could not
    /// be read: when that version was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<i64>,
}

impl List {
    /// The path shown to people and used inside a chosen restore folder.
    pub fn shown(&self, entry: &Entry) -> String {
        let name = self
            .roots
            .get(entry.r as usize)
            .map_or("", |root| root.name.as_str());
        if entry.p.is_empty() {
            name.to_string()
        } else {
            format!("{name}/{}", entry.p)
        }
    }

    /// Where the entry was on disk.
    pub fn original(&self, entry: &Entry) -> String {
        let root = self
            .roots
            .get(entry.r as usize)
            .map_or("", |root| root.path.as_str());
        if entry.p.is_empty() {
            root.to_string()
        } else {
            let root = root.trim_end_matches(['\\', '/']);
            format!("{root}\\{}", entry.p.replace('/', "\\"))
        }
    }
}

impl Catalog {
    pub fn chunk_map(&self) -> HashMap<&str, &Chunk> {
        self.chunks
            .iter()
            .map(|chunk| (chunk.h.as_str(), chunk))
            .collect()
    }
}

const DAY_MS: i64 = 86_400_000;

/// Which points to keep: all from the last `days`, the newest one older than
/// that (what the files looked like then), and always the latest.
pub(crate) fn keep(points: &[Point], now_ms: i64, days: u32) -> Vec<bool> {
    let cutoff = now_ms.saturating_sub(i64::from(days).saturating_mul(DAY_MS));
    let boundary = points
        .iter()
        .rposition(|point| point.time_ms < cutoff)
        .unwrap_or(0);
    (0..points.len())
        .map(|index| index >= boundary || index + 1 == points.len())
        .collect()
}
