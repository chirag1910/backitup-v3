//! The service side of `.bku` backups: which file belongs to which plan, what
//! may be done to it without asking, and what is in it.
//!
//! The rule throughout: never write over history that is not known to be this
//! plan's own. Stop and say so instead.

use crate::{AppService, Result, ServiceError};
use backitup_connectors::UploadReceipt;
use backitup_core::AppConfig;
use backitup_engine::bku::{self, Archive};
use backitup_engine::{JobControl, PreloadConfig};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The password before the latest change, for files that still have it.
pub(crate) const PREVIOUS_PASSWORD_KEY: &str = "archive-password-previous";

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Serialize, Deserialize)]
pub(crate) struct Copied {
    id: String,
    sequence: u64,
    pub remote_id: Option<String>,
    settings: serde_json::Value,
}

/// How a destination's copy compares with the backup on this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyState {
    /// Nothing has been copied there yet.
    Never,
    UpToDate,
    Behind,
    /// It holds other history, so copying waits for an answer.
    Conflict(String),
}

/// What the app remembers about a plan's backup file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Known {
    id: String,
    sequence: u64,
    encrypted: bool,
}

/// Memory to read ahead with: the chosen amount, or a quarter of what is
/// installed. Never more than three quarters, nor half of what is free.
pub fn preload_bytes(chosen_gb: f64, installed: u64, free: u64) -> u64 {
    let wanted = if chosen_gb > 0.0 {
        (chosen_gb * GIB) as u64
    } else {
        installed / 4
    };
    if installed == 0 {
        return wanted.max(GIB as u64);
    }
    wanted.min(installed / 4 * 3).min(free / 2)
}

pub(crate) fn preload(config: &AppConfig) -> Option<PreloadConfig> {
    config.backup.allow_file_preload.then(|| {
        let (installed, free) = backitup_engine::memory();
        let bytes = preload_bytes(config.backup.preload_cache_gb, installed, free);
        PreloadConfig::from_gb(bytes as f64 / GIB)
    })
}

impl AppService {
    fn known(&self, path: &Path) -> Result<Option<Known>> {
        let key = self.file_key(path)?;
        Ok(self.store()?.get_meta(&key)?.and_then(|text| {
            let mut parts = text.split('\t');
            Some(Known {
                id: parts.next()?.to_string(),
                sequence: parts.next()?.parse().ok()?,
                encrypted: parts.next()? == "1",
            })
        }))
    }

    /// Each plan remembers each place it has written to.
    fn file_key(&self, path: &Path) -> Result<String> {
        Ok(format!(
            "bku-{}|{}",
            self.store()?.plan(),
            path.to_string_lossy().to_lowercase()
        ))
    }

    /// When the backup's name or folder changes, its file goes with it.
    pub(crate) fn move_backup_file(&self, old: &Path, new: &Path) -> Result<()> {
        if old == new || !old.is_file() || new.exists() || self.known(old)?.is_none() {
            return Ok(());
        }
        let Some(_idle) = crate::run_lock::idle(self.data_dir()) else {
            return Err(ServiceError::Config(
                "wait for the running backup to finish".into(),
            ));
        };
        if let Some(parent) = new.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::rename(old, new).is_err() {
            // Another drive: the old file goes only once the copy is whole.
            let part = new.with_extension("bku.moving");
            let copied = std::fs::copy(old, &part)
                .and_then(|_| std::fs::File::options().write(true).open(&part)?.sync_all())
                .and_then(|()| std::fs::rename(&part, new));
            if let Err(err) = copied {
                let _ = std::fs::remove_file(&part);
                return Err(err.into());
            }
            std::fs::remove_file(old)?;
        }
        self.remember(new)
    }

    /// Record the file at `path` as this plan's own, as it is now.
    pub(crate) fn remember(&self, path: &Path) -> Result<()> {
        let (id, sequence, encrypted) = Archive::identity(path)?;
        let key = self.file_key(path)?;
        let store = self.store()?;
        store.set_meta(&key, &format!("{id}\t{sequence}\t{}", u8::from(encrypted)))?;
        store.set_meta(&format!("bku-file-{id}"), "1")?;
        Ok(())
    }

    /// Delete the plan's backup file, when it is being deleted with the plan.
    pub fn delete_backup_file(&self) -> Result<()> {
        match self.backup_file()? {
            Some(path) if self.known(&path)?.is_some() => Ok(std::fs::remove_file(path)?),
            _ => Ok(()),
        }
    }

    /// Continue the file that is in the backup's place, whatever wrote it.
    pub fn adopt_backup_file(&self) -> Result<()> {
        self.remember(&self.load_config()?.backup_path())
    }

    /// Make the file in the backup's place ready to be added to: ours, up to
    /// date, and locked the way the settings say. Returns what to tell.
    pub(crate) fn prepare_backup_file(
        &self,
        config: &AppConfig,
        password: Option<&str>,
        control: &JobControl,
    ) -> Result<Vec<String>> {
        let path = config.backup_path();
        let known = self.known(&path)?;
        let mut notes = Vec::new();
        if !path.exists() {
            if known.is_some() {
                notes.push(
                    "The backup file was not where it was left, so a new one was started. \
                     Dates from the old file are not in it."
                        .into(),
                );
            }
            return Ok(notes);
        }
        let (id, sequence, encrypted) = Archive::identity(&path)?;
        let Some(known) = known.filter(|known| known.id == id) else {
            return Err(ServiceError::DifferentHistory(format!(
                "{} already exists and was not made by this plan. Continue it, or choose \
                 another backup name.",
                path.display()
            )));
        };
        if sequence < known.sequence {
            return Err(ServiceError::DifferentHistory(format!(
                "{} is older than the last backup made here. Continue it, or put the newer \
                 file back.",
                path.display()
            )));
        }
        if encrypted != config.backup.encrypt {
            // Only the setting changing may change the file.
            if encrypted != known.encrypted {
                return Err(ServiceError::DifferentHistory(format!(
                    "The password protection of {} was changed outside this plan.",
                    path.display()
                )));
            }
            let current = self.resolve_archive_password(None)?;
            let (old, new) = if encrypted {
                (current.as_deref(), None)
            } else {
                (None, password)
            };
            let change = bku::Rewrite {
                password: old,
                encryption: Some(new),
                remove: Vec::new(),
                keep_days: None,
                only_if_wasteful: false,
                log_n: bku::KDF_LOG_N,
            };
            bku::rewrite(&path, &change, control)?;
            self.remember(&path)?;
        } else if encrypted {
            self.bring_password_up_to_date(&path, password)?;
        }
        Ok(notes)
    }

    /// A file that still has the password from before the last change is
    /// given the new one.
    fn bring_password_up_to_date(&self, path: &Path, password: Option<&str>) -> Result<()> {
        let Some(password) = password else {
            return Ok(());
        };
        match Archive::open(path, Some(password)) {
            Err(backitup_engine::EngineError::WrongPassword) => {}
            other => return Ok(other.map(drop)?),
        }
        for previous in self.previous_passwords()? {
            match bku::change_password(path, &previous, password, bku::KDF_LOG_N) {
                Err(backitup_engine::EngineError::WrongPassword) => {}
                other => return Ok(other?),
            }
        }
        Err(backitup_engine::EngineError::WrongPassword.into())
    }

    /// Passwords used before the current one, the latest first.
    pub(crate) fn previous_passwords(&self) -> Result<Vec<String>> {
        Ok(self
            .vault
            .get(PREVIOUS_PASSWORD_KEY)?
            .and_then(|list| serde_json::from_str(&list).ok())
            .unwrap_or_default())
    }

    /// Why the next backup would refuse the file that is in its place.
    pub fn backup_conflict(&self) -> Result<Option<String>> {
        let config = self.load_config()?;
        let path = config.backup_path();
        if !path.is_file() {
            return Ok(None);
        }
        let (id, sequence, _) = Archive::identity(&path)?;
        let known = self.known(&path)?.filter(|known| known.id == id);
        Ok(match known {
            None => Some(format!(
                "{} already exists and was not made by this plan.",
                path.display()
            )),
            Some(known) if sequence < known.sequence => Some(format!(
                "{} is older than the last backup made here.",
                path.display()
            )),
            Some(_) => None,
        })
    }

    /// How many restore points keeping only `days` would drop.
    pub fn dates_dropped(&self, days: u32) -> Result<usize> {
        let Some(path) = self.backup_file()? else {
            return Ok(0);
        };
        let cutoff = backitup_core::TimestampMs::now()
            .0
            .saturating_sub(i64::from(days) * 86_400_000);
        let backup = self.open_backup(&path, None)?;
        let older = backup
            .points()
            .iter()
            .filter(|point| point.time_ms < cutoff)
            .count();
        // The newest of the old ones stays.
        Ok(older.saturating_sub(1))
    }

    /// Lock the backup with a new key, for when a password has got out.
    pub fn reencrypt_backup(&self, control: &JobControl) -> Result<()> {
        let Some(_idle) = crate::run_lock::idle(self.data_dir()) else {
            return Err(ServiceError::Config(
                "wait for the running backup to finish".into(),
            ));
        };
        let Some(path) = self.backup_file()? else {
            return Err(ServiceError::NotFound("There is no backup yet.".into()));
        };
        let password = self.resolve_archive_password(None)?;
        let change = bku::Rewrite {
            password: password.as_deref(),
            encryption: Some(password.as_deref()),
            remove: Vec::new(),
            keep_days: None,
            only_if_wasteful: false,
            log_n: bku::KDF_LOG_N,
        };
        bku::rewrite(&path, &change, control)?;
        self.remember(&path)
    }

    // ---- copies at destinations ----

    /// How the copy at a destination stands, without asking the destination.
    pub fn copy_state(&self, connector: &str) -> Result<CopyState> {
        let config = self.load_config()?;
        let source = config.backup_path();
        let Some(record) = self.store()?.get_connector(connector)? else {
            return Ok(CopyState::Never);
        };
        if !source.is_file() {
            return Ok(CopyState::Never);
        }
        let name = crate::file_name_of(&source);
        if let Some(why) = self.copy_conflict(connector, &record.settings, &source, &name)? {
            return Ok(CopyState::Conflict(why));
        }
        if self.already_copied(connector, &source)? {
            return Ok(CopyState::UpToDate);
        }
        Ok(match self.last_copy(connector, &record.settings)? {
            Some(_) => CopyState::Behind,
            None => CopyState::Never,
        })
    }

    fn copy_key(&self, connector: &str) -> Result<String> {
        Ok(format!("copy-{}-{connector}", self.store()?.plan()))
    }

    fn replace_key(&self, connector: &str) -> Result<String> {
        Ok(format!("replace-{}-{connector}", self.store()?.plan()))
    }

    /// The copy this plan last made at a destination, if it is still set up
    /// the same way.
    pub(crate) fn last_copy(
        &self,
        connector: &str,
        settings: &serde_json::Value,
    ) -> Result<Option<Copied>> {
        let saved = self.store()?.get_meta(&self.copy_key(connector)?)?;
        Ok(saved
            .and_then(|text| serde_json::from_str::<Copied>(&text).ok())
            .filter(|copy| copy.settings == *settings))
    }

    pub(crate) fn note_copy(
        &self,
        connector: &str,
        settings: &serde_json::Value,
        source: &Path,
        receipt: &UploadReceipt,
    ) -> Result<()> {
        let (id, sequence, _) = Archive::identity(source)?;
        let copy = Copied {
            id,
            sequence,
            remote_id: receipt.remote_id.clone(),
            settings: settings.clone(),
        };
        let text = serde_json::to_string(&copy).map_err(std::io::Error::other)?;
        let store = self.store()?;
        store.set_meta(&self.copy_key(connector)?, &text)?;
        // Permission to replace is for one copy only.
        store.set_meta(&self.replace_key(connector)?, "")?;
        Ok(())
    }

    /// Whether the destination already has the backup exactly as it is now.
    pub(crate) fn already_copied(&self, connector: &str, source: &Path) -> Result<bool> {
        let Some(record) = self.store()?.get_connector(connector)? else {
            return Ok(false);
        };
        let Some(copy) = self.last_copy(connector, &record.settings)? else {
            return Ok(false);
        };
        let (id, sequence, _) = Archive::identity(source)?;
        // A copy in a folder can be seen to be gone.
        let gone = crate::descriptor_is_folder(connector)
            && copy
                .remote_id
                .as_deref()
                .is_some_and(|path| !Path::new(path).is_file());
        Ok(!gone && copy.id == id && copy.sequence == sequence)
    }

    /// Why copying would lose history that is only at the destination.
    pub(crate) fn copy_conflict(
        &self,
        connector: &str,
        settings: &serde_json::Value,
        source: &Path,
        name: &str,
    ) -> Result<Option<String>> {
        let store = self.store()?;
        if store.get_meta(&self.replace_key(connector)?)?.as_deref() == Some("yes") {
            return Ok(None);
        }
        let (id, sequence, _) = Archive::identity(source)?;
        let last = self.last_copy(connector, settings)?;
        if last.is_some_and(|copy| copy.id != id) {
            return Ok(Some(
                "The copy there holds the history of an earlier backup file, so it was not \
                 replaced. Choose to replace it, or keep it under another name."
                    .into(),
            ));
        }
        // A folder can also be looked into.
        if crate::descriptor_is_folder(connector) {
            let folder = settings
                .get("destination_dir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let there = Path::new(folder.trim()).join(name);
            if there.is_file() {
                let same = Archive::identity(&there)
                    .is_ok_and(|(other, newer, _)| other == id && newer <= sequence);
                if !same {
                    return Ok(Some(format!(
                        "{} holds a different or newer backup, so it was not replaced.",
                        there.display()
                    )));
                }
            }
        }
        Ok(None)
    }

    /// Let the next copy to a destination replace whatever history is there.
    pub fn replace_copy(&self, connector: &str) -> Result<()> {
        // The record of the old copy stays, so that copy can be removed.
        self.store()?
            .set_meta(&self.replace_key(connector)?, "yes")?;
        Ok(())
    }

    /// Drop unused space. A backup that cannot be tidied is still a backup,
    /// so trouble is only reported.
    pub(crate) fn tidy(
        &self,
        path: &Path,
        password: Option<&str>,
        control: &JobControl,
    ) -> Option<String> {
        let change = bku::Rewrite {
            password,
            encryption: None,
            remove: Vec::new(),
            keep_days: None,
            only_if_wasteful: true,
            log_n: bku::KDF_LOG_N,
        };
        let result = bku::rewrite(path, &change, control)
            .map_err(ServiceError::from)
            .and_then(|changed| match changed {
                Some(_) => self.remember(path),
                None => Ok(()),
            });
        result
            .err()
            .map(|err| format!("Unused space was not freed this time: {err}"))
    }

    /// The plan's backup file, when there is one.
    pub fn backup_file(&self) -> Result<Option<PathBuf>> {
        let path = self.load_config()?.backup_path();
        Ok(path.is_file().then_some(path))
    }

    /// Open a backup file with the given password, or the stored one.
    pub fn open_backup(&self, path: &Path, password: Option<&str>) -> Result<Archive> {
        let password = self.resolve_archive_password(password)?;
        Ok(Archive::open(path, password.as_deref())?)
    }

    /// Whether `path` is the backup of one of the plans here, so its files may
    /// go back where they came from.
    pub fn is_own_backup(&self, path: &Path) -> Result<bool> {
        let (id, _, _) = Archive::identity(path)?;
        Ok(self.store()?.get_meta(&format!("bku-file-{id}"))?.is_some())
    }

    /// Remove files or folders, by where they are on this PC, from every date.
    pub fn delete_from_all_dates(&self, paths: &[String], control: &JobControl) -> Result<()> {
        let Some(_idle) = crate::run_lock::idle(self.data_dir()) else {
            return Err(ServiceError::Config(
                "wait for the running backup to finish".into(),
            ));
        };
        let path = self.load_config()?.backup_path();
        let password = self.resolve_archive_password(None)?;
        let change = bku::Rewrite {
            password: password.as_deref(),
            encryption: None,
            remove: paths.to_vec(),
            keep_days: None,
            only_if_wasteful: false,
            log_n: bku::KDF_LOG_N,
        };
        bku::rewrite(&path, &change, control)?;
        self.remember(&path)
    }

    /// Give every plan's backup file the new password. Any that cannot be
    /// reached now is changed at its next backup.
    pub(crate) fn change_file_passwords(&self, old: &str, new: &str) -> Result<()> {
        for plan in self.plans()? {
            let theirs = self.for_plan(plan.id)?;
            if let Some(path) = theirs.backup_file()? {
                if bku::change_password(&path, old, new, bku::KDF_LOG_N).is_ok() {
                    theirs.remember(&path)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_memory_stays_within_its_limits() {
        let gib = 1u64 << 30;
        // A quarter when nothing was chosen.
        assert_eq!(preload_bytes(0.0, 16 * gib, 16 * gib), 4 * gib);
        // What was chosen, up to three quarters.
        assert_eq!(preload_bytes(8.0, 16 * gib, 32 * gib), 8 * gib);
        assert_eq!(preload_bytes(64.0, 16 * gib, 64 * gib), 12 * gib);
        // Never more than half of what is free.
        assert_eq!(preload_bytes(8.0, 16 * gib, 2 * gib), gib);
    }
}
