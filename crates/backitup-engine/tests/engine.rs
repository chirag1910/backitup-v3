use backitup_engine::{
    extract_archive, inspect_archive, run_backup, verify_archive, ArchiveFormat, BackupPhase,
    BackupPlan, CompressionLevel, ExtractProgress, JobControl, PreloadConfig, VerifyProgress,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

fn write_fixture(root: &Path) -> u64 {
    let source = root.join("Source");
    fs::create_dir_all(source.join("docs").join("deep")).unwrap();
    fs::create_dir_all(source.join("empty")).unwrap();
    let root_text: &[u8] = b"root file\n";
    let readme: &[u8] = b"# Notes\n\nHello from BackItUp.\n";
    fs::write(source.join("root.txt"), root_text).unwrap();
    fs::write(source.join("docs").join("readme.md"), readme).unwrap();
    let data: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    fs::write(source.join("docs").join("deep").join("data.bin"), &data).unwrap();
    fs::write(source.join("skip.tmp"), b"must not be archived").unwrap();
    (root_text.len() + readme.len() + data.len()) as u64
}

#[test]
fn zip_and_tar_zst_round_trip_with_and_without_ram_preload() {
    let cases = [
        (ArchiveFormat::Zip, CompressionLevel::None, false),
        (ArchiveFormat::Zip, CompressionLevel::Fast, true),
        (ArchiveFormat::TarZst, CompressionLevel::None, true),
        (ArchiveFormat::TarZst, CompressionLevel::Normal, false),
    ];
    for (format, compression, preload) in cases {
        let dir = tempfile::tempdir().unwrap();
        let expected_bytes = write_fixture(dir.path());
        let output_dir = dir.path().join("out");
        fs::create_dir_all(&output_dir).unwrap();
        let output = output_dir.join(format!("Backup.{}", format.extension()));
        let plan = BackupPlan {
            sources: vec![dir.path().join("Source")],
            exclusions: vec!["*.tmp".into()],
            output_path: output.clone(),
            format,
            compression,
            skip_files_on_error: true,
            respect_gitignore: false,
            preload: preload.then(|| PreloadConfig::for_tests(8 * 1024 * 1024, 2 * 1024 * 1024, 3)),
        };
        let control = Arc::new(JobControl::new());
        let mut phases = Vec::new();
        let mut progress_calls = 0usize;
        let outcome = run_backup(&plan, Arc::clone(&control), &mut |progress| {
            progress_calls += 1;
            phases.push(progress.phase);
        })
        .unwrap_or_else(|err| panic!("{format:?}/{compression:?}/{preload}: {err}"));

        assert_eq!(outcome.total_files, 3);
        assert_eq!(outcome.backed_up_files, 3);
        assert_eq!(outcome.total_directories, 4);
        assert_eq!(outcome.bytes_total, expected_bytes);
        assert_eq!(outcome.bytes_processed, expected_bytes);
        assert!(outcome.archive_bytes > 0);
        assert!(outcome.skipped.is_empty());
        assert!(output.is_file());
        assert!(!output_dir
            .join(format!(".~Backup.{}", format.extension()))
            .exists());
        assert!(progress_calls >= 3);
        assert_eq!(phases.last().copied(), Some(BackupPhase::Completed));
        if preload {
            assert!(outcome.preload.enabled);
            assert_eq!(outcome.preload.candidate_files, 3);
            assert_eq!(outcome.preload.hit_files, 3, "{format:?}");
            assert_eq!(outcome.preload.hit_bytes, expected_bytes);
            assert!(outcome.preload.peak_reserved_bytes <= outcome.preload.capacity_bytes);
        } else {
            assert!(!outcome.preload.enabled);
        }

        let info = inspect_archive(&output).unwrap();
        assert_eq!(info.files, 3, "{format:?}");
        assert_eq!(info.directories, 4, "{format:?}");
        assert_eq!(info.total_uncompressed_bytes, expected_bytes, "{format:?}");
        assert_eq!(info.archive_bytes, outcome.archive_bytes);

        let mut verify_calls = 0usize;
        let report = verify_archive(&output, &control, &mut |p: VerifyProgress| {
            assert_eq!(p.phase, "Verifying");
            verify_calls += 1;
        })
        .unwrap_or_else(|err| panic!("verify {format:?}: {err}"));
        assert_eq!(report.bytes_checked, expected_bytes, "{format:?}");
        assert!(
            report.warnings.is_empty(),
            "{format:?}: {:?}",
            report.warnings
        );
        assert!(verify_calls >= 1);

        let restore_dir = dir.path().join("Restored");
        let mut extract_calls = 0usize;
        let extracted = extract_archive(
            &output,
            &restore_dir,
            false,
            &control,
            &mut |_p: ExtractProgress| extract_calls += 1,
        )
        .unwrap_or_else(|err| panic!("extract {format:?}: {err}"));
        assert_eq!(extracted.files_extracted, 3);
        assert_eq!(extracted.bytes_extracted, expected_bytes);
        assert!(extract_calls >= 1);
        let restored_root = restore_dir.join("Source");
        assert_eq!(
            fs::read(restored_root.join("docs").join("deep").join("data.bin"))
                .unwrap()
                .len(),
            300_000
        );
        assert_eq!(
            fs::read_to_string(restored_root.join("docs").join("readme.md")).unwrap(),
            "# Notes\n\nHello from BackItUp.\n"
        );
        assert!(restored_root.join("empty").is_dir());
        assert!(!restored_root.join("skip.tmp").exists());

        // Existing files are protected by default.
        fs::write(restored_root.join("root.txt"), b"keep me").unwrap();
        let second = extract_archive(&output, &restore_dir, false, &control, &mut |_p| {}).unwrap();
        assert_eq!(second.files_extracted, 0);
        assert_eq!(second.skipped_existing, 3);
        assert_eq!(
            fs::read(restored_root.join("root.txt")).unwrap(),
            b"keep me"
        );

        // With overwrite enabled the same files are atomically replaced.
        let third = extract_archive(&output, &restore_dir, true, &control, &mut |_p| {}).unwrap();
        assert_eq!(third.files_extracted, 3);
        assert_eq!(
            fs::read(restored_root.join("root.txt")).unwrap(),
            b"root file\n"
        );
    }
}

#[test]
fn tar_zst_round_trips_long_unicode_paths() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Source");
    let nested = source
        .join("a-very-long-folder-name-that-forces-a-gnu-long-name-extension-in-the-tar-header")
        .join("another-long-folder-name-for-good-measure-and-coverage")
        .join("third-folder-name-to-push-the-archive-path-well-past-one-hundred-characters");
    fs::create_dir_all(&nested).unwrap();
    let file = nested.join("résumé-日本語-notes.txt");
    fs::write(&file, "Unicode survives the round trip.").unwrap();
    let output = dir.path().join("long.tar.zst");
    let plan = BackupPlan {
        sources: vec![source],
        exclusions: vec![],
        output_path: output.clone(),
        format: ArchiveFormat::TarZst,
        compression: CompressionLevel::Fast,
        skip_files_on_error: false,
        respect_gitignore: false,
        preload: None,
    };
    let control = Arc::new(JobControl::new());
    let outcome = run_backup(&plan, Arc::clone(&control), &mut |_p| {}).unwrap();
    assert_eq!(outcome.backed_up_files, 1);
    let restore = dir.path().join("restored");
    let extracted = extract_archive(&output, &restore, true, &control, &mut |_p| {}).unwrap();
    assert_eq!(extracted.files_extracted, 1);
    let restored_file = restore
        .join("Source")
        .join("a-very-long-folder-name-that-forces-a-gnu-long-name-extension-in-the-tar-header")
        .join("another-long-folder-name-for-good-measure-and-coverage")
        .join("third-folder-name-to-push-the-archive-path-well-past-one-hundred-characters")
        .join("résumé-日本語-notes.txt");
    assert_eq!(
        fs::read_to_string(restored_file).unwrap(),
        "Unicode survives the round trip."
    );
}

#[test]
fn archive_output_inside_source_is_not_archived_into_itself() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("data");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("hello.txt"), b"hello").unwrap();
    // A previous archive with the output name already lives inside the source.
    let output = source.join("nightly.zip");
    fs::write(&output, b"previous archive that must not be included").unwrap();
    let plan = BackupPlan {
        sources: vec![source],
        exclusions: vec![],
        output_path: output.clone(),
        format: ArchiveFormat::Zip,
        compression: CompressionLevel::None,
        skip_files_on_error: false,
        respect_gitignore: false,
        preload: None,
    };
    let control = Arc::new(JobControl::new());
    let outcome = run_backup(&plan, control, &mut |_p| {}).unwrap();
    assert_eq!(outcome.total_files, 1);
    assert_eq!(outcome.backed_up_files, 1);
    let info = inspect_archive(&output).unwrap();
    assert_eq!(info.files, 1);
    let restored = dir.path().join("restored");
    extract_archive(&output, &restored, true, &JobControl::new(), &mut |_p| {}).unwrap();
    assert!(!restored.join("data").join("nightly.zip").exists());
}

#[test]
fn skip_on_error_records_missing_source_and_fails_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.txt");
    let missing = dir.path().join("missing.txt");
    fs::write(&good, b"good").unwrap();
    let output = dir.path().join("out.zip");
    let make_plan = |skip: bool| BackupPlan {
        sources: vec![good.clone(), missing.clone()],
        exclusions: vec![],
        output_path: output.clone(),
        format: ArchiveFormat::Zip,
        compression: CompressionLevel::None,
        skip_files_on_error: skip,
        respect_gitignore: false,
        preload: None,
    };
    let control = Arc::new(JobControl::new());
    let err = run_backup(&make_plan(false), Arc::clone(&control), &mut |_p| {});
    assert!(err.is_err());
    assert!(!output.exists());
    let outcome = run_backup(&make_plan(true), control, &mut |_p| {}).unwrap();
    assert_eq!(outcome.total_files, 1);
    assert_eq!(outcome.backed_up_files, 1);
    assert_eq!(outcome.skipped.len(), 1);
    assert!(outcome.skipped[0].path.ends_with("missing.txt"));
}

#[test]
fn cancelled_backup_leaves_existing_archive_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("file.txt"), b"new data").unwrap();
    let output = dir.path().join("backup.zip");
    fs::write(&output, b"old archive").unwrap();
    let plan = BackupPlan {
        sources: vec![source],
        exclusions: vec![],
        output_path: output.clone(),
        format: ArchiveFormat::Zip,
        compression: CompressionLevel::None,
        skip_files_on_error: false,
        respect_gitignore: false,
        preload: None,
    };
    let control = Arc::new(JobControl::new());
    control.cancel();
    let err = run_backup(&plan, control, &mut |_p| {}).unwrap_err();
    assert!(err.is_cancelled());
    assert_eq!(fs::read(&output).unwrap(), b"old archive");
    assert!(!dir.path().join(".~backup.zip").exists());
}

#[test]
fn extraction_rejects_zip_slip_entries() {
    let dir = tempfile::tempdir().unwrap();
    let archive_path = dir.path().join("evil.zip");
    {
        let file = fs::File::create(&archive_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file::<_, ()>("../escaped.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        use std::io::Write;
        zip.write_all(b"escape attempt").unwrap();
        zip.finish().unwrap();
    }
    let destination = dir.path().join("restore");
    let err = extract_archive(
        &archive_path,
        &destination,
        true,
        &JobControl::new(),
        &mut |_p| {},
    )
    .unwrap_err();
    assert!(matches!(
        err,
        backitup_engine::EngineError::UnsafeArchivePath(_)
    ));
    assert!(!dir.path().join("escaped.txt").exists());
    assert!(!destination.join("escaped.txt").exists());
}

#[test]
fn gitignore_mode_honors_repository_rules_without_hiding_dotfiles() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("Repo");
    fs::create_dir_all(repo.join(".git").join("info")).unwrap();
    fs::create_dir_all(repo.join(".github").join("workflows")).unwrap();
    fs::create_dir_all(repo.join("build")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join(".git").join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        repo.join(".git").join("info").join("exclude"),
        "local-secret.txt\n",
    )
    .unwrap();
    fs::write(
        repo.join(".gitignore"),
        "ignored.txt\n*.log\n!keep.log\nbuild/\n.env\n",
    )
    .unwrap();
    fs::write(repo.join("sub").join(".gitignore"), "deep-skip.txt\n").unwrap();

    for name in [
        "keep.txt",
        "ignored.txt",
        "app.log",
        "keep.log",
        ".env",
        "local-secret.txt",
        "build/artifact.txt",
        "sub/keep.txt",
        "sub/deep-skip.txt",
        ".github/workflows/ci.yml",
    ] {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("content of {name}")).unwrap();
    }

    let run = |respect_gitignore: bool, label: &str| {
        let output = dir.path().join(format!("{label}.zip"));
        let plan = BackupPlan {
            sources: vec![repo.clone()],
            exclusions: vec![],
            output_path: output.clone(),
            format: ArchiveFormat::Zip,
            compression: CompressionLevel::None,
            skip_files_on_error: false,
            respect_gitignore,
            preload: None,
        };
        run_backup(&plan, Arc::new(JobControl::new()), &mut |_p| {}).unwrap();
        let restored = dir.path().join(format!("restore-{label}"));
        extract_archive(&output, &restored, true, &JobControl::new(), &mut |_p| {}).unwrap();
        restored.join("Repo")
    };

    let with_rules = run(true, "git-on");
    for present in [
        ".gitignore",
        "keep.txt",
        "keep.log",
        "sub/.gitignore",
        "sub/keep.txt",
        ".github/workflows/ci.yml",
    ] {
        assert!(with_rules.join(present).is_file(), "missing {present}");
    }
    for absent in [
        "ignored.txt",
        "app.log",
        "build/artifact.txt",
        ".env",
        "local-secret.txt",
        "sub/deep-skip.txt",
        ".git/HEAD",
    ] {
        assert!(
            !with_rules.join(absent).exists(),
            "gitignore failed to exclude {absent}"
        );
    }

    let without_rules = run(false, "git-off");
    // The toggle is additive: without it, the previous scanning semantics
    // remain, including explicitly retained dotfiles and repository metadata.
    for present in ["ignored.txt", "app.log", ".env", ".git/HEAD"] {
        assert!(without_rules.join(present).is_file(), "missing {present}");
    }
}
