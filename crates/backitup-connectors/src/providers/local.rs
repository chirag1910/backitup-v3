use crate::providers::util::{
    atomic_replace, copies_to_remove, expired_versions, validate_remote_name,
};
use crate::types::{
    AuthEvent, CancelFlag, Connector, ConnectorDescriptor, ConnectorIcon, ConnectorStatus,
    TransferProgress, UploadReceipt, UploadRequest,
};
use crate::{ConnectorError, LOCAL_FOLDER_ID};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BUFFER_SIZE: usize = 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct LocalSettings {
    /// Folder on a local disk, another drive, a NAS mount or UNC share.
    destination_dir: String,
    /// Re-read the finished copy and compare its SHA-256 before replacing the
    /// previous remote archive.
    verify_copy: bool,
}

fn parse_settings(settings: &serde_json::Value) -> Result<LocalSettings, ConnectorError> {
    serde_json::from_value::<LocalSettings>(settings.clone())
        .map_err(|err| ConnectorError::Config(format!("invalid local folder settings: {err}")))
}

fn normalized_destination(settings: &LocalSettings) -> Result<PathBuf, ConnectorError> {
    let trimmed = settings.destination_dir.trim();
    if trimmed.is_empty() {
        return Err(ConnectorError::Config(
            "choose a destination folder for local copies".into(),
        ));
    }
    Ok(PathBuf::from(trimmed))
}

struct TempGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct LocalFolderConnector;

impl LocalFolderConnector {
    pub fn new() -> Self {
        Self
    }

    fn run_test(settings: &serde_json::Value) -> Result<String, ConnectorError> {
        let parsed = parse_settings(settings)?;
        let dir = normalized_destination(&parsed)?;
        fs::create_dir_all(&dir)?;
        let probe = dir.join(format!(
            ".backitup-write-test-{:016x}.tmp",
            rand::random::<u64>()
        ));
        fs::write(&probe, b"BackItUp write test")?;
        fs::remove_file(&probe)?;
        Ok(format!("Writable: {}", dir.display()))
    }
}

impl Default for LocalFolderConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl Connector for LocalFolderConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: LOCAL_FOLDER_ID,
            name: "Folder",
            tagline: "Second copy on another disk, network share or NAS.",
            description: "Copies each finished archive using an atomic replacement. Optional read-back verifies its SHA-256 checksum.",
            icon: ConnectorIcon::LocalFolder,
            available: true,
            interactive_auth: false,
        }
    }

    fn status(&self, settings: &serde_json::Value, _enabled: bool) -> ConnectorStatus {
        let parsed = parse_settings(settings).unwrap_or_default();
        let configured = !parsed.destination_dir.trim().is_empty();
        // A network share is not looked at here: one that is away takes many
        // seconds to answer, and copying reports it anyway.
        let directory = parsed.destination_dir.trim();
        let directory_ready =
            configured && (directory.starts_with(r"\\") || Path::new(directory).is_dir());
        let detail = if !configured {
            "Choose a destination folder.".into()
        } else if directory_ready {
            parsed.destination_dir.trim().to_string()
        } else {
            format!("Folder not found: {}", parsed.destination_dir.trim())
        };
        ConnectorStatus {
            configured,
            connected: directory_ready,
            detail,
        }
    }

    fn connect(
        &self,
        settings: &serde_json::Value,
        _progress: &mut dyn FnMut(AuthEvent),
    ) -> Result<serde_json::Value, ConnectorError> {
        let parsed = parse_settings(settings)?;
        Self::run_test(&serde_json::to_value(&parsed)?)?;
        Ok(serde_json::to_value(&parsed)?)
    }

    fn test(&self, settings: &serde_json::Value) -> Result<String, ConnectorError> {
        Self::run_test(settings)
    }

    fn prune(
        &self,
        settings: &serde_json::Value,
        base: &str,
        current: &str,
        keep: u32,
    ) -> Result<(), ConnectorError> {
        let folder = normalized_destination(&parse_settings(settings)?)?;
        let mut files = Vec::new();
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                files.push((name, entry.path()));
            }
        }
        for path in expired_versions(files, base, current, keep) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn make_room(
        &self,
        settings: &serde_json::Value,
        base: &str,
        current: &str,
        needed: u64,
        free: Option<i64>,
        removed: &mut dyn FnMut(&str),
    ) -> Result<bool, ConnectorError> {
        let folder = normalized_destination(&parse_settings(settings)?)?;
        let mut files = Vec::new();
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                files.push((name, metadata.len(), entry.path()));
            }
        }
        let Some(picked) = copies_to_remove(files, base, current, needed, free) else {
            return Ok(false);
        };
        for (name, path) in picked {
            fs::remove_file(path)?;
            removed(&name);
        }
        Ok(true)
    }

    fn upload(
        &self,
        request: &UploadRequest,
        cancel: &CancelFlag,
        progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    ) -> Result<UploadReceipt, ConnectorError> {
        let settings = parse_settings(&request.settings)?;
        validate_remote_name(&request.remote_name)?;
        let destination_dir = normalized_destination(&settings)?;
        fs::create_dir_all(&destination_dir)?;
        let source_meta = fs::metadata(&request.source)?;
        if !source_meta.is_file() {
            return Err(ConnectorError::Config(format!(
                "latest backup is not a regular file: {}",
                request.source.display()
            )));
        }
        let total = source_meta.len();
        let remote = request.remote_name.clone();
        let emit = |phase: &'static str,
                    done: u64,
                    current_file: Option<String>,
                    message: Option<String>| {
            (progress)(TransferProgress {
                phase,
                bytes_done: done,
                bytes_total: total,
                current_file,
                message,
            });
        };
        cancel.checkpoint()?;
        emit("Preparing", 0, Some(remote.clone()), None);

        let destination = destination_dir.join(&remote);
        if destination.is_dir() {
            return Err(ConnectorError::Config(format!(
                "destination is a directory: {}",
                destination.display()
            )));
        }
        let temp = destination_dir.join(format!(
            ".~{}.{:016x}.uploading",
            remote,
            rand::random::<u64>()
        ));
        let mut guard = TempGuard {
            path: temp.clone(),
            committed: false,
        };
        let mut source = File::open(&request.source)?;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        let mut hasher = Sha256::new();
        let mut done = 0u64;
        let mut last_emit = Instant::now() - PROGRESS_INTERVAL;
        let written = (|| -> Result<(), ConnectorError> {
            let output = File::create(&temp)?;
            let mut writer = std::io::BufWriter::with_capacity(BUFFER_SIZE, output);
            loop {
                cancel.checkpoint()?;
                let read = source.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                writer.write_all(&buffer[..read])?;
                hasher.update(&buffer[..read]);
                done = done.saturating_add(read as u64);
                if last_emit.elapsed() >= PROGRESS_INTERVAL {
                    emit("Copying", done, Some(remote.clone()), None);
                    last_emit = Instant::now();
                }
            }
            writer.flush()?;
            let output = writer
                .into_inner()
                .map_err(|err| ConnectorError::Io(err.into_error()))?;
            output.sync_all()?;
            Ok(())
        })();
        match written {
            Err(ConnectorError::Io(err)) if err.kind() == std::io::ErrorKind::StorageFull => {
                // What did fit is what was free, less what was still buffered.
                return Err(ConnectorError::Full {
                    message: "The folder's drive is full.".into(),
                    free: i64::try_from(done.saturating_sub(BUFFER_SIZE as u64)).ok(),
                });
            }
            written => written?,
        }
        emit("Copying", done, Some(remote.clone()), None);
        let source_digest = hex::encode(hasher.finalize());
        if settings.verify_copy {
            cancel.checkpoint()?;
            emit("Verifying", 0, Some(remote.clone()), None);
            let copied = File::open(&temp)?;
            let mut verify_reader = copied;
            let mut verify_hasher = Sha256::new();
            let mut verified = 0u64;
            let mut last_verify = Instant::now() - PROGRESS_INTERVAL;
            loop {
                cancel.checkpoint()?;
                let read = verify_reader.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                verify_hasher.update(&buffer[..read]);
                verified = verified.saturating_add(read as u64);
                if last_verify.elapsed() >= PROGRESS_INTERVAL {
                    emit("Verifying", verified, Some(remote.clone()), None);
                    last_verify = Instant::now();
                }
            }
            let copy_digest = hex::encode(verify_hasher.finalize());
            if copy_digest != source_digest {
                return Err(ConnectorError::Config(format!(
                    "verification failed: copied bytes do not match the source (source {source_digest}, copy {copy_digest})"
                )));
            }
            emit("Verifying", verified, Some(remote.clone()), None);
        }
        cancel.checkpoint()?;
        emit("Finishing", total, Some(remote.clone()), None);
        atomic_replace(&temp, &destination)?;
        guard.committed = true;
        Ok(UploadReceipt {
            remote_id: Some(destination.to_string_lossy().to_string()),
            remote_url: None,
            bytes_sent: done,
            sha256: Some(source_digest),
            provider_message: Some(format!("Copied to {}", destination.display())),
        })
    }

    fn disconnect(&self, _settings: &serde_json::Value) -> Result<(), ConnectorError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryVault;
    use std::sync::Mutex;

    fn request(source: &Path, remote: &str, settings: serde_json::Value) -> UploadRequest {
        UploadRequest {
            source: source.to_path_buf(),
            remote_name: remote.into(),
            settings,
        }
    }

    #[test]
    fn descriptor_and_status_cover_unconfigured_missing_and_ready() {
        let connector = LocalFolderConnector::new();
        assert_eq!(connector.descriptor().id, LOCAL_FOLDER_ID);
        assert!(connector.descriptor().available);
        let unconfigured = connector.status(&serde_json::json!({}), false);
        assert!(!unconfigured.configured);
        assert!(!unconfigured.connected);
        let missing = connector.status(
            &serde_json::json!({"destination_dir": "Z:\\definitely\\not\\here\\backitup"}),
            true,
        );
        assert!(missing.configured);
        assert!(!missing.connected);
        assert!(missing.detail.starts_with("Folder not found"));
        let dir = tempfile::tempdir().unwrap();
        let ready = connector.status(
            &serde_json::json!({"destination_dir": dir.path().to_string_lossy()}),
            true,
        );
        assert!(ready.configured && ready.connected);
        assert!(ready
            .detail
            .contains(&dir.path().to_string_lossy().to_string()));
        let _ = MemoryVault::new();
    }

    #[test]
    fn connect_validates_and_writes_a_probe() {
        let connector = LocalFolderConnector::new();
        let dir = tempfile::tempdir().unwrap();
        let settings = serde_json::json!({
            "destination_dir": dir.path().join("nested").to_string_lossy(),
            "verify_copy": true
        });
        let mut events = Vec::new();
        let saved = connector
            .connect(&settings, &mut |event| events.push(event))
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(saved["verify_copy"], true);
        assert!(dir.path().join("nested").is_dir());
        assert!(connector.test(&saved).unwrap().starts_with("Writable:"));
        assert!(matches!(
            connector.connect(&serde_json::json!({}), &mut |_| {}),
            Err(ConnectorError::Config(_))
        ));
        assert!(matches!(
            connector.test(&serde_json::json!({"destination_dir": 4})),
            Err(ConnectorError::Config(_))
        ));
        assert!(connector.disconnect(&saved).is_ok());
    }

    #[test]
    fn upload_copies_with_verification_and_atomic_replacement() {
        let connector = LocalFolderConnector::new();
        let dir = tempfile::tempdir().unwrap();
        let source_dir = dir.path().join("source");
        let dest_dir = dir.path().join("dest");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&dest_dir).unwrap();
        let source = source_dir.join("source.zip");
        let payload: Vec<u8> = (0..200_000u32).map(|n| (n % 239) as u8).collect();
        fs::write(&source, &payload).unwrap();
        fs::write(dest_dir.join("backup.zip"), b"old copy").unwrap();
        let settings = serde_json::json!({
            "destination_dir": dest_dir.to_string_lossy(),
            "verify_copy": true
        });
        let events: Arc<Mutex<Vec<TransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        let receipt = connector
            .upload(
                &request(&source, "backup.zip", settings.clone()),
                &CancelFlag::new(),
                Arc::new(move |event| events_clone.lock().unwrap().push(event)),
            )
            .unwrap();
        assert_eq!(receipt.bytes_sent, payload.len() as u64);
        assert!(receipt.sha256.is_some());
        assert_eq!(fs::read(dest_dir.join("backup.zip")).unwrap(), payload);
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| e.phase == "Copying"));
        assert!(events.iter().any(|e| e.phase == "Verifying"));
        let finishing = events.iter().find(|e| e.phase == "Finishing").unwrap();
        assert_eq!(finishing.fraction(), 1.0);
        // No temporary files remain.
        let leftovers: Vec<_> = fs::read_dir(&dest_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".~"))
            .collect();
        assert!(leftovers.is_empty());
        // Disconnecting does not delete a local copy.
        connector.disconnect(&settings).unwrap();
        assert!(dest_dir.join("backup.zip").is_file());
    }

    #[test]
    fn upload_honours_cancellation_and_rejects_bad_requests() {
        let connector = LocalFolderConnector::new();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        fs::write(&source, b"payload").unwrap();
        let settings =
            serde_json::json!({"destination_dir": dir.path().join("out").to_string_lossy()});
        let cancel = CancelFlag::new();
        cancel.cancel();
        let err = connector
            .upload(
                &request(&source, "backup.zip", settings.clone()),
                &cancel,
                Arc::new(|_| {}),
            )
            .unwrap_err();
        assert!(matches!(err, ConnectorError::Cancelled));
        assert!(!dir.path().join("out").join("backup.zip").exists());
        assert!(matches!(
            connector.upload(
                &request(&source, "../escape.zip", settings.clone()),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            ),
            Err(ConnectorError::Config(_))
        ));
        assert!(matches!(
            connector.upload(
                &request(
                    &dir.path().join("missing.zip"),
                    "backup.zip",
                    settings.clone()
                ),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            ),
            Err(ConnectorError::Io(_))
        ));
        // Destination is a directory with the same name as the remote file.
        let blocking = dir.path().join("out");
        fs::create_dir_all(blocking.join("backup.zip")).unwrap();
        assert!(matches!(
            connector.upload(
                &request(&source, "backup.zip", settings.clone()),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            ),
            Err(ConnectorError::Config(_))
        ));
        // A source that is a directory is rejected before any copy.
        assert!(matches!(
            connector.upload(
                &request(dir.path(), "other.zip", serde_json::json!({"destination_dir": dir.path().join("other").to_string_lossy()})),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            ),
            Err(ConnectorError::Config(_))
        ));
        assert!(matches!(
            connector.upload(
                &request(
                    &source,
                    "backup.zip",
                    serde_json::json!({"destination_dir": 5})
                ),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            ),
            Err(ConnectorError::Config(_))
        ));
    }

    #[test]
    fn empty_file_and_unverified_copy_work() {
        let connector = LocalFolderConnector::new();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("empty.bin");
        fs::write(&source, b"").unwrap();
        let settings = serde_json::json!({"destination_dir": dir.path().to_string_lossy(), "verify_copy": false});
        let receipt = connector
            .upload(
                &request(&source, "empty.zip", settings),
                &CancelFlag::new(),
                Arc::new(|_| {}),
            )
            .unwrap();
        assert_eq!(receipt.bytes_sent, 0);
        assert_eq!(fs::read(dir.path().join("empty.zip")).unwrap(), b"");
    }
}
