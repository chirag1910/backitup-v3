use crate::types::{ArchiveEntry, BackupPlan, EntryKind, SkippedEntry};
use crate::{temp_output_path, EngineError, JobControl};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use walkdir::WalkDir;

pub(crate) struct ScanResult {
    pub entries: Vec<ArchiveEntry>,
    pub total_files: u64,
    pub total_directories: u64,
    pub total_bytes: u64,
    pub skipped: Vec<SkippedEntry>,
}

/// Exclusion rules support both original-style substring matches (for example
/// `node_modules`) and glob patterns (for example `**/*.tmp` or `cache/**`).
pub(crate) struct ExclusionMatcher {
    globs: Option<GlobSet>,
    substrings: Vec<String>,
}

impl ExclusionMatcher {
    pub fn new(patterns: &[String]) -> Result<Self, EngineError> {
        let mut builder = GlobSetBuilder::new();
        let mut glob_count = 0usize;
        let mut substrings = Vec::new();
        for raw in patterns {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.replace('\\', "/");
            if normalized.contains(['*', '?', '[', '{']) {
                let mut add = |pattern: &str| -> Result<(), EngineError> {
                    let glob = GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .case_insensitive(true)
                        .build()
                        .map_err(|err| {
                            EngineError::InvalidPlan(format!(
                                "invalid exclusion {trimmed:?}: {err}"
                            ))
                        })?;
                    builder.add(glob);
                    glob_count += 1;
                    Ok(())
                };
                add(&normalized)?;
                // Patterns like `*.tmp` or `cache/**` are written relative to
                // the selected source root, so also match them at any depth.
                let anchored = normalized.starts_with("**/")
                    || normalized.starts_with('/')
                    || normalized.as_bytes().get(1) == Some(&b':');
                if !anchored {
                    add(&format!("**/{normalized}"))?;
                }
            } else {
                substrings.push(normalized.to_lowercase());
            }
        }
        let globs = if glob_count > 0 {
            Some(builder.build().map_err(|err| {
                EngineError::InvalidPlan(format!("invalid exclusion pattern: {err}"))
            })?)
        } else {
            None
        };
        Ok(Self { globs, substrings })
    }

    pub fn matches(&self, absolute: &Path, archive_path: &str) -> bool {
        let absolute_normalized = absolute.to_string_lossy().replace('\\', "/");
        let absolute_lower = absolute_normalized.to_lowercase();
        if self
            .substrings
            .iter()
            .any(|part| absolute_lower.contains(part) || archive_path.to_lowercase().contains(part))
        {
            return true;
        }
        if let Some(globs) = &self.globs {
            if globs.is_match(&absolute_normalized) || globs.is_match(archive_path) {
                return true;
            }
        }
        false
    }
}

fn sanitize_archive_base(source: &Path) -> String {
    let raw = match source.file_name() {
        Some(name) => name.to_string_lossy().to_string(),
        None => {
            // Drive roots such as C:\ have no file name. Give them a stable,
            // human-readable folder instead of an empty archive path.
            let text = source.to_string_lossy();
            let cleaned: String = text
                .trim_end_matches(['\\', '/'])
                .trim_end_matches(':')
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
                .collect();
            if cleaned.is_empty() {
                "root".into()
            } else {
                format!("{cleaned}_drive")
            }
        }
    };
    let mut cleaned: String = raw
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    while cleaned.ends_with(' ') || cleaned.ends_with('.') {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "source".into()
    } else {
        cleaned
    }
}

fn unique_archive_base(source: &Path, used: &mut HashSet<String>) -> String {
    let base = sanitize_archive_base(source);
    let mut candidate = base.clone();
    let mut index = 2usize;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{base} ({index})");
        index += 1;
    }
    candidate
}

fn canonical_or_original(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Avoid archiving the archive currently being produced (including a stale
/// hidden temp file when the save folder is itself one of the sources).
fn is_output_artifact(path: &Path, output: &Path, temp: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let Some(output_name) = output.file_name() else {
        return false;
    };
    let temp_name = temp.file_name();
    let name_matches = name == output_name || Some(name) == temp_name;
    if !name_matches {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let output_parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    canonical_or_original(parent) == canonical_or_original(output_parent)
}

pub(crate) fn scan_sources(
    plan: &BackupPlan,
    control: &JobControl,
    on_progress: &mut dyn FnMut(u64, u64, Option<String>),
) -> Result<ScanResult, EngineError> {
    let matcher = Arc::new(ExclusionMatcher::new(&plan.exclusions)?);
    let temp = temp_output_path(&plan.output_path);
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    let mut total_files = 0u64;
    let mut total_directories = 0u64;
    let mut total_bytes = 0u64;
    let mut used_bases = HashSet::new();
    let mut seen_sources = HashSet::new();

    for source in &plan.sources {
        control.checkpoint()?;
        let source_key = source.to_string_lossy().to_lowercase();
        if !seen_sources.insert(source_key) {
            continue;
        }
        let metadata = match fs::symlink_metadata(source) {
            Ok(metadata) => metadata,
            Err(err) => {
                if plan.skip_files_on_error {
                    skipped.push(SkippedEntry {
                        path: source.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
                return Err(EngineError::InvalidPlan(format!(
                    "cannot read source {}: {err}",
                    source.display()
                )));
            }
        };
        if metadata.file_type().is_symlink() {
            skipped.push(SkippedEntry {
                path: source.clone(),
                reason: "symbolic links and junctions are not followed".into(),
            });
            continue;
        }
        let base = unique_archive_base(source, &mut used_bases);
        if metadata.is_file() {
            if matcher.matches(source, &base)
                || is_output_artifact(source, &plan.output_path, &temp)
            {
                continue;
            }
            entries.push(ArchiveEntry {
                source: source.clone(),
                archive_path: base,
                kind: EntryKind::File,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            });
            total_files += 1;
            total_bytes = total_bytes.saturating_add(metadata.len());
            on_progress(
                total_files,
                total_bytes,
                Some(source.to_string_lossy().to_string()),
            );
            continue;
        }
        if !metadata.is_dir() {
            let reason = "not a regular file or directory".to_string();
            if plan.skip_files_on_error {
                skipped.push(SkippedEntry {
                    path: source.clone(),
                    reason,
                });
                continue;
            }
            return Err(EngineError::InvalidPlan(format!(
                "{reason}: {}",
                source.display()
            )));
        }

        if plan.respect_gitignore {
            scan_gitaware_directory(
                plan,
                control,
                source,
                &base,
                Arc::clone(&matcher),
                &mut entries,
                &mut skipped,
                &mut total_files,
                &mut total_directories,
                &mut total_bytes,
                on_progress,
            )?;
            continue;
        }

        let mut walker = WalkDir::new(source)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(item) = walker.next() {
            control.checkpoint()?;
            let dir_entry = match item {
                Ok(entry) => entry,
                Err(err) => {
                    let path = err
                        .path()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| source.clone());
                    if plan.skip_files_on_error {
                        skipped.push(SkippedEntry {
                            path,
                            reason: err.to_string(),
                        });
                        continue;
                    }
                    return Err(EngineError::InvalidPlan(format!(
                        "cannot read {path_display}: {err}",
                        path_display = path.display()
                    )));
                }
            };
            let relative = dir_entry
                .path()
                .strip_prefix(source)
                .unwrap_or(dir_entry.path());
            let archive_path = if relative.as_os_str().is_empty() {
                base.clone()
            } else {
                format!("{}/{}", base, relative.to_string_lossy().replace('\\', "/"))
            };
            if matcher.matches(dir_entry.path(), &archive_path) {
                if dir_entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            if is_output_artifact(dir_entry.path(), &plan.output_path, &temp) {
                if dir_entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            let file_type = dir_entry.file_type();
            if file_type.is_symlink() {
                skipped.push(SkippedEntry {
                    path: dir_entry.path().to_path_buf(),
                    reason: "symbolic links and junctions are not followed".into(),
                });
                continue;
            }
            if file_type.is_dir() {
                let modified = dir_entry.metadata().ok().and_then(|m| m.modified().ok());
                entries.push(ArchiveEntry {
                    source: dir_entry.path().to_path_buf(),
                    archive_path,
                    kind: EntryKind::Directory,
                    size: 0,
                    modified,
                });
                total_directories += 1;
                continue;
            }
            if file_type.is_file() {
                let metadata = match dir_entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(err) => {
                        if plan.skip_files_on_error {
                            skipped.push(SkippedEntry {
                                path: dir_entry.path().to_path_buf(),
                                reason: err.to_string(),
                            });
                            continue;
                        }
                        return Err(EngineError::InvalidPlan(format!(
                            "cannot read metadata for {}: {err}",
                            dir_entry.path().display()
                        )));
                    }
                };
                entries.push(ArchiveEntry {
                    source: dir_entry.path().to_path_buf(),
                    archive_path,
                    kind: EntryKind::File,
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                });
                total_files += 1;
                total_bytes = total_bytes.saturating_add(metadata.len());
                on_progress(
                    total_files,
                    total_bytes,
                    Some(dir_entry.path().to_string_lossy().to_string()),
                );
                continue;
            }
            // Sockets, devices and other special filesystem objects have no
            // meaningful byte stream to archive.
            if plan.skip_files_on_error {
                skipped.push(SkippedEntry {
                    path: dir_entry.path().to_path_buf(),
                    reason: "special filesystem object".into(),
                });
            } else {
                return Err(EngineError::InvalidPlan(format!(
                    "unsupported filesystem object: {}",
                    dir_entry.path().display()
                )));
            }
        }
    }

    Ok(ScanResult {
        entries,
        total_files,
        total_directories,
        total_bytes,
        skipped,
    })
}

/// Walk a selected folder using the same ignore hierarchy as Git. Hidden
/// files are not hidden merely for being hidden; only paths ignored by
/// `.gitignore` files (and `.git/info/exclude`) are skipped. `.git` itself is
/// repository metadata, not working-tree content, so it is pruned as well.
///
/// BackItUp's own substring/glob exclusions and output-artifact protection
/// still apply on top. This branch is only used for folder sources; an
/// explicitly selected file is always included.
#[allow(clippy::too_many_arguments)]
fn scan_gitaware_directory(
    plan: &BackupPlan,
    control: &JobControl,
    source: &Path,
    base: &str,
    matcher: Arc<ExclusionMatcher>,
    entries: &mut Vec<ArchiveEntry>,
    skipped: &mut Vec<SkippedEntry>,
    total_files: &mut u64,
    total_directories: &mut u64,
    total_bytes: &mut u64,
    on_progress: &mut dyn FnMut(u64, u64, Option<String>),
) -> Result<(), EngineError> {
    let temp = temp_output_path(&plan.output_path);
    let source_for_filter = source.to_path_buf();
    let base_for_filter = base.to_string();
    let output_for_filter = plan.output_path.clone();
    let temp_for_filter = temp.clone();
    let matcher_for_filter = Arc::clone(&matcher);

    let mut builder = ignore::WalkBuilder::new(source);
    builder
        // Standard filters would also hide every dotfile and read `.ignore`
        // files. Git does neither, so enable only the Git-specific layers.
        .standard_filters(false)
        .hidden(false)
        .parents(true)
        .ignore(false)
        .git_global(false)
        .git_ignore(true)
        .git_exclude(true)
        .require_git(true)
        .follow_links(false)
        .sort_by_file_name(|left, right| left.cmp(right))
        .filter_entry(move |entry| {
            let path = entry.path();
            if entry.depth() > 0
                && path.file_name().is_some_and(|name| name == ".git")
                && entry.file_type().is_some_and(|kind| kind.is_dir())
            {
                return false;
            }
            let relative = path.strip_prefix(&source_for_filter).unwrap_or(path);
            let archive_path = if relative.as_os_str().is_empty() {
                base_for_filter.clone()
            } else {
                format!(
                    "{}/{}",
                    base_for_filter,
                    relative.to_string_lossy().replace('\\', "/")
                )
            };
            if matcher_for_filter.matches(path, &archive_path) {
                return false;
            }
            !is_output_artifact(path, &output_for_filter, &temp_for_filter)
        });

    for item in builder.build() {
        control.checkpoint()?;
        let dir_entry = match item {
            Ok(entry) => entry,
            Err(err) => {
                let path = ignore_error_path(&err)
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| source.to_path_buf());
                if plan.skip_files_on_error {
                    skipped.push(SkippedEntry {
                        path,
                        reason: err.to_string(),
                    });
                    continue;
                }
                return Err(EngineError::InvalidPlan(format!(
                    "cannot read {}: {err}",
                    path.display()
                )));
            }
        };
        if let Some(err) = dir_entry.error() {
            let path = dir_entry.path().to_path_buf();
            if plan.skip_files_on_error {
                skipped.push(SkippedEntry {
                    path,
                    reason: err.to_string(),
                });
                continue;
            }
            return Err(EngineError::InvalidPlan(format!(
                "cannot apply ignore rules while reading {}: {err}",
                path.display()
            )));
        }

        let path = dir_entry.path();
        let relative = path.strip_prefix(source).unwrap_or(path);
        let archive_path = if relative.as_os_str().is_empty() {
            base.to_string()
        } else {
            format!("{}/{}", base, relative.to_string_lossy().replace('\\', "/"))
        };
        // The filter normally removes these before they are yielded; keep the
        // guard here as well for the root entry and future walker changes.
        if matcher.matches(path, &archive_path)
            || is_output_artifact(path, &plan.output_path, &temp)
        {
            continue;
        }

        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(err) => {
                if plan.skip_files_on_error {
                    skipped.push(SkippedEntry {
                        path: path.to_path_buf(),
                        reason: err.to_string(),
                    });
                    continue;
                }
                return Err(EngineError::InvalidPlan(format!(
                    "cannot read metadata for {}: {err}",
                    path.display()
                )));
            }
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            skipped.push(SkippedEntry {
                path: path.to_path_buf(),
                reason: "symbolic links and junctions are not followed".into(),
            });
            continue;
        }
        if file_type.is_dir() {
            entries.push(ArchiveEntry {
                source: path.to_path_buf(),
                archive_path,
                kind: EntryKind::Directory,
                size: 0,
                modified: metadata.modified().ok(),
            });
            *total_directories += 1;
            continue;
        }
        if file_type.is_file() {
            entries.push(ArchiveEntry {
                source: path.to_path_buf(),
                archive_path,
                kind: EntryKind::File,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            });
            *total_files += 1;
            *total_bytes = total_bytes.saturating_add(metadata.len());
            on_progress(
                *total_files,
                *total_bytes,
                Some(path.to_string_lossy().to_string()),
            );
            continue;
        }
        if plan.skip_files_on_error {
            skipped.push(SkippedEntry {
                path: path.to_path_buf(),
                reason: "special filesystem object".into(),
            });
        } else {
            return Err(EngineError::InvalidPlan(format!(
                "unsupported filesystem object: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn ignore_error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            ignore_error_path(err)
        }
        ignore::Error::Partial(errors) => errors.iter().find_map(ignore_error_path),
        ignore::Error::Loop { child, .. } => Some(child),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substring_and_glob_exclusions_both_work() {
        let matcher =
            ExclusionMatcher::new(&["node_modules".into(), "**/*.tmp".into(), "cache/**".into()])
                .unwrap();
        assert!(matcher.matches(
            Path::new("D:\\work\\node_modules\\x.js"),
            "work/node_modules/x.js"
        ));
        assert!(matcher.matches(Path::new("D:\\work\\a.tmp"), "work/a.tmp"));
        assert!(matcher.matches(Path::new("D:\\work\\cache\\x.bin"), "work/cache/x.bin"));
        assert!(!matcher.matches(Path::new("D:\\work\\main.rs"), "work/main.rs"));
    }

    #[test]
    fn archive_base_names_are_sanitized_and_unique() {
        let mut used = HashSet::new();
        let first = unique_archive_base(Path::new("D:\\data\\Photos"), &mut used);
        let second = unique_archive_base(Path::new("E:\\data\\Photos"), &mut used);
        assert_eq!(first, "Photos");
        assert_eq!(second, "Photos (2)");
        assert_eq!(sanitize_archive_base(Path::new("C:\\")), "C_drive");
    }
}
