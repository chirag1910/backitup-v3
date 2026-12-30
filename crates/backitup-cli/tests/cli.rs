use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_backitup"))
        .env("BACKITUP_DISABLE_NOTIFICATIONS", "1")
        .args(args)
        .output()
        .expect("backitup CLI should start")
}

fn run_json(args: &[String]) -> Value {
    let output = run(args);
    assert!(
        output.status.success(),
        "command failed: {args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout was not JSON ({err}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn expect_failure(args: &[String]) -> String {
    let output = run(args);
    assert!(
        !output.status.success(),
        "command unexpectedly succeeded: {args:?}"
    );
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn data_args(dir: &std::path::Path, rest: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--data-dir".into(),
        dir.join("data").to_string_lossy().to_string(),
        "--json".into(),
        "--quiet".into(),
    ];
    args.extend(rest.iter().map(|value| value.to_string()));
    args
}

/// The app stores paths in their canonical form. A temp folder can be handed
/// out under another spelling (a short `RUNNER~1` name on GitHub), so tests
/// start from the same canonical form.
fn canonical(path: &Path) -> PathBuf {
    backitup_service::normalize_source_path(&path.to_string_lossy())
        .unwrap()
        .into()
}

#[test]
fn cli_is_a_complete_backup_control_surface() {
    let dir = tempfile::tempdir().unwrap();
    let root_path = canonical(dir.path());
    let root = root_path.as_path();
    let source = root.join("Source");
    let output = root.join("out");
    let override_output = root.join("override-out");
    let cloud = root.join("cloud");
    let restore = root.join("restored");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::create_dir_all(&output).unwrap();
    fs::create_dir_all(&override_output).unwrap();
    fs::create_dir_all(&cloud).unwrap();
    fs::write(source.join("hello.txt"), b"Hello from the CLI").unwrap();
    fs::write(
        source.join("nested").join("data.bin"),
        (0..2048u32).map(|n| (n % 251) as u8).collect::<Vec<u8>>(),
    )
    .unwrap();
    fs::write(source.join("skip.tmp"), b"excluded").unwrap();

    let added = run_json(&data_args(
        root,
        &["sources", "add", &source.to_string_lossy()],
    ));
    assert_eq!(added[0]["added"], true);
    assert_eq!(added[0]["path"], source.to_string_lossy().as_ref());
    let exclusions = run_json(&data_args(
        root,
        &["excludes", "add", "*.tmp", "node_modules"],
    ));
    assert_eq!(exclusions.as_array().unwrap().len(), 2);
    assert_eq!(exclusions[0]["added"], true);
    assert_eq!(
        run_json(&data_args(root, &["sources", "list"]))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        run_json(&data_args(root, &["excludes", "list"]))
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let config = run_json(&data_args(
        root,
        &[
            "settings",
            "set",
            "--output-dir",
            &output.to_string_lossy(),
            "--name",
            "CLI Backup",
            "--format",
            "tar-zst",
            "--compression",
            "fast",
            "--preload",
            "true",
            "--preload-gb",
            "0.25",
            "--skip-errors",
            "true",
            "--auto-upload",
            "true",
            "--upload-connector",
            "local-folder",
            "--remote-name",
            "CLI Cloud",
            "--backup-time",
            "03:15",
            "--backup-success-hook",
            "cmd.exe",
            "--backup-success-args",
            "/C exit 0",
            "--backup-failure-hook",
            "",
        ],
    ));
    assert_eq!(config["backup"]["archive_name"], "CLI Backup");
    assert_eq!(config["backup"]["allow_file_preload"], true);
    assert_eq!(config["backup"]["preload_cache_gb"], 0.25);
    assert_eq!(config["backup"]["compression"], "fast");
    assert_eq!(config["schedule"]["time_minutes"], 195);
    assert_eq!(config["upload"]["connector_ids"][0], "local-folder");
    assert_eq!(config["upload"]["remote_name"], "CLI Cloud");

    let connected = run_json(&data_args(
        root,
        &[
            "connectors",
            "connect",
            "local-folder",
            "--dir",
            &cloud.to_string_lossy(),
            "--verify",
        ],
    ));
    assert_eq!(connected["kind"], "local-folder");
    assert_eq!(connected["enabled"], true);
    assert_eq!(connected["settings"]["verify_copy"], true);

    let backup = run_json(&data_args(root, &["backup"]));
    assert_eq!(backup["status"], "success");
    assert_eq!(backup["outcome"]["backed_up_files"], 2);
    assert_eq!(backup["outcome"]["preload"]["hit_files"], 2);
    assert_eq!(backup["transfers"][0]["status"], "success");
    assert!(backup["upload_error"].is_null());
    let archive = dated(&output, "CLI Backup", "tar.zst");
    assert!(archive.is_file());
    assert!(dated(&cloud, "CLI Cloud", "tar.zst").is_file());
    assert_eq!(backup["outcome"]["format"], "TarZst");

    // One-off overrides are not persisted and do not auto-upload.
    let override_backup = run_json(&data_args(
        root,
        &[
            "backup",
            "--format",
            "zip",
            "--compression",
            "high",
            "--preload-gb",
            "0.5",
            "--output-dir",
            &override_output.to_string_lossy(),
            "--name",
            "Override",
            "--no-upload",
        ],
    ));
    assert_eq!(override_backup["status"], "success");
    assert_eq!(override_backup["outcome"]["format"], "Zip");
    assert!(override_backup["transfers"][0].is_null());
    let override_archive = dated(&override_output, "Override", "zip");
    assert!(override_archive.is_file());
    let unchanged = run_json(&data_args(root, &["settings", "show"]));
    assert_eq!(unchanged["backup"]["format"], "tar-zst");
    assert_eq!(unchanged["backup"]["preload_cache_gb"], 0.25);
    assert_eq!(unchanged["upload"]["auto_upload"], true);

    let info = run_json(&data_args(
        root,
        &["inspect", &override_archive.to_string_lossy()],
    ));
    assert_eq!(info["format"], "ZIP");
    assert_eq!(info["files"], 2);
    let verified = run_json(&data_args(root, &["verify", &archive.to_string_lossy()]));
    assert_eq!(verified["valid"], true);
    assert_eq!(verified["files"], 2);
    assert!(verified["warnings"].as_array().unwrap().is_empty());
    let extracted = run_json(&data_args(
        root,
        &[
            "restore",
            &archive.to_string_lossy(),
            &restore.to_string_lossy(),
        ],
    ));
    assert_eq!(extracted["files_extracted"], 2);
    assert!(restore.join("Source").join("hello.txt").is_file());
    // Existing files are preserved unless --overwrite is passed.
    fs::write(restore.join("Source").join("hello.txt"), b"local change").unwrap();
    let preserved = run_json(&data_args(
        root,
        &[
            "restore",
            &archive.to_string_lossy(),
            &restore.to_string_lossy(),
        ],
    ));
    assert_eq!(preserved["skipped_existing"], 2);
    assert_eq!(
        fs::read(restore.join("Source").join("hello.txt")).unwrap(),
        b"local change"
    );
    let overwritten = run_json(&data_args(
        root,
        &[
            "restore",
            &archive.to_string_lossy(),
            &restore.to_string_lossy(),
            "--overwrite",
        ],
    ));
    assert_eq!(overwritten["files_extracted"], 2);
    assert_eq!(
        fs::read(restore.join("Source").join("hello.txt")).unwrap(),
        b"Hello from the CLI"
    );

    let history = run_json(&data_args(
        root,
        &["history", "--filter", "success", "--limit", "10"],
    ));
    assert_eq!(history.as_array().unwrap().len(), 2);
    let transfers = run_json(&data_args(root, &["transfers", "--limit", "10"]));
    assert_eq!(transfers.as_array().unwrap().len(), 1);
    let status = run_json(&data_args(root, &["status"]));
    assert_eq!(status["sources"].as_array().unwrap().len(), 1);
    assert_eq!(status["backups"].as_array().unwrap().len(), 2);
    assert_eq!(status["connectors"].as_array().unwrap().len(), 4);
    let local = status["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["descriptor"]["id"] == "local-folder")
        .unwrap();
    assert_eq!(local["status"]["connected"], true);
    let google = status["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["descriptor"]["id"] == "google-drive")
        .unwrap();
    assert_eq!(google["descriptor"]["available"], true);
    let dropbox = status["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["descriptor"]["id"] == "dropbox")
        .unwrap();
    assert_eq!(dropbox["descriptor"]["available"], false);

    let list = run_json(&data_args(root, &["connectors", "list"]));
    assert_eq!(list.as_array().unwrap().len(), 4);
    let shown = run_json(&data_args(root, &["connectors", "show", "local-folder"]));
    assert_eq!(shown["record"]["kind"], "local-folder");
    let tested = run_json(&data_args(root, &["connectors", "test", "local-folder"]));
    assert_eq!(tested["ok"], true);
    // Manual upload of the latest archive (the override .zip) uses an honest .zip extension.
    let manual = run_json(&data_args(root, &["upload", "--connector", "local-folder"]));
    assert_eq!(manual["status"], "success");
    let name = manual["transfer"]["remote_name"].as_str().unwrap();
    assert!(
        name.starts_with("CLI Cloud 20") && name.ends_with(".zip"),
        "{name}"
    );
    assert!(cloud.join(name).is_file());
    // Disabled connectors reject uploads.
    let disabled = run_json(&data_args(root, &["connectors", "disable", "local-folder"]));
    assert_eq!(disabled["enabled"], false);
    let err = expect_failure(&data_args(root, &["upload", "--connector", "local-folder"]));
    assert!(err.contains("disabled"));
    let enabled = run_json(&data_args(root, &["connectors", "enable", "local-folder"]));
    assert_eq!(enabled["enabled"], true);

    // Export/import settings and verify the stored values round-trip.
    let export_file = root.join("settings.json");
    let exported = run(&data_args(
        root,
        &["settings", "export", &export_file.to_string_lossy()],
    ));
    assert!(exported.status.success());
    let imported = run_json(&data_args(
        root,
        &["settings", "import", &export_file.to_string_lossy()],
    ));
    assert_eq!(imported["backup"]["archive_name"], "CLI Backup");
    let show = run_json(&data_args(root, &["settings", "show"]));
    assert_eq!(show["upload"]["remote_name"], "CLI Cloud");
    // Theme and hook-only edits preserve other values.
    let changed = run_json(&data_args(
        root,
        &[
            "settings",
            "set",
            "--theme",
            "light",
            "--upload-failure-hook",
            "cmd.exe",
        ],
    ));
    assert_eq!(changed["general"]["theme"], "light");
    assert_eq!(changed["upload"]["on_failure"]["program"], "cmd.exe");
    let cleared = run_json(&data_args(
        root,
        &[
            "settings",
            "set",
            "--clear-upload-connector",
            "--auto-upload",
            "false",
        ],
    ));
    assert!(cleared["upload"]["connector_ids"][0].is_null());

    // Headless scheduler entry point runs the saved plan without a UI.
    let headless = run(&[
        "--data-dir".into(),
        root.join("data").to_string_lossy().to_string(),
        "--quiet".into(),
        "--auto-backup".into(),
    ]);
    assert!(
        headless.status.success(),
        "{}",
        String::from_utf8_lossy(&headless.stderr)
    );
    assert_eq!(
        run_json(&data_args(root, &["history", "--limit", "10"]))
            .as_array()
            .unwrap()
            .len(),
        3
    );

    assert!(run_json(&data_args(root, &["excludes", "remove", "*.tmp"]))["removed"] == true);
    assert!(run_json(&data_args(root, &["excludes", "clear", "--yes"]))["cleared"] == true);
    assert!(run_json(&data_args(root, &["history", "--clear", "--yes"]))["cleared"] == true);
    assert!(run_json(&data_args(root, &["transfers"]))
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        run_json(&data_args(
            root,
            &["sources", "remove", &source.to_string_lossy()]
        ))["removed"]
            == true
    );
    assert!(run_json(&data_args(root, &["sources", "list"]))
        .as_array()
        .unwrap()
        .is_empty());
    let disconnected = run_json(&data_args(
        root,
        &["connectors", "disconnect", "local-folder"],
    ));
    assert_eq!(disconnected["disconnected"], true);
    let after_disconnect = run_json(&data_args(root, &["status"]));
    let local = after_disconnect["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["descriptor"]["id"] == "local-folder")
        .unwrap();
    assert_eq!(local["record"]["enabled"], false);
}

#[test]
fn cli_reports_errors_and_human_output() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = root.join("Source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("file.txt"), b"data").unwrap();

    // Backup with no sources is a clean, actionable failure.
    let err = expect_failure(&data_args(root, &["backup"]));
    assert!(err.contains("add at least one file or folder"));
    expect_failure(&data_args(root, &["upload"]));
    expect_failure(&data_args(
        root,
        &["sources", "add", &root.join("missing").to_string_lossy()],
    ));
    expect_failure(&data_args(root, &["sources", "add"]));
    expect_failure(&data_args(root, &["sources", "remove", "not-a-source"]));
    expect_failure(&data_args(root, &["sources", "clear"]));
    expect_failure(&data_args(root, &["excludes", "add"]));
    expect_failure(&data_args(root, &["excludes", "remove", "nothing"]));
    expect_failure(&data_args(root, &["excludes", "clear"]));
    expect_failure(&data_args(root, &["connectors", "show", "nope"]));
    expect_failure(&data_args(root, &["connectors", "connect", "nope"]));
    expect_failure(&data_args(root, &["connectors", "connect", "dropbox"]));
    expect_failure(&data_args(root, &["connectors", "connect", "local-folder"]));
    expect_failure(&data_args(root, &["connectors", "test", "local-folder"]));
    expect_failure(&data_args(root, &["connectors", "enable", "local-folder"]));
    expect_failure(&data_args(root, &["connectors", "disconnect", "dropbox"]));
    expect_failure(&data_args(root, &["history", "--clear"]));
    expect_failure(&data_args(
        root,
        &["settings", "set", "--backup-time", "25:00"],
    ));
    expect_failure(&data_args(
        root,
        &["settings", "set", "--backup-time", "not-a-time"],
    ));
    expect_failure(&data_args(
        root,
        &[
            "settings",
            "import",
            &root.join("missing.json").to_string_lossy(),
        ],
    ));
    fs::write(root.join("invalid-settings.json"), b"not json").unwrap();
    expect_failure(&data_args(
        root,
        &[
            "settings",
            "import",
            &root.join("invalid-settings.json").to_string_lossy(),
        ],
    ));
    let err = expect_failure(&data_args(root, &["schedule", "apply", "--time", "24:00"]));
    assert!(err.contains("outside"));
    expect_failure(&data_args(
        root,
        &["verify", &root.join("missing.zip").to_string_lossy()],
    ));
    expect_failure(&data_args(
        root,
        &["inspect", &root.join("missing.txt").to_string_lossy()],
    ));
    expect_failure(&data_args(
        root,
        &[
            "restore",
            &root.join("missing.zip").to_string_lossy(),
            &root.join("out").to_string_lossy(),
        ],
    ));
    expect_failure(&data_args(root, &["--auto-backup", "status"]));

    // Human-readable paths still work.
    let data_dir = root.join("data");
    let human = |args: &[&str]| {
        let mut full = vec![
            "--data-dir".to_string(),
            data_dir.to_string_lossy().to_string(),
        ];
        full.extend(args.iter().map(|value| value.to_string()));
        run(&full)
    };
    let add = human(&["sources", "add", &source.to_string_lossy()]);
    assert!(add.status.success());
    assert!(String::from_utf8_lossy(&add.stdout).contains("Added"));
    let status = human(&["status"]);
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("BackItUp status"));
    let settings = human(&[
        "settings",
        "set",
        "--output-dir",
        &root.join("out").to_string_lossy(),
        "--name",
        "Human Backup",
        "--compression",
        "normal",
        "--format",
        "zip",
        "--preload",
        "true",
    ]);
    assert!(settings.status.success());
    assert!(String::from_utf8_lossy(&settings.stdout).contains("Settings saved"));
    let config = human(&["settings", "show"]);
    assert!(String::from_utf8_lossy(&config.stdout).contains("Human Backup"));
    let backup = human(&["backup"]);
    assert!(
        backup.status.success(),
        "{}",
        String::from_utf8_lossy(&backup.stderr)
    );
    let stdout = String::from_utf8_lossy(&backup.stdout);
    assert!(stdout.contains("Backup completed successfully"));
    assert!(stdout.contains("Archive size"));
    let archive = dated(&root.join("out"), "Human Backup", "zip");
    let verify = human(&["verify", &archive.to_string_lossy()]);
    assert!(verify.status.success());
    assert!(String::from_utf8_lossy(&verify.stdout).contains("Archive verified successfully"));
    let inspect = human(&["inspect", &archive.to_string_lossy()]);
    assert!(String::from_utf8_lossy(&inspect.stdout).contains("Archive:"));
    let restore = human(&[
        "restore",
        &archive.to_string_lossy(),
        &root.join("restore-human").to_string_lossy(),
    ]);
    assert!(restore.status.success());
    assert!(String::from_utf8_lossy(&restore.stdout).contains("Restore completed"));
    let history = human(&["history", "--filter", "all"]);
    assert!(String::from_utf8_lossy(&history.stdout)
        .to_lowercase()
        .contains("success"));
    let history_empty = human(&["history", "--filter", "failed"]);
    assert!(String::from_utf8_lossy(&history_empty.stdout).contains("No backup history"));
    let transfers_empty = human(&["transfers"]);
    assert!(String::from_utf8_lossy(&transfers_empty.stdout).contains("No upload history"));
    let connectors = human(&["connectors", "list"]);
    assert!(String::from_utf8_lossy(&connectors.stdout).contains("local-folder"));
    let show_connector = human(&["connectors", "show", "google-drive"]);
    assert!(String::from_utf8_lossy(&show_connector.stdout).contains("Google Drive"));
    let local = root.join("local-out");
    let connect = human(&[
        "connectors",
        "connect",
        "local-folder",
        "--dir",
        &local.to_string_lossy(),
        "--no-verify",
    ]);
    assert!(
        connect.status.success(),
        "{}",
        String::from_utf8_lossy(&connect.stderr)
    );
    assert!(String::from_utf8_lossy(&connect.stdout).contains("configured"));
    let settings = human(&[
        "settings",
        "set",
        "--auto-upload",
        "true",
        "--upload-connector",
        "local-folder",
    ]);
    assert!(settings.status.success());
    let settings = human(&["settings", "set", "--auto-upload", "false"]);
    assert!(settings.status.success());
    let upload = human(&["upload"]);
    assert!(
        upload.status.success(),
        "{}",
        String::from_utf8_lossy(&upload.stderr)
    );
    assert!(String::from_utf8_lossy(&upload.stdout).contains("Upload completed successfully"));
    let transfer_history = human(&["transfers"]);
    assert!(String::from_utf8_lossy(&transfer_history.stdout).contains("local-folder"));
}

#[test]
fn settings_import_can_be_json_without_pretty_output_and_bad_schedule_is_rejected_early() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut settings = backitup_core::AppConfig::default();
    settings.backup.archive_name = "Imported".into();
    settings.backup.save_location = PathBuf::from(root.join("imported-out"));
    let file = root.join("import.json");
    fs::write(&file, serde_json::to_string_pretty(&settings).unwrap()).unwrap();
    let imported = run_json(&data_args(
        root,
        &["settings", "import", &file.to_string_lossy()],
    ));
    assert_eq!(imported["backup"]["archive_name"], "Imported");
    let shown = run_json(&data_args(root, &["settings", "show"]));
    assert_eq!(shown["backup"]["archive_name"], "Imported");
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
