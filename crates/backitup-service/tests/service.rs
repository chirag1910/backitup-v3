use backitup_connectors::MemoryVault;
use backitup_core::{ArchiveFormat, CompressionLevel, HookConfig, UploadConfig};
use backitup_engine::JobControl;
use backitup_service::{
    default_archive_name, default_data_dir, normalize_source_path, AppService, Archive, CopyState,
    JobEvent, Restore, RestoreOptions, ServiceError,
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
    let backup = output.join("Service Test.bku");
    assert_eq!(outcome.archive_path, backup);
    let copy = cloud.join("Service Test.bku");
    let transfer = &result.transfers[0];
    assert_eq!(transfer.status, RunStatus::Success);
    assert_eq!(transfer.connector_id, "local-folder");
    assert_eq!(fs::read(&copy).unwrap(), fs::read(&backup).unwrap());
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

    let restore = root.join("restored");
    let mut archive = svc.open_backup(&backup, None).unwrap();
    let point = archive.points()[0].id;
    let report = archive
        .restore(
            &RestoreOptions {
                point,
                paths: Vec::new(),
                to: Restore::Folder(restore.clone()),
                overwrite: false,
            },
            &JobControl::new(),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(report.restored, 2);
    assert!(restore.join("Source").join("small.txt").is_file());
    assert!(!restore.join("Source").join("skip.tmp").exists());

    // Nothing changed: no new date, nothing copied again.
    let before = fs::read(&backup).unwrap();
    let again = svc.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(again.status, RunStatus::Success);
    assert!(again.transfers.is_empty());
    assert_eq!(fs::read(&backup).unwrap(), before);
    assert_eq!(svc.open_backup(&backup, None).unwrap().points().len(), 1);
    assert_eq!(
        svc.list_backups(1, HistoryFilter::All).unwrap()[0].archive_bytes,
        0
    );
    // A copy that went missing is made again.
    fs::remove_file(&copy).unwrap();
    let again = svc.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(again.transfers.len(), 1);
    assert!(copy.is_file());
}

#[test]
fn a_file_this_plan_did_not_make_is_never_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    connect_local(&svc, &cloud);
    svc.add_source(&source.to_string_lossy()).unwrap();
    let run = || svc.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(run().status, RunStatus::Success);
    let backup = output.join("Service Test.bku");
    let copy = cloud.join("Service Test.bku");
    let first = fs::read(&backup).unwrap();

    // An older copy of the file is put back: ask first.
    fs::write(source.join("small.txt"), b"changed").unwrap();
    assert_eq!(run().status, RunStatus::Success);
    let second = fs::read(&backup).unwrap();
    fs::write(&backup, &first).unwrap();
    let refused = run();
    assert_eq!(refused.status, RunStatus::Failed);
    assert!(refused.error.unwrap().contains("older"));
    assert_eq!(fs::read(&backup).unwrap(), first);
    fs::write(&backup, &second).unwrap();

    // The file goes missing: a new one is started, and the copy with the
    // history is left alone until replacing it is asked for.
    fs::remove_file(&backup).unwrap();
    let held = fs::read(&copy).unwrap();
    let started = run();
    assert_eq!(started.status, RunStatus::Success);
    assert_eq!(started.warnings.len(), 1);
    assert!(started.upload_error.unwrap().contains("earlier backup"));
    assert_eq!(fs::read(&copy).unwrap(), held);
    svc.replace_copy("local-folder").unwrap();
    assert!(run().upload_error.is_none());
    assert_eq!(fs::read(&copy).unwrap(), fs::read(&backup).unwrap());

    // Another file in its place is refused until it is taken on.
    let mine = fs::read(&backup).unwrap();
    let other = tempfile::tempdir().unwrap();
    let (theirs, theirs_source, theirs_out, _) = fixture(other.path());
    configure_plan(&theirs, &theirs_out);
    let mut config = theirs.load_config().unwrap();
    config.upload.auto_upload = false;
    theirs.save_config(&config).unwrap();
    theirs.add_source(&theirs_source.to_string_lossy()).unwrap();
    theirs.run_backup(&mpsc::channel().0, None).unwrap();
    fs::copy(theirs_out.join("Service Test.bku"), &backup).unwrap();
    assert!(!svc.is_own_backup(&backup).unwrap());
    let refused = run();
    assert_eq!(refused.status, RunStatus::Failed);
    assert_ne!(fs::read(&backup).unwrap(), mine);
    svc.adopt_backup_file().unwrap();
    assert!(svc.is_own_backup(&backup).unwrap());
    assert_eq!(run().status, RunStatus::Success);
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
    config.backup.preload_cache_gb = -1.0;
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
fn passwords_can_be_turned_on_changed_and_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, source, output, _cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    let mut config = svc.load_config().unwrap();
    config.upload.auto_upload = false;
    svc.save_config(&config).unwrap();
    svc.add_source(&source.to_string_lossy()).unwrap();
    let backup = output.join("Service Test.bku");
    let run = || svc.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(run().status, RunStatus::Success);
    assert!(Archive::open(&backup, None).is_ok());

    config.backup.encrypt = true;
    svc.save_config(&config).unwrap();
    assert!(matches!(
        svc.run_backup(&mpsc::channel().0, None),
        Err(ServiceError::Config(_))
    ));
    svc.set_archive_password("first").unwrap();
    assert_eq!(run().status, RunStatus::Success);
    assert!(Archive::open(&backup, None).is_err());
    assert!(Archive::open(&backup, Some("first")).is_ok());

    svc.set_archive_password("second").unwrap();
    assert!(Archive::open(&backup, Some("first")).is_err());
    assert!(Archive::open(&backup, Some("second")).is_ok());
    assert_eq!(run().status, RunStatus::Success);

    config.backup.encrypt = false;
    svc.save_config(&config).unwrap();
    assert_eq!(run().status, RunStatus::Success);
    assert!(Archive::open(&backup, None).is_ok());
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

#[test]
fn plans_do_not_touch_each_others_files() {
    let dir = tempfile::tempdir().unwrap();
    let (first, source, output, cloud) = fixture(dir.path());
    configure_plan(&first, &output);
    connect_local(&first, &cloud);
    first.add_source(&source.to_string_lossy()).unwrap();
    first.set_archive_password("one").unwrap();
    let mut config = first.load_config().unwrap();
    config.backup.encrypt = true;
    first.save_config(&config).unwrap();

    let other_source = dir.path().join("Other");
    let other_output = dir.path().join("other-out");
    fs::create_dir_all(&other_source).unwrap();
    fs::write(other_source.join("theirs.txt"), b"theirs").unwrap();
    let id = first.create_plan("Second", None).unwrap();
    let second = first.for_plan(id).unwrap();
    let mut config = second.load_config().unwrap();
    // Two plans may not share a backup name.
    let own_name = config.backup.archive_name.clone();
    config.backup.archive_name = "Service Test".into();
    assert!(second.save_config(&config).is_err());
    config.backup.archive_name = own_name;
    config.backup.save_location = other_output.clone();
    config.backup.encrypt = true;
    config.upload.connector_ids = vec!["local-folder".into()];
    config.upload.auto_upload = true;
    second.save_config(&config).unwrap();
    second.add_source(&other_source.to_string_lossy()).unwrap();

    let run = |plan: &AppService| {
        let done = plan.run_backup(&mpsc::channel().0, None).unwrap();
        assert_eq!(done.status, RunStatus::Success, "{:?}", done.error);
        assert!(done.upload_error.is_none(), "{:?}", done.upload_error);
    };
    run(&first);
    let backup = output.join("Service Test.bku");
    let copy = cloud.join("Service Test.bku");
    let held = (fs::read(&backup).unwrap(), fs::read(&copy).unwrap());
    run(&second);
    assert!(other_output.join("Second.bku").is_file());
    assert!(cloud.join("Second.bku").is_file());
    assert_eq!(fs::read(&backup).unwrap(), held.0);
    assert_eq!(fs::read(&copy).unwrap(), held.1);
    // A refused name leaves the file where the next backup looks for it.
    let mut taken = second.load_config().unwrap();
    taken.backup.archive_name = "Service Test".into();
    assert!(second.save_config(&taken).is_err());
    assert!(other_output.join("Second.bku").is_file());
    assert!(!other_output.join("Service Test.bku").exists());
    // History is one list, and each run says which plan made it.
    let runs = first.list_backups(9, HistoryFilter::All).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs.iter().filter(|run| run.plan_id == id).count(), 1);
    assert_eq!(
        first.copy_state("local-folder").unwrap(),
        CopyState::UpToDate
    );
    assert_eq!(
        second.copy_state("local-folder").unwrap(),
        CopyState::UpToDate
    );

    // The second plan's drive is away while the password changes twice.
    let away = dir.path().join("away");
    fs::rename(&other_output, &away).unwrap();
    first.set_archive_password("two").unwrap();
    first.set_archive_password("three").unwrap();
    fs::rename(&away, &other_output).unwrap();
    fs::write(other_source.join("theirs.txt"), b"theirs, changed").unwrap();
    run(&second);
    assert!(Archive::open(&other_output.join("Second.bku"), Some("three")).is_ok());
    assert!(Archive::open(&backup, Some("three")).is_ok());

    // Deleting a plan leaves the other's files, and a new plan of the same
    // name does not quietly carry on the deleted one's file.
    let kept = fs::read(&backup).unwrap();
    first.delete_plan(id).unwrap();
    assert_eq!(fs::read(&backup).unwrap(), kept);
    let left = fs::read(other_output.join("Second.bku")).unwrap();
    let next = first.create_plan("Second", None).unwrap();
    assert_ne!(next, id);
    let next = first.for_plan(next).unwrap();
    let mut config = next.load_config().unwrap();
    config.backup.save_location = other_output.clone();
    next.save_config(&config).unwrap();
    next.add_source(&other_source.to_string_lossy()).unwrap();
    let refused = next.run_backup(&mpsc::channel().0, None).unwrap();
    assert_eq!(refused.status, RunStatus::Failed);
    assert_eq!(fs::read(other_output.join("Second.bku")).unwrap(), left);
    run(&first);
}

#[test]
fn a_backup_that_cannot_start_is_still_in_history() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _, output, _) = fixture(dir.path());
    configure_plan(&svc, &output);
    assert!(svc.run_backup(&mpsc::channel().0, None).is_err());
    let runs = svc.list_backups(9, HistoryFilter::All).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunStatus::Failed);
    assert!(runs[0].error.is_some());
}

#[test]
fn disconnecting_stops_every_plan_from_copying() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _, output, cloud) = fixture(dir.path());
    configure_plan(&svc, &output);
    connect_local(&svc, &cloud);
    let other = svc.create_plan("Second", Some(1)).unwrap();
    let second = svc.for_plan(other).unwrap();
    let mut config = second.load_config().unwrap();
    config.upload.set_copy("local-folder", true);
    second.save_config(&config).unwrap();
    svc.disconnect_connector("local-folder").unwrap();
    assert!(!svc.load_config().unwrap().upload.copies_to("local-folder"));
    assert!(!second
        .load_config()
        .unwrap()
        .upload
        .copies_to("local-folder"));
}
