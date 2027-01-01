//! Error log, settings reset, damaged-database recovery and update checks.

use crate::{AppService, Result, ServiceError};
use backitup_core::{AppConfig, DATABASE_FILE};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ERROR_LOG_FILE: &str = "error.log";
const LOG_LIMIT: u64 = 1024 * 1024;

pub fn error_log_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ERROR_LOG_FILE)
}

/// Append one line to the error log. Best effort: logging never fails a job.
/// One previous file is kept once the log passes 1 MB.
pub fn append_error(data_dir: &Path, context: &str, message: &str) {
    append_log(data_dir, ERROR_LOG_FILE, &format!("{context}: {message}"));
}

/// Append one line to a log in the data folder, keeping it from growing forever.
pub fn append_log(data_dir: &Path, name: &str, message: &str) {
    let _ = fs::create_dir_all(data_dir);
    let path = data_dir.join(name);
    if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > LOG_LIMIT {
        let _ = fs::rename(&path, data_dir.join(format!("{name}.old")));
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
        let _ = writeln!(file, "[{now}] {line}");
    }
}

/// Move a database that cannot be opened out of the way so a new one can be
/// created. Nothing is deleted. Returns the new name of the database file.
pub fn set_database_aside(data_dir: &Path) -> std::io::Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let target = data_dir.join(format!("{DATABASE_FILE}.broken-{stamp}"));
    fs::rename(data_dir.join(DATABASE_FILE), &target)?;
    for side in ["-wal", "-shm"] {
        let from = data_dir.join(format!("{DATABASE_FILE}{side}"));
        if from.exists() {
            let mut to = target.clone().into_os_string();
            to.push(side);
            fs::rename(from, to)?;
        }
    }
    Ok(target)
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UpdateStatus {
    pub current: String,
    pub latest: String,
    pub newer: bool,
    pub release_url: String,
    /// What "Update now" downloads, when the release carries it.
    pub installer: Option<Installer>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Installer {
    pub name: String,
    pub url: String,
    pub checksums_url: String,
}

/// The setup program and its checksum list, only from this release's own files.
fn installer_in(repo: &str, release: &serde_json::Value) -> Option<Installer> {
    let from = format!("https://github.com/{repo}/releases/download/");
    let find = |wanted: &dyn Fn(&str) -> bool| {
        release["assets"].as_array()?.iter().find_map(|asset| {
            let name = asset["name"].as_str()?;
            let url = asset["browser_download_url"].as_str()?;
            (wanted(name) && url.starts_with(&from)).then(|| (name.to_string(), url.to_string()))
        })
    };
    let (name, url) = find(&|name| {
        name.starts_with("BackItUp-Setup-") && name.ends_with(".exe") && !name.contains(['/', '\\'])
    })?;
    let (_, checksums_url) = find(&|name| name == "SHA256SUMS.txt")?;
    Some(Installer {
        name,
        url,
        checksums_url,
    })
}

/// The hash listed for `name` in a `sha256sum` style file.
fn listed_hash(list: &str, name: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name && hash.len() == 64)
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Download the setup program into `folder` and check it against the release's
/// checksum. Blocks; call off the UI thread.
pub fn download_installer(installer: &Installer, folder: &Path) -> Result<std::path::PathBuf> {
    let failed = |err: reqwest::Error| ServiceError::Config(format!("download failed: {err}"));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(300))
        .user_agent("BackItUp-update")
        .build()
        .map_err(failed)?;
    let fetch = |url: &str| {
        client
            .get(url)
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(failed)
    };
    let list = fetch(&installer.checksums_url)?.text().map_err(failed)?;
    let expected = listed_hash(&list, &installer.name)
        .ok_or_else(|| ServiceError::Config("the release has no checksum".into()))?;
    let bytes = fetch(&installer.url)?.bytes().map_err(failed)?;
    let actual: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != expected {
        return Err(ServiceError::Config(
            "the download does not match its checksum".into(),
        ));
    }
    fs::create_dir_all(folder)?;
    let path = folder.join(&installer.name);
    fs::write(&path, &bytes)?;
    Ok(path)
}

/// Accept `owner/name` only, so the value cannot change the request's host or path.
pub fn valid_repo(repo: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(repo.split_once('/'), Some((owner, name)) if part(owner) && part(name))
}

/// The configured repository, else the one this program was built from.
pub fn update_repo(config: &AppConfig) -> Option<String> {
    let configured = config.general.update_repo.trim();
    let chosen = if configured.is_empty() {
        option_env!("BACKITUP_UPDATE_REPO")
            .or(option_env!("GITHUB_REPOSITORY"))
            .unwrap_or("")
    } else {
        configured
    };
    valid_repo(chosen).then(|| chosen.to_string())
}

fn version_parts(tag: &str) -> Option<[u64; 3]> {
    let core = tag.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = [0u64; 3];
    for (index, piece) in core.split('.').enumerate() {
        *parts.get_mut(index)? = piece.parse().ok()?;
    }
    Some(parts)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((version_parts(latest), version_parts(current)), (Some(l), Some(c)) if l > c)
}

/// Ask GitHub for the latest published release. Blocks; call off the UI thread.
pub fn check_for_update(repo: &str) -> Result<UpdateStatus> {
    if !valid_repo(repo) {
        return Err(ServiceError::InvalidInput(
            "the release repository must look like owner/name".into(),
        ));
    }
    let failed = |err: reqwest::Error| ServiceError::Config(format!("update check failed: {err}"));
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("BackItUp-update-check")
        .build()
        .map_err(failed)?
        .get(format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .send()
        .map_err(failed)?;
    if response.status().as_u16() == 404 {
        return Err(ServiceError::NotFound(format!(
            "no public release was found for {repo}"
        )));
    }
    let body: serde_json::Value = response
        .error_for_status()
        .map_err(failed)?
        .json()
        .map_err(failed)?;
    let latest = body["tag_name"]
        .as_str()
        .ok_or_else(|| ServiceError::Config("the release has no tag".into()))?;
    let current = env!("CARGO_PKG_VERSION");
    Ok(UpdateStatus {
        current: current.into(),
        latest: latest.into(),
        newer: is_newer(latest, current),
        release_url: format!("https://github.com/{repo}/releases/latest"),
        installer: installer_in(repo, &body),
    })
}

impl AppService {
    pub fn log_error(&self, context: &str, message: &str) {
        append_error(self.data_dir(), context, message);
    }

    /// Return the options of every plan to their defaults. Where its backups go
    /// and how they are protected stay: the folder, names, password switch, days
    /// kept and destinations. Registered daily tasks are removed first, so the
    /// settings never disagree with Windows.
    pub fn reset_settings(&self) -> Result<()> {
        for plan in self.plans()? {
            let theirs = self.for_plan(plan.id)?;
            let current = theirs.load_config()?;
            if current.schedule.enabled {
                let exe = std::env::current_exe().map_err(|err| {
                    ServiceError::Config(format!("cannot locate the program: {err}"))
                })?;
                theirs.configure_schedule(false, &current.schedule.times(), &exe)?;
            }
            let mut config = AppConfig::default();
            // Resetting these would move the backup file, take its protection
            // away, drop history or quietly stop the copies.
            config.backup.save_location = current.backup.save_location;
            config.backup.archive_name = current.backup.archive_name;
            config.backup.encrypt = current.backup.encrypt;
            config.backup.keep_days = current.backup.keep_days;
            config.upload.auto_upload = current.upload.auto_upload;
            config.upload.connector_ids = current.upload.connector_ids;
            config.upload.remote_name = current.upload.remote_name;
            theirs.save_config(&config)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_releases_own_installer_is_used() {
        let release = |url: &str| {
            serde_json::json!({ "assets": [
                { "name": "BackItUp-Setup-9.0.0.exe", "browser_download_url": url },
                { "name": "SHA256SUMS.txt",
                  "browser_download_url": "https://github.com/a/b/releases/download/v9/SHA256SUMS.txt" },
            ]})
        };
        let good = "https://github.com/a/b/releases/download/v9/BackItUp-Setup-9.0.0.exe";
        assert!(installer_in("a/b", &release(good)).is_some());
        assert!(installer_in("a/b", &release("https://example.com/x.exe")).is_none());
        let hash = "A".repeat(64);
        let list = format!("{hash}  BackItUp-Setup-9.0.0.exe\n");
        assert_eq!(
            listed_hash(&list, "BackItUp-Setup-9.0.0.exe"),
            Some("a".repeat(64))
        );
        assert_eq!(listed_hash(&list, "other.exe"), None);
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.9.0"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn repo_names_cannot_escape_the_url() {
        assert!(valid_repo("someone/back.it-up"));
        for bad in ["", "a", "a/b/c", "../b", "a/..", "a/b?x=1", "a b/c"] {
            assert!(!valid_repo(bad), "{bad}");
        }
    }

    #[test]
    fn error_log_appends_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        append_error(dir.path(), "backup", "first\nline");
        let log = error_log_path(dir.path());
        assert!(fs::read_to_string(&log)
            .unwrap()
            .contains("backup: first line"));
        fs::write(&log, vec![b'x'; LOG_LIMIT as usize + 1]).unwrap();
        append_error(dir.path(), "backup", "second");
        assert!(dir.path().join("error.log.old").is_file());
        assert!(fs::read_to_string(&log).unwrap().contains("second"));
    }

    #[test]
    fn a_damaged_database_is_renamed_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(DATABASE_FILE), b"junk").unwrap();
        let moved = set_database_aside(dir.path()).unwrap();
        assert_eq!(fs::read(moved).unwrap(), b"junk");
        assert!(!dir.path().join(DATABASE_FILE).exists());
    }
}
