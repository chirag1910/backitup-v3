//! Writing a clean copy of a backup file: to free unused space, to turn
//! encryption on or off, or to remove something from every date. The original
//! is replaced only after the new file has been read back completely.

use super::format::{self, damaged, Header, CHUNK, HEADER_LEN};
use super::read::{within, Archive};
use super::write::{append, append_list, open_for_writing};
use super::{Catalog, Chunk};
use crate::{temp_output_path, EngineError, JobControl};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub struct Rewrite<'a> {
    /// The password the file has now.
    pub password: Option<&'a str>,
    /// Encrypt with this password, or not at all. `None` keeps things as
    /// they are.
    pub encryption: Option<Option<&'a str>>,
    /// Paths on the PC to remove from every date.
    pub remove: Vec<String>,
    /// Keep only this many days, or keep every date.
    pub keep_days: Option<(u32, i64)>,
    /// Only do it when more than a quarter of the file is unused.
    pub only_if_wasteful: bool,
    pub log_n: u8,
}

struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Lock the file with a new password without rewriting its data.
pub fn change_password(path: &Path, old: &str, new: &str, log_n: u8) -> Result<(), EngineError> {
    let mut file = open_for_writing(path)?;
    let header = Header::read(&mut file)?;
    let key = header
        .unlock(Some(old))?
        .ok_or_else(|| EngineError::InvalidPlan("this backup has no password".into()))?;
    format::change_password(&mut file, &header, &key, new, log_n)
}

/// Returns the new size, or `None` when there was nothing worth doing.
pub fn rewrite(
    path: &Path,
    options: &Rewrite<'_>,
    control: &JobControl,
) -> Result<Option<u64>, EngineError> {
    // Holding this stops a backup writing to the file meanwhile.
    let lock = open_for_writing(path)?;
    let mut old = Archive::open(path, options.password)?;

    let points = match options.keep_days {
        Some((days, now)) => {
            let kept = super::keep(&old.catalog.points, now, days);
            old.catalog
                .points
                .iter()
                .zip(kept)
                .filter_map(|(point, kept)| kept.then(|| point.clone()))
                .collect()
        }
        None => old.catalog.points.clone(),
    };
    let mut lists = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for point in &points {
        control.checkpoint()?;
        let mut list = old.list(point.id)?;
        if !options.remove.is_empty() {
            let shape = list.clone();
            list.entries.retain(|entry| {
                let original = shape.original(entry);
                !options.remove.iter().any(|gone| within(&original, gone))
            });
        }
        for entry in &list.entries {
            used.extend(entry.c.iter().cloned());
        }
        lists.push(list);
    }

    if options.only_if_wasteful {
        let length = fs::metadata(path)?.len();
        let mut needed: HashSet<u32> = points.iter().flat_map(|p| p.list.clone()).collect();
        let mut live = HEADER_LEN + old.catalog_bytes;
        let mut unused_in_blocks: HashMap<u32, u64> = HashMap::new();
        for chunk in &old.catalog.chunks {
            if used.contains(&chunk.h) {
                needed.insert(chunk.b);
            } else {
                *unused_in_blocks.entry(chunk.b).or_default() += u64::from(chunk.n);
            }
        }
        for index in needed {
            if let Some(meta) = old.catalog.blocks.get(index as usize) {
                let unused = unused_in_blocks.get(&index).copied().unwrap_or(0);
                // Scale by how much of the block is still wanted.
                let share = 1.0 - unused as f64 / f64::from(meta.r.max(1));
                live += (f64::from(meta.n) * share.max(0.0)) as u64;
            }
        }
        let waste = length.saturating_sub(live);
        if waste <= length / 4 || waste < 1 << 20 {
            return Ok(None);
        }
    }

    let id = old.header.id;
    let (header, key) = match options.encryption {
        Some(password) => Header::with_id(id, password, options.log_n)?,
        None => (old.header.clone(), old.key),
    };
    let same_key = options.encryption.is_none();

    let temp = Temporary(temp_output_path(path));
    let mut file = File::create(&temp.0)?;
    file.write_all(&header.bytes())?;
    let mut end = HEADER_LEN;
    let mut catalog = Catalog {
        next_id: old.catalog.next_id,
        checked_ms: old.catalog.checked_ms,
        names: old
            .catalog
            .names
            .iter()
            .filter(|root| !options.remove.iter().any(|gone| within(&root.path, gone)))
            .cloned()
            .collect(),
        ..Default::default()
    };

    // Copy blocks that are wholly in use as they are; repack the others.
    let mut by_block: Vec<Vec<&Chunk>> = vec![Vec::new(); old.catalog.blocks.len()];
    for chunk in &old.catalog.chunks {
        by_block
            .get_mut(chunk.b as usize)
            .ok_or_else(|| damaged("a block is missing"))?
            .push(chunk);
    }
    let mut gathered = Vec::new();
    let mut placed: Vec<(String, u32, u32)> = Vec::new();
    for (index, chunks) in by_block.iter().enumerate() {
        control.checkpoint()?;
        let wanted: Vec<&&Chunk> = chunks.iter().filter(|c| used.contains(&c.h)).collect();
        if wanted.is_empty() {
            continue;
        }
        let meta = &old.catalog.blocks[index];
        if same_key && wanted.len() == chunks.len() {
            let bytes = format::read_at(&mut old.file, meta.o, u64::from(meta.n))?;
            file.seek(SeekFrom::Start(end))?;
            file.write_all(&bytes)?;
            let block = catalog.blocks.len() as u32;
            let mut meta = meta.clone();
            meta.o = end;
            end += u64::from(meta.n);
            catalog.blocks.push(meta);
            catalog.chunks.extend(wanted.iter().map(|c| Chunk {
                b: block,
                ..(**c).clone()
            }));
            continue;
        }
        let raw = format::read_block(&mut old.file, meta, old.key.as_ref(), &id)?;
        for chunk in wanted {
            let stop = (chunk.o as usize).saturating_add(chunk.n as usize);
            let data = raw
                .get(chunk.o as usize..stop)
                .ok_or_else(|| damaged("a piece of a block is missing"))?;
            placed.push((chunk.h.clone(), gathered.len() as u32, chunk.n));
            gathered.extend_from_slice(data);
            if gathered.len() >= CHUNK {
                let packed = format::pack(&gathered, key.as_ref(), &id)?;
                let block = append(&mut file, &mut end, &mut catalog.blocks, &packed)?;
                catalog
                    .chunks
                    .extend(
                        placed
                            .drain(..)
                            .map(|(h, o, n)| Chunk { h, b: block, o, n }),
                    );
                gathered.clear();
            }
        }
    }
    if !gathered.is_empty() {
        let packed = format::pack(&gathered, key.as_ref(), &id)?;
        let block = append(&mut file, &mut end, &mut catalog.blocks, &packed)?;
        catalog.chunks.extend(
            placed
                .drain(..)
                .map(|(h, o, n)| Chunk { h, b: block, o, n }),
        );
    }

    for (mut point, list) in points.into_iter().zip(lists) {
        control.checkpoint()?;
        let files = list.entries.iter().filter(|entry| !entry.d);
        point.files = files.clone().count() as u64;
        point.bytes = files.fold(0, |total, entry| total.saturating_add(entry.s));
        point.list = append_list(
            &mut file,
            &mut end,
            &mut catalog.blocks,
            &list,
            key.as_ref(),
            &id,
        )?;
        catalog.points.push(point);
    }

    let bytes = format::encode_meta(&catalog, key.as_ref(), &id)?;
    file.sync_data()?;
    let footer = format::write_end(&mut file, end, &bytes, old.sequence + 1, &id)?;
    drop(file);

    // Read the whole new file back before it takes the old one's place.
    let password = match options.encryption {
        Some(password) => password,
        None => options.password,
    };
    let mut new = Archive::open(&temp.0, password)?;
    let report = new.check(control, &mut |_, _| {})?;
    let before = old.check(control, &mut |_, _| {})?;
    if report.damaged.len() > before.damaged.len() {
        return Err(damaged("the new copy did not read back correctly"));
    }
    drop(new);
    drop(old);
    drop(lock);
    // Fails, leaving the original, if someone else has the file open.
    crate::replace_file(&temp.0, path)?;
    Ok(Some(footer.end()))
}
