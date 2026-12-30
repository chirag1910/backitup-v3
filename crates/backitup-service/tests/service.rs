use backitup_connectors::MemoryVault;
use backitup_core::{ArchiveFormat, CompressionLevel, HookConfig, UploadConfig};
use backitup_engine::JobControl;
use backitup_service::{
    default_archive_name, default_data_dir, normalize_source_path, AppService, JobEvent,
    ServiceError,
};
use backitup_store::{HistoryFilter, RunStatus, Store};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;

fn service(dir: &Path) -> AppService {
    AppService::with_vault(dir.join("data"), Arc::new(MemoryVault::new())).unwrap()
}

fn fixture(dir: &Path) -> (AppService, PathBuf, PathBuf, PathBuf) {
    let svc = service(dir);
    let source = dir.join("Source");
    let output = dir.join("out");
    let cloud = dir.join("cloud");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::create_dir_all(&output).unwrap();
    fs::create_dir_all(&cloud).unwrap();
    fs::write(source.join("small.txt"), b"small file").unwrap();
    fs::write(
        source.join("nested").join("data.bin"),
        (0..4096u32).map(|n| (n % 251) as u8).collect::<Vec<u8>>(),
    )
    .unwrap();
    fs::write(source.join("skip.tmp"), b"excluded").unwrap();
    (svc, source, output, cloud)
}

fn configure_plan(svc: &AppService, output: &Path) {
    let mut config = svc.load_config().unwrap();
    config.backup.save_location = output.to_path_buf();
    config.backup.archive_name = "Service Test".into();
    config.backup.format = ArchiveFormat::TarZst;
    config.backup.compression = CompressionLevel::Fast;
    config.backup.allow_file_preload = true;
    config.backup.preload_cache_gb = 0.25;
    config.backup.skip_files_on_error = true;
    config.backup.on_success = HookConfig::default();
    config.backup.on_failure = HookConfig::default();
    config.upload = UploadConfig {
        auto_upload: true,
        connector_ids: vec!["local-folder".into()],
        remote_name: "Cloud Copy".into(),
        ..Default::default()
    };
    config.schedule.time_minutes = 90;
    svc.save_config(&config).unwrap();
}

fn connect_local(svc: &AppService, cloud: &Path) {
    let (tx, rx) = mpsc::channel();
    let record = svc
        .connect_connector(
            "local-folder",
            &json!({"destination_dir": cloud.to_string_lossy(), "verify_copy": true}),
            &tx,
        )
        .unwrap();
    drop(tx);
    assert_eq!(record.kind, "local-folder");
    assert!(record.enabled);
    assert!(rx.try_iter().count() == 0);
}

fn events(rx: &mpsc::Receiver<JobEvent>) -> Vec<JobEvent> {
    rx.try_iter().collect()
}

#[test]
fn full_backup_auto_upload_history_and_restore_workflow() {
    let dir = tempfile::tempdir().unwrap();
    // The service stores canonical paths, and a temp folder may be handed out
    // under another spelling (a short `RUNNER~1` name on GitHub).
    let root = PathBuf::from(
        backitup_service::normalize_source_path(&dir.path().to_string_lossy()).unwrap(),
    );
    let (svc, source, output, cloud) = fixture(&root);
    configure_plan(&svc, &output);
    let (normalized, added) = svc.add_source(&source.to_string_lossy()).unwrap();
    assert!(added);
    assert_eq!(normalized, source.to_string_lossy());
    assert!(svc.add_exclusion("*.tmp").unwrap());
    assert!(!svc.add_exclusion("*.tmp").unwrap());
    connect_local(&svc, &cloud);

    let (tx, rx) = mpsc::channel();
    let result = svc.run_backup(&tx, None).unwrap();
    drop(tx);
    assert_eq!(result.status, RunStatus::Success);
    assert!(result.error.is_none());
    assert!(result.upload_error.is_none());
    let outcome = result.outcome.as_ref().unwrap();
    assert_eq!(outcome.total_files, 2);
    assert_eq!(outcome.backed_up_files, 2);
    assert_eq!(outcome.preload.hit_files, 2);
    assert_eq!(
        outcome.archive_path,
        dated(&output, "Service Test", "tar.zst")
    );
    let transfer = &result.transfers[0];
    assert_eq!(transfer.status, RunStatus::Success);
    assert_eq!(transfer.connector_id, "local-folder");
    assert!(dated(&cloud, "Cloud Copy", "tar.zst").is_file());
    assert_eq!(
        fs::read(dated(&cloud, "Cloud Copy", "tar.zst")).unwrap(),
        fs::read(dated(&output, "Service Test", "tar.zst")).unwrap()
    );
    let collected = events(&rx);
    assert!(collected
        .iter()
        .any(|event| matches!(event, JobEvent::Backup(_))));
    assert!(collected
        .iter()
        .any(|event| matches!(event, JobEvent::Upload { .. })));
    assert!(collected.iter().any(|event| matches!(
        event,
        JobEvent::BackupFinished {
            status: RunStatus::Success,
            preload_hit_files: 2,
            ..
        }
    )));
    assert!(collected.iter().any(|event| matches!(
        event,
        JobEvent::UploadFinished {
            status: RunStatus::Success,
            ..
        }
    )));

    let snapshot = svc.snapshot(HistoryFilter::All, 50).unwrap();
    assert_eq!(snapshot.sources.len(), 1);
    assert_eq!(snapshot.exclusions, vec!["*.tmp"]);
    assert_eq!(snapshot.backups.len(), 1);
    assert_eq!(snapshot.backups[0].status, RunStatus::Success);
    assert_eq!(snapshot.backups[0].preload_hit_files, 2);
    assert_eq!(snapshot.transfers.len(), 1);
    assert_eq!(snapshot.transfers[0].bytes_sent, outcome.archive_bytes);
    assert_eq!(snapshot.transfers[0].backup_run_id, Some(result.run_id));
    let local = snapshot
        .connectors
        .iter()
        .find(|view| view.descriptor.id == "local-folder")
        .unwrap();
    assert!(local.status.connected);
    assert!(local.record.is_some());
    let google = snapshot
        .connectors
        .iter()
        .find(|view| view.descriptor.id == "google-drive")
        .unwrap();
    assert!(!google.status.configured);
    let planned = snapshot
        .connectors
        .iter()
        .find(|view| view.descriptor.id == "dropbox")
        .unwrap();
    assert!(!planned.descriptor.available);
    assert!(planned.status.detail.contains("Planned"));
    assert_eq!(snapshot.data_dir, root.join("data"));
    assert!(snapshot.db_path.is_file());

    let info = svc
        .inspect_archive(dated(&output, "Service Test", "tar.zst"))
        .unwrap();
    assert_eq!(info.files, 2);
    assert!(info.total_uncompressed_bytes > 4000);
    let (tx, rx) = mpsc::channel();
    let report = svc
        .verify_archive(
            dated(&output, "Service Test", "tar.zst"),
            &tx,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    drop(tx);
    assert_eq!(report.bytes_checked, info.total_uncompressed_bytes);
    assert!(events(&rx)
        .iter()
        .any(|event| matches!(event, JobEvent::Verify(_))));

    let restore = root.join("restored");
    let (tx, rx) = mpsc::channel();
    let extracted = svc
        .extract_archive(
            dated(&output, "Service Test", "tar.zst"),
            &restore,
            false,
            &tx,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    drop(tx);
    assert_eq!(extracted.files_extracted, 2);
    assert!(events(&rx)
        .iter()
        .any(|event| matches!(event, JobEvent::Extract(_))));
    assert!(restore.join("Source").join("small.txt").is_file());
    assert!(!restore.join("Source").join("skip.tmp").exists());
}

#[test]
fn manual_upload_handles_no_archive_disabled_and_unconfigured_connectors() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, cloud) = fixture(dir.path());
    connect_local(&svc, &cloud);
    svc.add_source(&source.to_string_lossy()).unwrap();
    let mut config = svc.load_config().unwrap();
    config.upload.connector_ids = vec!["local-folder".into()];
    svc.save_config(&config).unwrap();
    // Auto-upload settings exist, but no archive has been produced.
    let (tx, _rx) = mpsc::channel();
    assert!(matches!(
        svc.run_upload_latest(None, &tx, Default::default()),
        Err(ServiceError::NotFound(_))
    ));
    config = svc.load_config().unwrap();
    config.backup.save_location = output.clone();
    // No upload connector selected anywhere.
    config.upload.connector_ids.clear();
    svc.save_config(&config).unwrap();
    assert!(matches!(
        svc.run_upload_latest(None, &tx, Default::default()),
        Err(ServiceError::Config(_))
    ));

    configure_plan(&svc, &output);
    config = svc.load_config().unwrap();
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    let backup = svc.run_backup(&tx, None).unwrap();
    assert_eq!(backup.status, RunStatus::Success);
    assert!(backup.transfers.is_empty());
    // Manual upload succeeds without auto-upload.
    let uploaded = svc
        .run_upload_latest(Some("local-folder"), &tx, Default::default())
        .unwrap();
    assert_eq!(uploaded.status, RunStatus::Success);
    assert!(uploaded.receipt.as_ref().unwrap().sha256.is_some());

    // Disabled connectors block uploads until re-enabled.
    let disabled = svc.set_connector_enabled("local-folder", false).unwrap();
    assert!(!disabled.enabled);
    let err = svc
        .run_upload_latest(Some("local-folder"), &tx, Default::default())
        .unwrap_err();
    assert!(err.to_string().contains("disabled"));
    let enabled = svc.set_connector_enabled("local-folder", true).unwrap();
    assert!(enabled.enabled);
    svc.run_upload_latest(Some("local-folder"), &tx, Default::default())
        .unwrap();

    // A locally configured connector whose directory vanished no longer reports ready.
    fs::remove_dir_all(&cloud).unwrap();
    let err = svc
        .run_upload_latest(Some("local-folder"), &tx, Default::default())
        .unwrap_err();
    assert!(err.to_string().contains("not ready"));
    // Missing configuration for a built-in connector.
    let err = svc
        .run_upload_latest(Some("google-drive"), &tx, Default::default())
        .unwrap_err();
    assert!(err.to_string().contains("Configure"));
}

#[test]
fn auto_upload_without_selected_connector_is_reported_without_failing_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.upload.connector_ids.clear();
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    let (tx, rx) = mpsc::channel();
    let result = svc.run_backup(&tx, None).unwrap();
    drop(tx);
    assert_eq!(result.status, RunStatus::Success);
    assert!(result
        .upload_error
        .as_deref()
        .unwrap()
        .contains("no upload connector"));
    assert!(result.outcome.as_ref().unwrap().archive_path.is_file());
    assert!(events(&rx).iter().any(|event| matches!(
        event,
        JobEvent::BackupFinished {
            status: RunStatus::Success,
            ..
        }
    )));

    // Auto-upload pointing to a connector with no stored configuration.
    config.upload.connector_ids = vec!["local-folder".into()];
    svc.save_config(&config).unwrap();
    let (tx, _rx) = mpsc::channel();
    let result = svc.run_backup(&tx, None).unwrap();
    assert_eq!(result.status, RunStatus::Success);
    assert!(result
        .upload_error
        .as_deref()
        .unwrap()
        .contains("Configure"));
    // Auto-upload pointing to a planned connector.
    config.upload.connector_ids = vec!["dropbox".into()];
    svc.save_config(&config).unwrap();
    let result = svc.run_backup(&tx, None).unwrap();
    assert!(result
        .upload_error
        .as_deref()
        .unwrap()
        .contains("unknown or not available"));
}

#[test]
fn engine_failures_cancellation_and_hooks_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    connect_local(&svc, &cloud);
    svc.add_source(&source.to_string_lossy()).unwrap();
    // Ensure the archive path exists with an old payload and make a required source missing.
    let archive_path = svc.load_config().unwrap().archive_path();
    fs::write(&archive_path, b"old archive").unwrap();
    let store = Store::open(&svc.db_path()).unwrap();
    store
        .add_source(&dir.path().join("missing-source").to_string_lossy())
        .unwrap();
    let mut config = svc.load_config().unwrap();
    config.backup.skip_files_on_error = false;
    config.backup.on_failure = HookConfig {
        program: "definitely-not-a-real-program-backitup.exe".into(),
        args: String::new(),
    };
    svc.save_config(&config).unwrap();
    let (tx, rx) = mpsc::channel();
    let failed = svc.run_backup(&tx, None).unwrap();
    assert_eq!(failed.status, RunStatus::Failed);
    assert!(failed.archive_path.is_none());
    assert!(failed.outcome.is_none());
    assert!(failed.error.unwrap().contains("cannot read source"));
    assert!(!failed.hook_errors.is_empty());
    assert_eq!(fs::read(&archive_path).unwrap(), b"old archive");
    let collected = events(&rx);
    assert!(collected.iter().any(|event| matches!(
        event,
        JobEvent::BackupFinished {
            status: RunStatus::Failed,
            ..
        }
    )));
    assert!(collected.iter().any(
        |event| matches!(event, JobEvent::Info(message) if message.contains("Backup hook failed"))
    ));

    // Invalid hook arguments are reported without failing a successful backup.
    svc.remove_source(&dir.path().join("missing-source").to_string_lossy())
        .unwrap();
    let mut config = svc.load_config().unwrap();
    config.backup.skip_files_on_error = true;
    config.backup.on_success = HookConfig {
        program: "notepad.exe".into(),
        args: "\"unterminated".into(),
    };
    config.backup.on_failure = HookConfig::default();
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    let (tx, _rx) = mpsc::channel();
    let ok = svc.run_backup(&tx, None).unwrap();
    assert_eq!(ok.status, RunStatus::Success);
    assert!(ok
        .hook_errors
        .iter()
        .any(|error| error.contains("could not parse arguments")));
    assert!(archive_path.is_file());

    // A pre-cancelled control records a clean cancellation and preserves the archive.
    let before = fs::read(&archive_path).unwrap();
    let control = Arc::new(JobControl::new());
    control.cancel();
    let cancelled = svc.run_backup(&tx, Some(control)).unwrap();
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(fs::read(&archive_path).unwrap(), before);
    let history = svc.list_backups(10, HistoryFilter::Failed).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().any(|run| run.status == RunStatus::Cancelled));
    assert_eq!(
        svc.list_backups(10, HistoryFilter::Success).unwrap().len(),
        1
    );
}

#[test]
fn connector_management_validation_and_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(dir.path());
    let (tx, _rx) = mpsc::channel();
    assert!(matches!(
        svc.connect_connector("missing", &json!({}), &tx),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        svc.connect_connector("dropbox", &json!({}), &tx),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        svc.set_connector_enabled("missing", true),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        svc.set_connector_enabled("local-folder", true),
        Err(ServiceError::Config(_))
    ));
    assert!(matches!(
        svc.test_connector("missing"),
        Err(ServiceError::NotFound(_))
    ));
    assert!(matches!(
        svc.test_connector("local-folder"),
        Err(ServiceError::Config(_))
    ));
    assert!(matches!(
        svc.disconnect_connector("dropbox"),
        Err(ServiceError::NotFound(_))
    ));
    let cloud = dir.path().join("cloud");
    connect_local(&svc, &cloud);
    assert!(svc
        .test_connector("local-folder")
        .unwrap()
        .starts_with("Writable:"));
    assert!(svc.disconnect_connector("local-folder").is_ok());
    let snapshot = svc.snapshot(HistoryFilter::All, 10).unwrap();
    let local = snapshot
        .connectors
        .iter()
        .find(|view| view.descriptor.id == "local-folder")
        .unwrap();
    assert!(!local.record.as_ref().unwrap().enabled);
    // Disconnect on a connector that has never been configured is harmless.
    assert!(svc.disconnect_connector("local-folder").is_ok());
    // Local connect rejects an empty destination.
    let err = svc
        .connect_connector("local-folder", &json!({}), &tx)
        .unwrap_err();
    assert!(matches!(err, ServiceError::Connector(_)));
}

#[test]
fn configuration_sources_exclusions_and_history_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(dir.path());
    let source_dir = dir.path().join("Folder With Space");
    fs::create_dir_all(&source_dir).unwrap();
    let (normalized, added) = svc
        .add_source(&format!("\"{}\"", source_dir.to_string_lossy()))
        .unwrap();
    assert!(added);
    assert_eq!(
        normalized,
        normalize_source_path(&source_dir.to_string_lossy()).unwrap()
    );
    assert!(matches!(
        normalize_source_path(""),
        Err(ServiceError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.add_source("Z:\\definitely-missing-backitup-path"),
        Err(ServiceError::InvalidInput(_))
    ));
    assert!(!svc.add_source(&normalized).unwrap().1);
    assert!(svc.remove_source("not-there").unwrap() == false);
    assert!(matches!(
        svc.add_exclusion("   "),
        Err(ServiceError::InvalidInput(_))
    ));
    assert!(svc.add_exclusion("node_modules").unwrap());
    assert!(svc.remove_exclusion("node_modules").unwrap());
    assert!(!svc.remove_exclusion("node_modules").unwrap());
    svc.clear_sources().unwrap();
    svc.clear_exclusions().unwrap();
    assert!(svc
        .snapshot(HistoryFilter::All, 5)
        .unwrap()
        .sources
        .is_empty());

    let mut config = svc.load_config().unwrap();
    config.backup.archive_name = "bad/name".into();
    assert!(matches!(
        svc.save_config(&config),
        Err(ServiceError::Store(_))
    ));
    config.backup.archive_name = "Good name".into();
    config.backup.preload_cache_gb = 0.0;
    assert!(svc.save_config(&config).is_err());
    assert!(normalize_source_path("").is_err());
    assert_eq!(default_archive_name(), "BackItUp Backup");
    assert!(!default_data_dir().as_os_str().is_empty());

    // clear_history empties both tables.
    let (_, _, output, cloud) = (0, 0, dir.path().join("out"), dir.path().join("cloud"));
    fs::create_dir_all(&output).unwrap();
    fs::create_dir_all(&cloud).unwrap();
    svc.add_source(&source_dir.to_string_lossy()).unwrap();
    configure_plan(&svc, &output);
    connect_local(&svc, &cloud);
    let (tx, _rx) = mpsc::channel::<JobEvent>();
    svc.run_backup(&tx, None).unwrap();
    assert!(!svc
        .list_transfers(10, backitup_store::HistoryFilter::All)
        .unwrap()
        .is_empty());
    svc.clear_history().unwrap();
    assert!(svc.list_backups(10, HistoryFilter::All).unwrap().is_empty());
    assert!(svc
        .list_transfers(10, backitup_store::HistoryFilter::All)
        .unwrap()
        .is_empty());
}

#[test]
fn interrupted_runs_are_recovered_when_the_service_reopens() {
    let dir = tempfile::tempdir().unwrap();
    {
        let svc = service(dir.path());
        let store = Store::open(&svc.db_path()).unwrap();
        store.begin_backup(123, "zip", Path::new("x.zip")).unwrap();
    }
    let svc = service(dir.path());
    let backups = svc.list_backups(10, HistoryFilter::Failed).unwrap();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].status, RunStatus::Interrupted);
    assert!(backups[0]
        .error
        .as_deref()
        .unwrap()
        .contains("closed before"));
}

#[test]
fn scheduled_alias_schedule_validation_and_invalid_archive_wrappers() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    let (tx, _rx) = mpsc::channel();
    let result = svc.scheduled_backup(&tx).unwrap();
    assert_eq!(result.status, RunStatus::Success);
    assert!(matches!(
        svc.configure_schedule(true, &[1440], Path::new("x.exe")),
        Err(ServiceError::InvalidInput(_))
    ));
    let (tx, _rx) = mpsc::channel();
    assert!(matches!(
        svc.inspect_archive(dir.path().join("nope.txt")),
        Err(ServiceError::Engine(_))
    ));
    assert!(matches!(
        svc.verify_archive(
            dir.path().join("nope.zip"),
            &tx,
            Arc::new(JobControl::new())
        ),
        Err(ServiceError::Engine(_))
    ));
    assert!(matches!(
        svc.extract_archive(
            dir.path().join("nope.zip"),
            dir.path().join("out2"),
            false,
            &tx,
            Arc::new(JobControl::new())
        ),
        Err(ServiceError::Engine(_))
    ));
    let invalid = dir.path().join("corrupt.zip");
    fs::write(&invalid, b"this is not a zip").unwrap();
    assert!(matches!(
        svc.inspect_archive(&invalid),
        Err(ServiceError::Engine(_))
    ));
}

#[test]
fn registry_can_be_injected_and_empty_registry_has_no_connectors() {
    use backitup_connectors::ConnectorRegistry;
    let dir = tempfile::tempdir().unwrap();
    let svc = AppService::with_registry(dir.path().join("data"), ConnectorRegistry::new()).unwrap();
    let snapshot = svc.snapshot(HistoryFilter::All, 10).unwrap();
    assert!(snapshot.connectors.is_empty());
    assert!(svc.registry().list().is_empty());
    // A second open of the same directory is a no-op setup, not a reset.
    let reopened =
        AppService::with_registry(dir.path().join("data"), ConnectorRegistry::new()).unwrap();
    assert_eq!(reopened.data_dir(), svc.data_dir());
}

#[test]
fn encrypted_archive_round_trip_requires_the_right_password() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.backup.archive_name = "Encrypted Test".into();
    config.backup.format = ArchiveFormat::Zip;
    config.backup.compression = CompressionLevel::None;
    config.backup.allow_file_preload = false;
    config.backup.encrypt = true;
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    svc.add_exclusion("*.tmp").unwrap();
    svc.set_archive_password("correct horse battery staple")
        .unwrap();
    assert!(
        svc.snapshot(HistoryFilter::All, 1)
            .unwrap()
            .archive_password_set
    );

    let (tx, _rx) = mpsc::channel();
    let result = svc.run_backup(&tx, None).unwrap();
    assert_eq!(result.status, RunStatus::Success);
    assert!(result.warnings.is_empty());
    let outcome = result.outcome.as_ref().unwrap();
    let name = outcome.archive_path.file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with("Encrypted Test 20") && name.ends_with(".zip.age"),
        "{name}"
    );
    let archive = outcome.archive_path.clone();
    assert!(archive.is_file());
    let ciphertext = fs::read(&archive).unwrap();
    assert!(
        ciphertext.starts_with(b"age-encryption.org/v1"),
        "not an age container"
    );
    assert!(
        !ciphertext.starts_with(b"PK"),
        "archive leaked as plaintext ZIP"
    );
    assert_eq!(outcome.archive_bytes, ciphertext.len() as u64);
    let entries: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        output.join(&entries[0]),
        dated(&output, "Encrypted Test", "zip.age")
    );
    assert!(!dir.path().join("plain.zip").exists());

    let encrypted_size = ciphertext.len() as u64;
    let info = svc
        .inspect_archive_with_password(&archive, Some("correct horse battery staple"))
        .unwrap();
    assert_eq!(info.format, "ZIP");
    assert_eq!(info.files, 2);
    assert_eq!(info.archive_bytes, encrypted_size);
    let wrong = svc
        .inspect_archive_with_password(&archive, Some("wrong password"))
        .unwrap_err();
    assert!(
        matches!(wrong, ServiceError::InvalidInput(message) if message.contains("incorrect") || message.contains("damaged"))
    );

    let (tx, _rx) = mpsc::channel();
    let report = svc
        .verify_archive_with_password(
            &archive,
            Some("correct horse battery staple"),
            &tx,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    assert_eq!(report.info.archive_bytes, encrypted_size);
    assert!(report.warnings.is_empty());

    let restored = dir.path().join("encrypted-restore");
    let (tx, _rx) = mpsc::channel();
    let extracted = svc
        .extract_archive_with_password(
            &archive,
            &restored,
            false,
            Some("correct horse battery staple"),
            &tx,
            Arc::new(JobControl::new()),
        )
        .unwrap();
    assert_eq!(extracted.files_extracted, 2);
    assert_eq!(
        fs::read(restored.join("Source").join("small.txt")).unwrap(),
        b"small file"
    );
    assert!(!restored.join("Source").join("skip.tmp").exists());

    // Without the vault entry or explicit password, the encrypted archive
    // cannot silently be treated as a normal ZIP.
    let empty_vault =
        AppService::with_vault(dir.path().join("data"), Arc::new(MemoryVault::new())).unwrap();
    let missing = empty_vault
        .inspect_archive_with_password(&archive, None)
        .unwrap_err();
    assert!(matches!(missing, ServiceError::Config(_)));

    svc.clear_archive_password().unwrap();
    assert!(!svc.has_archive_password().unwrap());
    let (tx, _rx) = mpsc::channel();
    let error = svc.run_backup(&tx, None).unwrap_err();
    assert!(matches!(error, ServiceError::Config(_)));
}

#[test]
fn timestamped_snapshots_are_pruned_to_the_configured_count() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.backup.archive_name = "Snapshot Test".into();
    config.backup.format = ArchiveFormat::Zip;
    config.backup.compression = CompressionLevel::None;
    config.backup.allow_file_preload = false;
    config.backup.keep_snapshots = 3;
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    svc.add_exclusion("*.tmp").unwrap();

    let mut paths = Vec::new();
    for _ in 0..4 {
        let (tx, _rx) = mpsc::channel();
        let result = svc.run_backup(&tx, None).unwrap();
        assert_eq!(result.status, RunStatus::Success);
        let path = result.archive_path.unwrap();
        assert!(path.is_file());
        paths.push(path);
    }
    assert!(paths[0] != paths[1] && paths[1] != paths[2] && paths[2] != paths[3]);
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("Snapshot Test 20"), "{name}");
        assert!(name.ends_with(".zip"), "{name}");
    }
    assert!(!paths[0].exists(), "oldest snapshot should be pruned");
    for path in &paths[1..] {
        assert!(path.is_file());
    }
    let on_disk: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(on_disk.len(), 3);
    assert!(
        !config.archive_path().exists(),
        "multi-snapshot mode must not use the fixed overwrite path"
    );

    // Lowered to one: the next backup removes the dated files.
    config.backup.keep_snapshots = 1;
    svc.save_config(&config).unwrap();
    let (tx, _rx) = mpsc::channel();
    svc.run_backup(&tx, None).unwrap();
    let left: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, vec![dated(&output, "Snapshot Test", "zip")]);
    assert_eq!(
        svc.list_backups(10, HistoryFilter::Success).unwrap().len(),
        5
    );

    config.backup.keep_snapshots = 2;
    svc.save_config(&config).unwrap();
    let (tx, _rx) = mpsc::channel();
    let fifth = svc.run_backup(&tx, None).unwrap();
    assert_eq!(fifth.status, RunStatus::Success);
    let remaining: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(remaining.len(), 2);
    assert!(fifth.archive_path.unwrap().is_file());
    for path in &remaining {
        svc.inspect_archive(path).unwrap();
    }
}

#[test]
fn one_failing_destination_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let second = dir.path().join("second-copy");
    svc.connect_connector(
        "local-folder",
        &serde_json::json!({"destination_dir": second.to_string_lossy()}),
        &mpsc::channel().0,
    )
    .unwrap();
    let mut config = svc.load_config().unwrap();
    config.upload.auto_upload = true;
    config.upload.connector_ids = vec!["google-drive".into(), "local-folder".into()];
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    let result = svc.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(result.status, RunStatus::Success);
    assert!(result
        .upload_error
        .as_deref()
        .unwrap()
        .starts_with("Google Drive: "));
    assert!(result
        .transfers
        .iter()
        .any(|copy| copy.connector_id == "local-folder" && copy.status == RunStatus::Success));
}

/// The newest "`stem` date-time.`ext`" file in `dir`.
fn dated(dir: &std::path::Path, stem: &str, ext: &str) -> std::path::PathBuf {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(&format!("{stem} 20")) && name.ends_with(&format!(".{ext}"))
        })
        .collect();
    found.sort();
    found
        .pop()
        .unwrap_or_else(|| dir.join(format!("{stem} (missing).{ext}")))
}

#[test]
fn cleared_history_is_still_counted_when_old_backups_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.backup.archive_name = "Kept".into();
    config.backup.format = ArchiveFormat::Zip;
    config.backup.keep_snapshots = 3;
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    let run = || {
        let (tx, _rx) = mpsc::channel();
        let result = svc.run_backup(&tx, None).unwrap();
        assert_eq!(result.status, RunStatus::Success);
    };
    run();
    run();
    svc.clear_history().unwrap();
    assert!(svc.list_backups(10, HistoryFilter::All).unwrap().is_empty());

    config.backup.keep_snapshots = 1;
    svc.save_config(&config).unwrap();
    run();
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
    assert_eq!(svc.list_backups(10, HistoryFilter::All).unwrap().len(), 1);
}

#[test]
fn copying_the_latest_backup_takes_this_plans_own() {
    let temp = tempfile::tempdir().unwrap();
    let service = service(temp.path());
    let back_up = |service: &AppService, name: &str| {
        let source = temp.path().join(format!("{name}.txt"));
        std::fs::write(&source, name.repeat(50)).unwrap();
        service.add_source(&source.to_string_lossy()).unwrap();
        let mut config = service.load_config().unwrap();
        config.backup.save_location = temp.path().join("out");
        config.backup.archive_name = name.into();
        config.upload.remote_name = name.into();
        service.save_config(&config).unwrap();
        let (events, _rx) = std::sync::mpsc::channel();
        service.run_backup(&events, None).unwrap();
    };
    back_up(&service, "Mine");
    let other = service.create_plan("Theirs", None).unwrap();
    back_up(&service.for_plan(other).unwrap(), "Theirs");

    let copies = temp.path().join("copies");
    std::fs::create_dir_all(&copies).unwrap();
    connect_local(&service, &copies);
    let (events, _rx) = std::sync::mpsc::channel();
    service
        .run_upload_latest(Some("local-folder"), &events, Default::default())
        .unwrap();
    // The copy is named for this plan either way, so compare what is in it.
    let only = |dir: &Path, start: &str| -> Vec<u8> {
        let found: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(start)
            })
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        std::fs::read(&found[0]).unwrap()
    };
    assert_eq!(
        only(&copies, "Mine "),
        only(&temp.path().join("out"), "Mine ")
    );
}

#[test]
fn every_plan_that_asks_for_a_backup_is_heard() {
    use backitup_service::{backup_requested, request_backup, take_backup_requests};
    let temp = tempfile::tempdir().unwrap();
    assert!(!backup_requested(temp.path()));
    for plan in [3, 1, 3, 12] {
        request_backup(temp.path(), plan).unwrap();
    }
    std::fs::write(temp.path().join("backup-request"), b"backup").unwrap();
    std::fs::write(temp.path().join("backup-request.old"), b"").unwrap();
    assert!(backup_requested(temp.path()));
    assert_eq!(take_backup_requests(temp.path()), [1, 3, 12]);
    assert!(!backup_requested(temp.path()));
}
