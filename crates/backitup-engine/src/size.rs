//! What a backup would take in, added up folder by folder, so the big ones can
//! be found and left out before running it.

use crate::scanner::scan_sources;
use crate::types::{BackupPlan, EntryKind};
use crate::{EngineError, JobControl};
use std::collections::HashMap;
use std::path::PathBuf;

/// The most entries listed for one folder; the rest are only added up.
const LISTED: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SizeItem {
    pub path: PathBuf,
    pub folder: bool,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SizeFolder {
    /// Largest first.
    pub items: Vec<SizeItem>,
    /// How many smaller entries are not listed, and their size.
    pub rest: u64,
    pub rest_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SizeReport {
    pub files: u64,
    pub bytes: u64,
    /// Items that could not be read, so are not counted.
    pub unread: u64,
    /// The selected folders and files.
    pub top: SizeFolder,
    pub folders: HashMap<PathBuf, SizeFolder>,
}

/// Look over the sources as a backup would, without reading or writing files.
pub fn measure(
    plan: &BackupPlan,
    control: &JobControl,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<SizeReport, EngineError> {
    let mut plan = plan.clone();
    // One unreadable file should not hide the sizes of all the others.
    plan.skip_files_on_error = true;
    let scan = scan_sources(
        &plan,
        &Default::default(),
        control,
        &mut |files, bytes, _| on_progress(files, bytes),
    )?;

    let mut totals: HashMap<PathBuf, (u64, u64)> = HashMap::new();
    let mut listed: HashMap<PathBuf, Vec<SizeItem>> = HashMap::new();
    let mut top = Vec::new();
    for entry in &scan.entries {
        control.checkpoint()?;
        let folder = entry.kind == EntryKind::Directory;
        let is_source = plan.sources.contains(&entry.source);
        let item = SizeItem {
            path: entry.source.clone(),
            folder,
            bytes: if folder { 0 } else { entry.size },
            files: u64::from(!folder),
        };
        if !folder {
            let mut at = entry.source.as_path();
            // A selected file has no folder of its own to count towards.
            while !plan.sources.iter().any(|source| source == at) {
                let Some(parent) = at.parent() else { break };
                let total = totals.entry(parent.to_path_buf()).or_default();
                total.0 += entry.size;
                total.1 += 1;
                at = parent;
            }
        }
        if is_source {
            top.push(item);
        } else if let Some(parent) = entry.source.parent() {
            listed.entry(parent.to_path_buf()).or_default().push(item);
        }
    }

    let rank = |mut items: Vec<SizeItem>| {
        for item in items.iter_mut().filter(|item| item.folder) {
            if let Some(&(bytes, files)) = totals.get(&item.path) {
                item.bytes = bytes;
                item.files = files;
            }
        }
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        let kept = items.len().min(LISTED);
        let rest = items.split_off(kept);
        SizeFolder {
            items,
            rest: rest.len() as u64,
            rest_bytes: rest.iter().map(|item| item.bytes).sum(),
        }
    };
    Ok(SizeReport {
        files: scan.total_files,
        bytes: scan.total_bytes,
        unread: scan.skipped.len() as u64,
        top: rank(top),
        folders: listed
            .into_iter()
            .map(|(path, items)| (path, rank(items)))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ArchiveFormat, CompressionLevel};
    use std::fs;

    fn plan(sources: Vec<PathBuf>, exclusions: &[&str], output: PathBuf) -> BackupPlan {
        BackupPlan {
            sources,
            exclusions: exclusions.iter().map(ToString::to_string).collect(),
            output_path: output,
            format: ArchiveFormat::Zip,
            compression: CompressionLevel::Normal,
            skip_files_on_error: false,
            respect_gitignore: false,
            preload: None,
        }
    }

    #[test]
    fn folders_add_up_and_the_largest_come_first() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("work");
        fs::create_dir_all(root.join("big/deeper")).unwrap();
        fs::create_dir_all(root.join("skipped")).unwrap();
        fs::write(root.join("big/deeper/a.bin"), vec![0; 3000]).unwrap();
        fs::write(root.join("big/b.bin"), vec![0; 1000]).unwrap();
        fs::write(root.join("note.txt"), vec![0; 10]).unwrap();
        fs::write(root.join("skipped/c.bin"), vec![0; 9000]).unwrap();
        let single = temp.path().join("single.txt");
        fs::write(&single, vec![0; 5]).unwrap();

        let report = measure(
            &plan(
                vec![root.clone(), single.clone()],
                &["skipped"],
                temp.path().join("out.zip"),
            ),
            &JobControl::new(),
            &mut |_, _| {},
        )
        .unwrap();

        assert_eq!((report.files, report.bytes), (4, 4015));
        let top: Vec<_> = report
            .top
            .items
            .iter()
            .map(|i| (&i.path, i.bytes))
            .collect();
        assert_eq!(top, [(&root, 4010), (&single, 5)]);
        let inside = &report.folders[&root].items;
        assert_eq!(inside.len(), 2);
        assert_eq!(
            (inside[0].path.clone(), inside[0].bytes, inside[0].files),
            (root.join("big"), 4000, 2)
        );
        assert_eq!(report.folders[&root.join("big")].items[0].bytes, 3000);
    }

    #[test]
    fn a_crowded_folder_lists_the_largest_and_adds_up_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("many");
        fs::create_dir_all(&root).unwrap();
        for index in 0..(LISTED + 3) {
            fs::write(root.join(format!("{index:03}")), vec![0; index]).unwrap();
        }
        let report = measure(
            &plan(vec![root.clone()], &[], temp.path().join("out.zip")),
            &JobControl::new(),
            &mut |_, _| {},
        )
        .unwrap();
        let folder = &report.folders[&root];
        assert_eq!(folder.items.len(), LISTED);
        assert_eq!((folder.rest, folder.rest_bytes), (3, 3));
    }
}
