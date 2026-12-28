//! What a backup leaves out.
//!
//! Patterns read like lines of a `.gitignore`, ignoring case: a name matches
//! any file or folder called exactly that, `*.tmp` matches by ending, a
//! trailing slash means folders only, a slash elsewhere ties the pattern to the
//! top of each selected folder, and `!` brings something back. A full path such
//! as `D:\work\build` means that one item and everything inside it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use globset::{GlobBuilder, GlobMatcher};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use walkdir::WalkDir;

use crate::EngineError;

struct FullPath {
    /// Lower case with forward slashes.
    path: String,
    glob: Option<GlobMatcher>,
    folders_only: bool,
}

/// A pattern as it is stored: without the spaces and quotes that come along
/// when a path is copied from Explorer.
pub fn tidy_exclusion(raw: &str) -> &str {
    raw.trim().trim_matches('"').trim()
}

pub(crate) struct ExclusionMatcher {
    full_paths: Vec<FullPath>,
    rules: Gitignore,
}

fn invalid(pattern: &str, why: impl std::fmt::Display) -> EngineError {
    EngineError::InvalidPlan(format!("invalid exclusion {pattern:?}: {why}"))
}

fn is_full_path(normalized: &str) -> bool {
    normalized.starts_with("//") || normalized.as_bytes().get(1) == Some(&b':')
}

impl ExclusionMatcher {
    pub fn new(patterns: &[String]) -> Result<Self, EngineError> {
        let mut full_paths = Vec::new();
        let mut rules = GitignoreBuilder::new("");
        rules
            .case_insensitive(true)
            .map_err(|err| invalid("", err))?;
        for raw in patterns {
            let trimmed = tidy_exclusion(raw);
            if trimmed.is_empty() {
                continue;
            }
            let mut normalized = trimmed.replace('\\', "/");
            while let Some(rest) = normalized.strip_prefix("./") {
                normalized = rest.to_string();
            }
            let (negated, body) = match normalized.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, normalized.as_str()),
            };
            if is_full_path(body) {
                if negated {
                    return Err(invalid(trimmed, "'!' works with names, not full paths"));
                }
                let folders_only = body.ends_with('/');
                let path = body.trim_end_matches('/').to_lowercase();
                // `*` and `?` cannot be part of a Windows name, so anything
                // else, brackets included, is taken as written.
                let glob = if path.contains(['*', '?']) {
                    let glob = GlobBuilder::new(&path)
                        .literal_separator(true)
                        .case_insensitive(true)
                        .build()
                        .map_err(|err| invalid(trimmed, err))?;
                    Some(glob.compile_matcher())
                } else {
                    None
                };
                full_paths.push(FullPath {
                    path,
                    glob,
                    folders_only,
                });
                continue;
            }
            // A name such as `#recycle` is not a comment here.
            let line = if normalized.starts_with('#') {
                format!("\\{normalized}")
            } else {
                normalized
            };
            rules
                .add_line(None, &line)
                .map_err(|err| invalid(trimmed, err))?;
        }
        let rules = rules.build().map_err(|err| invalid("", err))?;
        Ok(Self { full_paths, rules })
    }

    /// `archive_path` starts with the selected item's own name, which the
    /// patterns do not see unless the item is a single file.
    pub fn matches(&self, absolute: &Path, archive_path: &str, is_dir: bool) -> bool {
        if !self.full_paths.is_empty() {
            let path = absolute.to_string_lossy().replace('\\', "/").to_lowercase();
            let hit = |rule: &FullPath| match &rule.glob {
                Some(glob) => glob.is_match(&path) && (is_dir || !rule.folders_only),
                None => match path.strip_prefix(&rule.path) {
                    Some("") => is_dir || !rule.folders_only,
                    Some(rest) => rest.starts_with('/'),
                    None => false,
                },
            };
            if self.full_paths.iter().any(hit) {
                return true;
            }
        }
        let relative = match archive_path.split_once('/') {
            Some((_, inside)) => inside,
            None if is_dir => return false,
            None => archive_path,
        };
        self.rules.matched(relative, is_dir).is_ignore()
    }
}

/// Refuse a pattern that could never be used.
pub fn check_exclusion(pattern: &str) -> Result<(), EngineError> {
    ExclusionMatcher::new(&[pattern.to_string()]).map(drop)
}

/// What one pattern would leave out of the selected items.
#[derive(Clone, Debug, Default)]
pub struct ExclusionPreview {
    pub files: u64,
    pub folders: u64,
    /// A few of the matches.
    pub examples: Vec<PathBuf>,
    /// False when there was too much to look through in the time allowed.
    pub complete: bool,
}

pub fn preview_exclusion(
    sources: &[PathBuf],
    pattern: &str,
    patience: Duration,
) -> Result<ExclusionPreview, EngineError> {
    const EXAMPLES: usize = 3;
    let matcher = ExclusionMatcher::new(&[pattern.to_string()])?;
    let started = Instant::now();
    let mut found = ExclusionPreview {
        complete: true,
        ..Default::default()
    };
    for source in sources {
        let base = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "drive".into());
        let mut walker = WalkDir::new(source).follow_links(false).into_iter();
        while let Some(item) = walker.next() {
            if started.elapsed() > patience {
                found.complete = false;
                return Ok(found);
            }
            let Ok(entry) = item else {
                continue;
            };
            let inside = entry.path().strip_prefix(source).unwrap_or(entry.path());
            let archive_path = if inside.as_os_str().is_empty() {
                base.clone()
            } else {
                format!("{base}/{}", inside.to_string_lossy().replace('\\', "/"))
            };
            let is_dir = entry.file_type().is_dir();
            if !matcher.matches(entry.path(), &archive_path, is_dir) {
                continue;
            }
            if is_dir {
                found.folders += 1;
                walker.skip_current_dir();
            } else {
                found.files += 1;
            }
            if found.examples.len() < EXAMPLES {
                found.examples.push(entry.path().to_path_buf());
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left_out(pattern: &str, path: &str, is_dir: bool) -> bool {
        let matcher = ExclusionMatcher::new(&[pattern.to_string()]).unwrap();
        let inside = path["D:\\work\\".len()..].replace('\\', "/");
        matcher.matches(Path::new(path), &format!("work/{inside}"), is_dir)
    }

    #[test]
    fn names_match_whole_names_only() {
        assert!(left_out("temp", "D:\\work\\temp", true));
        assert!(left_out("Temp", "D:\\work\\a\\temp", false));
        assert!(!left_out("temp", "D:\\work\\templates", true));
        assert!(!left_out("temp", "D:\\work\\attempt.docx", false));
        assert!(left_out("#recycle", "D:\\work\\#recycle", true));
    }

    #[test]
    fn full_paths_cover_that_item_and_what_is_inside() {
        let rule = "D:\\work\\build";
        assert!(left_out(rule, "D:\\work\\build", true));
        assert!(left_out(rule, "d:\\Work\\build\\x.o", false));
        assert!(!left_out(rule, "D:\\work\\build.rs", false));
        assert!(!left_out(rule, "D:\\work\\build-notes", true));
        assert!(left_out("D:/work/build/", "D:\\work\\build", true));
        assert!(!left_out("D:/work/build/", "D:\\work\\build", false));
        assert!(left_out(
            "D:\\work\\a [1].txt",
            "D:\\work\\a [1].txt",
            false
        ));
        assert!(left_out("D:\\work\\*.log", "D:\\work\\x.log", false));
        assert!(!left_out("D:\\work\\*.log", "D:\\work\\a\\x.log", false));
    }

    #[test]
    fn patterns_read_like_gitignore() {
        assert!(left_out("*.tmp", "D:\\work\\a\\b.TMP", false));
        assert!(left_out("build/", "D:\\work\\a\\build", true));
        assert!(!left_out("build\\", "D:\\work\\build", false));
        assert!(left_out("/docs", "D:\\work\\docs", true));
        assert!(!left_out("/docs", "D:\\work\\a\\docs", true));
        assert!(left_out("src/gen", "D:\\work\\src\\gen", true));
        assert!(left_out("**/cache/**", "D:\\work\\a\\cache\\x", false));
        let both = ExclusionMatcher::new(&["*.log".into(), "!keep.log".into()]).unwrap();
        assert!(both.matches(Path::new("D:\\work\\a.log"), "work/a.log", false));
        assert!(!both.matches(Path::new("D:\\work\\keep.log"), "work/keep.log", false));
    }

    #[test]
    fn the_preview_counts_what_would_be_left_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/a")).unwrap();
        std::fs::write(dir.path().join("x.tmp"), "1").unwrap();
        std::fs::write(dir.path().join("node_modules/a/y.tmp"), "1").unwrap();
        let sources = [dir.path().to_path_buf()];
        let all = Duration::from_secs(30);
        let folders = preview_exclusion(&sources, "node_modules", all).unwrap();
        assert_eq!((folders.folders, folders.files), (1, 0));
        let files = preview_exclusion(&sources, "*.tmp", all).unwrap();
        assert_eq!((files.folders, files.files, files.complete), (0, 2, true));
    }

    #[test]
    fn what_people_paste_or_type_is_understood() {
        assert!(left_out("\"D:\\work\\build\"", "D:\\work\\build", true));
        assert!(left_out("  build  ", "D:\\work\\build", true));
        assert!(left_out(".\\build", "D:\\work\\build", true));
        assert!(left_out("src\\gen\\", "D:\\work\\src\\gen", true));
        assert!(left_out(".git", "D:\\work\\a\\.git", true));
        assert!(!left_out(".git", "D:\\work\\a\\.github", true));
        assert!(!left_out(".git", "D:\\work\\a\\.gitignore", false));
        assert!(left_out(".env*", "D:\\work\\.env.local", false));
        assert!(left_out("My Photos", "D:\\work\\my photos", true));
        assert!(left_out("résumé.docx", "D:\\work\\Résumé.DOCX", false));
    }

    #[test]
    fn wildcards_stay_inside_one_name() {
        assert!(left_out("*.log", "D:\\work\\.log", false));
        assert!(!left_out("*.log", "D:\\work\\a.log.txt", false));
        assert!(!left_out("*.log", "D:\\work\\catalog", false));
        assert!(left_out("data?.csv", "D:\\work\\data1.csv", false));
        assert!(!left_out("data?.csv", "D:\\work\\data10.csv", false));
        assert!(!left_out("a*b", "D:\\work\\a\\b", false));
        assert!(left_out("file[0-9].txt", "D:\\work\\file7.txt", false));
        assert!(!left_out("file[0-9].txt", "D:\\work\\filex.txt", false));
        assert!(left_out("*cache*", "D:\\work\\MyCacheDir", true));
    }

    #[test]
    fn double_stars_and_slashes_reach_the_levels_they_should() {
        assert!(left_out("**/gen", "D:\\work\\gen", true));
        assert!(left_out("**/gen", "D:\\work\\a\\b\\gen", true));
        assert!(left_out("a/**/z", "D:\\work\\a\\z", false));
        assert!(left_out("a/**/z", "D:\\work\\a\\b\\c\\z", false));
        assert!(left_out("build/**", "D:\\work\\build\\x", false));
        assert!(!left_out("build/**", "D:\\work\\build", true));
        assert!(!left_out("src/gen", "D:\\work\\a\\src\\gen", true));
        assert!(left_out("src/*.rs", "D:\\work\\src\\a.rs", false));
        assert!(!left_out("src/*.rs", "D:\\work\\src\\b\\a.rs", false));
    }

    #[test]
    fn full_paths_on_shares_and_drives() {
        let matcher = ExclusionMatcher::new(&["\\\\nas\\home\\old".into()]).unwrap();
        assert!(matcher.matches(Path::new("\\\\NAS\\home\\old\\a"), "home/old/a", false));
        assert!(!matcher.matches(Path::new("\\\\nas\\home\\older"), "home/older", true));
        let drive = ExclusionMatcher::new(&["E:\\".into()]).unwrap();
        assert!(drive.matches(Path::new("E:\\anything"), "E_drive/anything", false));
        assert!(!drive.matches(Path::new("D:\\anything"), "D_drive/anything", false));
    }

    #[test]
    fn the_selected_item_itself_is_only_left_out_by_its_full_path() {
        let names = ExclusionMatcher::new(&["temp".into()]).unwrap();
        // A folder someone chose stays, whatever it is called.
        assert!(!names.matches(Path::new("D:\\temp"), "temp", true));
        // A single chosen file follows the patterns.
        assert!(names.matches(Path::new("D:\\temp"), "temp", false));
        let full = ExclusionMatcher::new(&["D:\\temp".into()]).unwrap();
        assert!(full.matches(Path::new("D:\\temp"), "temp", true));
    }

    #[test]
    fn several_patterns_apply_in_order() {
        let order = ExclusionMatcher::new(&["!keep.log".into(), "*.log".into()]).unwrap();
        assert!(order.matches(Path::new("D:\\work\\keep.log"), "work/keep.log", false));
        let none = ExclusionMatcher::new(&["".into(), "   ".into()]).unwrap();
        assert!(!none.matches(Path::new("D:\\work\\a"), "work/a", false));
    }

    #[test]
    fn patterns_that_cannot_work_are_refused() {
        assert!(check_exclusion("!D:\\work\\a").is_err());
        assert!(check_exclusion("*.tmp").is_ok());
        assert!(check_exclusion("D:\\work\\a [1]{2}").is_ok());
    }

    /// Run a real backup and list what went into it.
    fn backed_up(patterns: &[&str], respect_gitignore: bool) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        for file in [
            "main.rs",
            "notes.txt",
            "temp/a.txt",
            "templates/b.html",
            "build/out.o",
            "build.rs",
            "src/gen/c.rs",
            "src/lib.rs",
            "web/node_modules/d.js",
            "logs/x.log",
            "logs/keep.log",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        // Its own repository, so no .gitignore further up has a say.
        std::fs::create_dir(root.join(".git")).unwrap();
        let full = |text: &str| text.replace("{root}", &root.to_string_lossy());
        let plan = crate::BackupPlan {
            sources: vec![root.clone()],
            exclusions: patterns.iter().map(|p| full(p)).collect(),
            output_path: dir.path().join("out.zip"),
            format: crate::ArchiveFormat::Zip,
            compression: crate::CompressionLevel::Fast,
            skip_files_on_error: false,
            respect_gitignore,
            preload: None,
        };
        let control = std::sync::Arc::new(crate::JobControl::new());
        let outcome = crate::run_backup(&plan, control, &mut |_| {}).unwrap();
        let back = dir.path().join("back");
        crate::extract_archive(
            &outcome.archive_path,
            &back,
            false,
            &crate::JobControl::new(),
            &mut |_| {},
        )
        .unwrap();
        let inside = back.join("proj");
        let mut names: Vec<String> = WalkDir::new(&inside)
            .into_iter()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| {
                let path = entry.path().strip_prefix(&inside).unwrap();
                path.to_string_lossy().replace('\\', "/")
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_backup_leaves_out_exactly_what_was_asked() {
        for gitignore in [false, true] {
            let all = backed_up(&[], gitignore);
            assert_eq!(all.len(), 11, "gitignore {gitignore}: {all:?}");
            let without = |patterns: &[&str]| {
                let kept = backed_up(patterns, gitignore);
                let mut gone = all.clone();
                gone.retain(|name| !kept.contains(name));
                gone
            };
            assert_eq!(without(&["temp"]), ["temp/a.txt"]);
            assert_eq!(without(&["build/"]), ["build/out.o"]);
            assert_eq!(without(&["{root}\\build"]), ["build/out.o"]);
            assert_eq!(without(&["{root}\\notes.txt"]), ["notes.txt"]);
            assert_eq!(without(&["node_modules"]), ["web/node_modules/d.js"]);
            assert_eq!(
                without(&["*.rs", "!lib.rs"]),
                ["build.rs", "main.rs", "src/gen/c.rs"]
            );
            assert_eq!(without(&["logs/*", "!keep.log"]), ["logs/x.log"]);
            // As with Git, nothing comes back from a folder that is left out.
            assert_eq!(
                without(&["logs", "!keep.log"]),
                ["logs/keep.log", "logs/x.log"]
            );
            assert_eq!(without(&["/gen"]), [""; 0]);
            assert_eq!(without(&["src/gen"]), ["src/gen/c.rs"]);
        }
    }
}
