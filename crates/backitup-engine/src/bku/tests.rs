use super::format::{FOOTER_LEN, HEADER_LEN};
use super::*;
use crate::types::{BackupPlan, PreloadConfig};
use crate::{ArchiveFormat, CompressionLevel, EngineError, JobControl};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const DAY: i64 = 86_400_000;
/// Far enough ahead that files written by a test are never "just modified".
const START: i64 = 4_000_000_000_000;
const FAST_KDF: u8 = 4;

struct Lab {
    dir: tempfile::TempDir,
    password: Option<String>,
    days: u32,
    readers: usize,
}

/// Contents that do not compress, different for each seed.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        Self {
            dir,
            password: None,
            days: 30,
            readers: 4,
        }
    }

    fn source(&self) -> PathBuf {
        self.dir.path().join("src")
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("out").join("mine.bku")
    }

    fn write(&self, name: &str, data: &[u8]) {
        let path = self.source().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn plan(&self) -> BackupPlan {
        BackupPlan {
            sources: vec![self.source()],
            exclusions: Vec::new(),
            output_path: self.file(),
            format: ArchiveFormat::TarZst,
            compression: CompressionLevel::Normal,
            skip_files_on_error: true,
            respect_gitignore: false,
            preload: Some(PreloadConfig::for_tests(1 << 30, 1 << 20, self.readers)),
        }
    }

    fn try_run(&self, plan: &BackupPlan, day: i64) -> Result<Outcome, EngineError> {
        let request = BackupRequest {
            keep_days: self.days,
            now_ms: START + day * DAY,
            password: self.password.as_deref(),
            log_n: FAST_KDF,
        };
        backup(plan, &request, &JobControl::new(), &mut |_| {})
    }

    fn run(&self, day: i64) -> Outcome {
        self.try_run(&self.plan(), day).unwrap()
    }

    fn open(&self) -> Archive {
        Archive::open(self.file(), self.password.as_deref()).unwrap()
    }

    /// Restore one point and read everything back.
    fn restored(&self, point: u64) -> BTreeMap<String, Vec<u8>> {
        let target = tempfile::tempdir().unwrap();
        let report = self
            .open()
            .restore(
                &RestoreOptions {
                    point,
                    paths: Vec::new(),
                    versions: Vec::new(),
                    to: Restore::Folder(target.path().to_path_buf()),
                    overwrite: false,
                },
                &JobControl::new(),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(report.failed, Vec::<(String, String)>::new());
        snapshot(&target.path().join("src"))
    }

    fn latest(&self) -> u64 {
        self.open().points().last().unwrap().id
    }
}

/// Every file under a folder, by relative path.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            let name = entry
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (name, fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn only_what_changed_is_added_and_every_date_restores() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 300_000));
    lab.write("sub/b.bin", &noise(2, 200_000));
    lab.write("empty.txt", b"");
    let first = lab.run(0);
    assert_eq!(first.total_files, 3);
    let one = snapshot(&lab.source());

    lab.write("sub/b.bin", &noise(3, 1_000));
    lab.write("c.bin", &noise(1, 300_000)); // The same content as a.bin.
    let second = lab.run(1);
    assert!(second.added_bytes < 20_000, "added {}", second.added_bytes);
    let two = snapshot(&lab.source());

    fs::remove_file(lab.source().join("a.bin")).unwrap();
    lab.run(2);
    let three = snapshot(&lab.source());

    let ids: Vec<u64> = lab.open().points().iter().map(|p| p.id).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(lab.restored(ids[0]), one);
    assert_eq!(lab.restored(ids[1]), two);
    assert_eq!(lab.restored(ids[2]), three);
    assert_eq!(lab.open().versions("src/sub/b.bin").unwrap(), ids[..2]);
    assert_eq!(lab.open().versions("src/a.bin").unwrap(), ids[..1]);
}

#[test]
fn a_run_with_no_changes_writes_nothing() {
    let lab = Lab::new();
    lab.write("a.txt", b"hello");
    lab.run(0);
    let before = fs::read(lab.file()).unwrap();
    let again = lab.run(1);
    assert!(again.point.is_none());
    assert_eq!(fs::read(lab.file()).unwrap(), before);
}

#[test]
fn large_files_are_cut_up_and_a_grown_file_adds_only_the_end() {
    let lab = Lab::new();
    let mut big = noise(7, 9 * 1024 * 1024);
    lab.write("big.log", &big);
    lab.run(0);
    big.extend(noise(8, 100_000));
    lab.write("big.log", &big);
    let second = lab.run(1);
    // The two whole 4 MB pieces are reused.
    assert!(second.added_bytes < 2 * 1024 * 1024);
    assert_eq!(lab.restored(lab.latest())["big.log"], big);
}

#[test]
fn old_dates_leave_but_the_one_before_the_limit_stays() {
    let mut lab = Lab::new();
    lab.days = 30;
    for (day, seed) in [(0, 1), (10, 2), (25, 3), (36, 4)] {
        lab.write("a.bin", &noise(seed, 1000));
        lab.run(day);
    }
    // 30 days before day 36 is day 6: day 0 is how things looked then.
    assert_eq!(lab.open().points().len(), 4);
    lab.write("a.bin", &noise(5, 1000));
    let outcome = lab.run(43);
    assert_eq!(outcome.expired, 1);
    let days: Vec<i64> = lab
        .open()
        .points()
        .iter()
        .map(|p| (p.time_ms - START) / DAY)
        .collect();
    assert_eq!(days, [10, 25, 36, 43]);
}

#[test]
fn a_long_gap_or_wrong_clock_does_not_empty_the_history() {
    let mut lab = Lab::new();
    lab.days = 5;
    for day in 0..4 {
        lab.write("a.bin", &noise(day as u64, 100));
        lab.run(day);
    }
    lab.write("a.bin", &noise(99, 100));
    let outcome = lab.run(5000);
    assert_eq!(outcome.expired, 0);
    assert_eq!(lab.open().points().len(), 5);
}

#[test]
fn a_file_that_cannot_be_read_keeps_its_last_version_marked() {
    let lab = Lab::new();
    lab.write("locked.bin", &noise(1, 5000));
    lab.write("other.bin", &noise(2, 5000));
    lab.run(0);
    lab.write("locked.bin", &noise(3, 6000));
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(lab.source().join("locked.bin"))
            .unwrap()
    };
    let outcome = lab.run(1);
    #[cfg(windows)]
    {
        drop(held);
        assert_eq!(outcome.skipped.len(), 1);
        let items = lab.open().items(lab.latest()).unwrap();
        let locked = items.iter().find(|i| i.path == "src/locked.bin").unwrap();
        assert!(locked.old_since_ms.is_some());
        assert_eq!(lab.restored(lab.latest())["locked.bin"], noise(1, 5000));
    }
    let _ = outcome;
}

#[test]
fn a_source_that_is_away_is_not_treated_as_deleted() {
    let mut lab = Lab::new();
    lab.days = 3;
    lab.write("a.bin", &noise(1, 5000));
    let second = lab.dir.path().join("drive");
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("photo.bin"), noise(2, 5000)).unwrap();
    let mut plan = lab.plan();
    plan.sources.push(second.clone());
    lab.try_run(&plan, 0).unwrap();
    fs::remove_dir_all(&second).unwrap();
    for day in 1..8 {
        lab.write("a.bin", &noise(10 + day as u64, 5000));
        lab.try_run(&plan, day).unwrap();
    }
    // Long after the first date left, the unplugged file is still there.
    let items = lab.open().items(lab.latest()).unwrap();
    let photo = items.iter().find(|i| i.path == "drive/photo.bin").unwrap();
    assert!(photo.old_since_ms.is_some());
}

#[test]
fn a_cancelled_run_leaves_the_file_as_it_was() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 100_000));
    lab.run(0);
    let before = fs::read(lab.file()).unwrap();
    lab.write("b.bin", &noise(2, 20 * 1024 * 1024));
    let control = JobControl::new();
    let request = BackupRequest {
        keep_days: 30,
        now_ms: START + DAY,
        password: None,
        log_n: FAST_KDF,
    };
    let result = backup(&lab.plan(), &request, &control, &mut |progress| {
        if progress.bytes_done > 0 {
            control.cancel();
        }
    });
    assert!(matches!(result, Err(EngineError::Cancelled)), "{result:?}");
    assert_eq!(fs::read(lab.file()).unwrap(), before);
}

#[test]
fn a_cancelled_first_run_leaves_no_file() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 100_000));
    let control = JobControl::new();
    control.cancel();
    let request = BackupRequest {
        keep_days: 30,
        now_ms: START,
        password: None,
        log_n: FAST_KDF,
    };
    assert!(backup(&lab.plan(), &request, &control, &mut |_| {}).is_err());
    let left: Vec<_> = fs::read_dir(lab.file().parent().unwrap())
        .map(|dir| dir.flatten().collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
}

/// Stop the second run after every possible number of bytes.
#[test]
fn cut_off_anywhere_the_earlier_date_still_restores() {
    for password in [None, Some("pw".to_string())] {
        let mut lab = Lab::new();
        lab.password = password;
        lab.write("a.bin", &noise(1, 3000));
        lab.run(0);
        let one = fs::read(lab.file()).unwrap();
        let first = snapshot(&lab.source());
        lab.write("a.bin", &noise(2, 3000));
        lab.run(1);
        let two = fs::read(lab.file()).unwrap();
        let second = snapshot(&lab.source());
        assert_eq!(two[..one.len()], one[..], "a run must only add");

        for cut in (one.len()..two.len()).step_by(7).chain([two.len() - 1]) {
            fs::write(lab.file(), &two[..cut]).unwrap();
            let ids: Vec<u64> = lab.open().points().iter().map(|p| p.id).collect();
            assert_eq!(ids.len(), 1, "cut at {cut}");
        }
        fs::write(lab.file(), &two[..two.len() - 1]).unwrap();
        assert_eq!(lab.restored(lab.latest()), first);
        // The next run cuts the leftover and carries on.
        lab.run(2);
        assert_eq!(lab.restored(lab.latest()), second);
        assert_eq!(lab.open().points().len(), 2);
    }
}

#[test]
fn damage_is_found_and_never_restored_as_good() {
    for password in [None, Some("pw".to_string())] {
        let mut lab = Lab::new();
        lab.password = password;
        lab.write("a.bin", &noise(1, 2000));
        lab.write("b.txt", b"words words words words");
        lab.run(0);
        let good = fs::read(lab.file()).unwrap();
        let expected = snapshot(&lab.source());
        // Flip one byte at a time, all through the file.
        for at in (0..good.len()).step_by(3) {
            let mut bad = good.clone();
            bad[at] ^= 0x41;
            fs::write(lab.file(), &bad).unwrap();
            let Ok(mut archive) = Archive::open(lab.file(), lab.password.as_deref()) else {
                continue;
            };
            let Some(point) = archive.points().last().map(|p| p.id) else {
                continue;
            };
            let target = tempfile::tempdir().unwrap();
            let options = RestoreOptions {
                point,
                paths: Vec::new(),
                versions: Vec::new(),
                to: Restore::Folder(target.path().to_path_buf()),
                overwrite: false,
            };
            if archive
                .restore(&options, &JobControl::new(), &mut |_| {})
                .is_ok()
            {
                for (name, data) in snapshot(&target.path().join("src")) {
                    assert_eq!(data, expected[&name], "byte {at} gave wrong data");
                }
            }
        }
    }
}

#[test]
fn random_and_truncated_files_are_refused_without_crashing() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 500));
    lab.run(0);
    let good = fs::read(lab.file()).unwrap();
    for length in [0, 1, 40, 4095, 4096, 4100, good.len() / 2] {
        fs::write(lab.file(), &good[..length.min(good.len())]).unwrap();
        assert!(Archive::open(lab.file(), None).is_err(), "length {length}");
    }
    fs::write(lab.file(), noise(5, 100_000)).unwrap();
    assert!(Archive::open(lab.file(), None).is_err());
    // A real header with rubbish behind it.
    let mut mixed = good[..HEADER_LEN as usize].to_vec();
    mixed.extend(noise(6, 3_000_000));
    fs::write(lab.file(), mixed).unwrap();
    assert!(Archive::open(lab.file(), None).is_err());
    // A backup never overwrites a file it cannot read.
    assert!(lab.try_run(&lab.plan(), 1).is_err());
    assert_eq!(
        fs::metadata(lab.file()).unwrap().len(),
        HEADER_LEN + 3_000_000
    );
}

#[test]
fn a_backup_stored_inside_a_backup_is_not_taken_for_its_end() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 500));
    lab.run(0);
    let copy = fs::read(lab.file()).unwrap();
    // Random-looking data is stored as it is, footers and all.
    lab.write("copy.bku", &copy);
    lab.run(1);
    let bytes = fs::read(lab.file()).unwrap();
    // Lose the real footer: the one inside the data must not count as new.
    fs::write(lab.file(), &bytes[..bytes.len() - FOOTER_LEN as usize]).unwrap();
    assert_eq!(lab.open().points().len(), 1);
}

#[test]
fn encryption_hides_names_and_needs_the_password() {
    let mut lab = Lab::new();
    lab.password = Some("correct horse".into());
    lab.write(
        "secret-name.txt",
        b"very secret content, very secret content",
    );
    lab.run(0);
    let bytes = fs::read(lab.file()).unwrap();
    for hidden in [&b"secret-name"[..], b"very secret content"] {
        assert!(!bytes.windows(hidden.len()).any(|w| w == hidden));
    }
    assert!(matches!(
        Archive::open(lab.file(), None),
        Err(EngineError::PasswordNeeded)
    ));
    assert!(matches!(
        Archive::open(lab.file(), Some("wrong")),
        Err(EngineError::WrongPassword)
    ));
    assert_eq!(
        lab.restored(lab.latest())["secret-name.txt"],
        b"very secret content, very secret content"
    );
    // Never written without a password by mistake.
    lab.password = None;
    assert!(matches!(
        lab.try_run(&lab.plan(), 1),
        Err(EngineError::EncryptionDiffers { .. })
    ));
}

#[test]
fn a_new_password_replaces_the_old_one_without_rewriting_data() {
    let mut lab = Lab::new();
    lab.password = Some("old".into());
    lab.write("a.bin", &noise(1, 5000));
    lab.run(0);
    let before = fs::read(lab.file()).unwrap();
    change_password(&lab.file(), "old", "new", FAST_KDF).unwrap();
    let after = fs::read(lab.file()).unwrap();
    assert_eq!(before[HEADER_LEN as usize..], after[HEADER_LEN as usize..]);
    assert!(Archive::open(lab.file(), Some("old")).is_err());
    lab.password = Some("new".into());
    assert_eq!(lab.restored(lab.latest())["a.bin"], noise(1, 5000));
    // One damaged slot is not enough to lock the file.
    let mut damaged = fs::read(lab.file()).unwrap();
    damaged[70] ^= 1;
    fs::write(lab.file(), damaged).unwrap();
    assert!(Archive::open(lab.file(), Some("new")).is_ok());
}

fn clean(lab: &Lab) -> Rewrite<'_> {
    Rewrite {
        password: lab.password.as_deref(),
        encryption: None,
        keep_days: None,
        only_if_wasteful: false,
        log_n: FAST_KDF,
    }
}

#[test]
fn tidying_frees_space_and_keeps_every_date() {
    for password in [None, Some("pw".to_string())] {
        let mut lab = Lab::new();
        lab.password = password;
        lab.days = 2;
        lab.write("keep.bin", &noise(1, 100_000));
        let mut expected = Vec::new();
        for day in 0..8 {
            lab.write("churn.bin", &noise(100 + day as u64, 2_000_000));
            lab.run(day);
            expected.push(snapshot(&lab.source()));
        }
        let before = fs::metadata(lab.file()).unwrap().len();
        let mut options = clean(&lab);
        options.only_if_wasteful = true;
        let size = rewrite(&lab.file(), &options, &JobControl::new())
            .unwrap()
            .expect("most of the file is unused");
        assert!(size < before * 2 / 3, "{size} of {before}");
        let ids: Vec<u64> = lab.open().points().iter().map(|p| p.id).collect();
        for (id, want) in ids.iter().zip(&expected[8 - ids.len()..]) {
            assert_eq!(&lab.restored(*id), want);
        }
        // A tidy file is left alone.
        assert!(rewrite(&lab.file(), &options, &JobControl::new())
            .unwrap()
            .is_none());
        // And can still be added to.
        lab.write("churn.bin", &noise(500, 1000));
        lab.run(8);
        assert_eq!(lab.restored(lab.latest()), snapshot(&lab.source()));
    }
}

#[test]
fn encryption_can_be_turned_on_and_off() {
    let mut lab = Lab::new();
    lab.write("name.txt", b"content content content");
    lab.run(0);
    let mut options = clean(&lab);
    options.encryption = Some(Some("pw"));
    rewrite(&lab.file(), &options, &JobControl::new()).unwrap();
    lab.password = Some("pw".into());
    assert!(lab.open().encrypted());
    assert_eq!(lab.restored(lab.latest()), snapshot(&lab.source()));
    let mut options = clean(&lab);
    options.encryption = Some(None);
    rewrite(&lab.file(), &options, &JobControl::new()).unwrap();
    lab.password = None;
    assert!(!lab.open().encrypted());
    assert_eq!(lab.restored(lab.latest()), snapshot(&lab.source()));
}

#[test]
fn restore_keeps_existing_files_unless_told_and_can_pick_a_folder() {
    let lab = Lab::new();
    lab.write("sub/a.txt", b"from the backup");
    lab.write("sub/b.txt", b"b");
    lab.write("c.txt", b"c");
    lab.run(0);
    lab.write("sub/a.txt", b"changed since");
    let mut options = RestoreOptions {
        point: lab.latest(),
        paths: vec!["src/sub".into()],
        versions: Vec::new(),
        to: Restore::Original,
        overwrite: false,
    };
    fs::remove_file(lab.source().join("sub/b.txt")).unwrap();
    let report = lab
        .open()
        .restore(&options, &JobControl::new(), &mut |_| {})
        .unwrap();
    assert_eq!((report.restored, report.kept_existing), (1, 1));
    assert_eq!(
        fs::read(lab.source().join("sub/a.txt")).unwrap(),
        b"changed since"
    );
    options.overwrite = true;
    lab.open()
        .restore(&options, &JobControl::new(), &mut |_| {})
        .unwrap();
    assert_eq!(
        fs::read(lab.source().join("sub/a.txt")).unwrap(),
        b"from the backup"
    );
}

#[test]
fn a_second_writer_is_refused_and_a_reader_is_not() {
    let lab = Lab::new();
    lab.write("a.txt", b"a");
    lab.run(0);
    let mut held = write::open_for_writing(&lab.file()).unwrap();
    assert!(Archive::open(lab.file(), None).is_ok());
    #[cfg(windows)]
    assert!(lab.try_run(&lab.plan(), 1).is_err());
    held.flush().unwrap();
}

#[test]
fn a_damaged_newest_part_is_never_cut_off() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 3000));
    lab.run(0);
    lab.write("a.bin", &noise(2, 3000));
    lab.run(1);
    let mut bytes = fs::read(lab.file()).unwrap();
    // Damage the newest contents page, just before its footer.
    let at = bytes.len() - FOOTER_LEN as usize - 3;
    bytes[at] ^= 1;
    fs::write(lab.file(), &bytes).unwrap();
    assert_eq!(lab.open().points().len(), 1);
    lab.write("a.bin", &noise(3, 3000));
    lab.run(2);
    assert_eq!(fs::read(lab.file()).unwrap()[..bytes.len()], bytes[..]);
    assert_eq!(lab.restored(lab.latest())["a.bin"], noise(3, 3000));
}

#[test]
fn a_damaged_file_list_does_not_stop_later_backups() {
    let lab = Lab::new();
    lab.write("a.bin", &noise(1, 3000));
    lab.run(0);
    let list_at = {
        let archive = lab.open();
        let block = archive.points()[0].list[0];
        archive.catalog.blocks[block as usize].o as usize
    };
    let mut bytes = fs::read(lab.file()).unwrap();
    bytes[list_at + 2] ^= 1;
    fs::write(lab.file(), &bytes).unwrap();
    lab.write("b.bin", &noise(2, 3000));
    let outcome = lab.run(1);
    assert_eq!(outcome.warnings.len(), 1);
    assert_eq!(lab.restored(lab.latest()), snapshot(&lab.source()));
}

/// A well-formed file with whatever contents an attacker likes.
fn forge(path: &Path, list: &List, change: impl FnOnce(&mut Catalog)) {
    let (header, _) = format::Header::new(None, FAST_KDF).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = fs::File::create(path).unwrap();
    file.write_all(&header.bytes()).unwrap();
    drop(file);
    let mut file = write::open_for_writing(path).unwrap();
    let mut end = HEADER_LEN;
    let mut catalog = Catalog::default();
    let list = write::append_list(
        &mut file,
        &mut end,
        &mut catalog.blocks,
        list,
        None,
        &header.id,
    )
    .unwrap();
    catalog.points.push(Point {
        id: 0,
        time_ms: START,
        files: 1,
        bytes: 0,
        list,
    });
    change(&mut catalog);
    let bytes = format::encode_meta(&catalog, None, &header.id).unwrap();
    format::write_end(&mut file, end, &bytes, 1, &header.id).unwrap();
}

#[test]
fn hostile_names_never_leave_the_restore_folder() {
    let lab = Lab::new();
    let outside = lab.dir.path().join("evil.txt");
    let root = |name: &str| Root {
        name: name.into(),
        path: "relative\\place".into(),
    };
    let entry = |r: u32, p: &str| Entry {
        r,
        p: p.into(),
        d: false,
        s: u64::MAX,
        m: i64::MAX,
        c: Vec::new(),
        old: None,
    };
    let list = List {
        roots: vec![root(".."), root("ok"), root("C:")],
        entries: vec![
            entry(0, "evil.txt"),
            entry(1, "../../evil.txt"),
            entry(1, "..\\..\\evil.txt"),
            entry(1, "NUL"),
            entry(1, "file.txt:stream"),
            entry(2, "evil.txt"),
            entry(9, ""),
            entry(9, "/evil.txt"),
        ],
    };
    forge(&lab.file(), &list, |_| {});
    for to in [
        Restore::Folder(lab.dir.path().join("target")),
        Restore::Original,
    ] {
        let options = RestoreOptions {
            point: 0,
            paths: Vec::new(),
            versions: Vec::new(),
            to,
            overwrite: true,
        };
        let report = lab
            .open()
            .restore(&options, &JobControl::new(), &mut |_| {})
            .unwrap();
        assert_eq!(report.restored, 0, "{report:?}");
        assert_eq!(report.failed.len(), list.entries.len(), "{report:?}");
    }
    assert!(!outside.exists());
}

#[test]
fn impossible_sizes_in_the_contents_page_are_refused() {
    let lab = Lab::new();
    for change in [
        (|c: &mut Catalog| c.blocks[0].r = u32::MAX) as fn(&mut Catalog),
        |c| c.blocks[0].n = u32::MAX,
        |c| c.blocks[0].o = u64::MAX,
        |c| c.blocks[0].o = 0,
        |c| c.points[0].list = vec![7],
    ] {
        forge(&lab.file(), &List::default(), change);
        assert!(lab.open().items(0).is_err());
    }
    // A password setting that would need all the memory in the machine.
    let mut locked = Lab::new();
    locked.password = Some("pw".into());
    locked.write("a", b"a");
    assert!(backup(
        &locked.plan(),
        &BackupRequest {
            keep_days: 30,
            now_ms: START,
            password: Some("pw"),
            log_n: 60,
        },
        &JobControl::new(),
        &mut |_| {},
    )
    .is_err());
}

#[test]
fn the_backup_never_includes_itself() {
    let lab = Lab::new();
    lab.write("a.txt", b"a");
    let mut plan = lab.plan();
    plan.output_path = lab.source().join("mine.bku");
    lab.try_run(&plan, 0).unwrap();
    assert!(lab.try_run(&plan, 1).unwrap().point.is_none());
    let mut archive = Archive::open(&plan.output_path, None).unwrap();
    let names: Vec<_> = archive
        .items(0)
        .unwrap()
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert_eq!(names, ["src", "src/a.txt"]);
}

/// Random adds, edits, renames and deletes, checked against copies.
#[test]
fn a_long_random_history_restores_exactly() {
    let mut lab = Lab::new();
    lab.days = 10;
    lab.password = Some("pw".into());
    let mut seed = 12345u64;
    let mut random = move |limit: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 33) % limit
    };
    let mut saved: BTreeMap<u64, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
    for day in 0..60 {
        for _ in 0..random(6) {
            let name = format!("d{}/f{}", random(3), random(12));
            let path = lab.source().join(&name);
            match random(5) {
                0 if path.exists() => fs::remove_file(path).unwrap(),
                1 if path.exists() => {
                    let to = lab.source().join(format!("d0/moved{}", random(5)));
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    fs::rename(path, to).unwrap();
                }
                _ => lab.write(&name, &noise(random(40), random(300_000) as usize)),
            }
        }
        readers_vary(&mut lab, day);
        if let Some(point) = lab.run(day).point {
            saved.insert(point.id, snapshot(&lab.source()));
        }
        if day % 13 == 12 {
            let mut options = clean(&lab);
            options.only_if_wasteful = true;
            rewrite(&lab.file(), &options, &JobControl::new()).unwrap();
        }
    }
    let ids: Vec<u64> = lab.open().points().iter().map(|p| p.id).collect();
    assert!(ids.len() > 3);
    for id in ids {
        assert_eq!(lab.restored(id), saved[&id], "point {id}");
    }
    let report = lab
        .open()
        .check(&JobControl::new(), &mut |_, _| {})
        .unwrap();
    assert!(report.damaged.is_empty());
}

fn readers_vary(lab: &mut Lab, day: i64) {
    lab.readers = 1 + (day as usize % 6);
}

#[test]
fn a_name_stays_with_its_folder_when_another_is_removed() {
    let lab = Lab::new();
    let (first, second) = (
        lab.dir.path().join("one").join("Photos"),
        lab.dir.path().join("two").join("Photos"),
    );
    for (folder, text) in [(&first, b"1"), (&second, b"2")] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("a.txt"), text).unwrap();
    }
    let mut plan = lab.plan();
    plan.sources = vec![first.clone(), second.clone()];
    lab.try_run(&plan, 0).unwrap();
    plan.sources = vec![second.clone()];
    lab.try_run(&plan, 1).unwrap();
    let shown = |lab: &Lab| {
        let mut archive = lab.open();
        let point = lab.latest();
        let items = archive.items(point).unwrap();
        items
            .into_iter()
            .filter(|item| !item.folder)
            .map(|item| item.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(&lab), ["Photos (2)/a.txt"]);
    // A new folder of the same name takes neither of the old ones.
    let third = lab.dir.path().join("three").join("Photos");
    fs::create_dir_all(&third).unwrap();
    fs::write(third.join("a.txt"), b"3").unwrap();
    plan.sources = vec![third, second];
    lab.try_run(&plan, 2).unwrap();
    assert_eq!(shown(&lab), ["Photos (3)/a.txt", "Photos (2)/a.txt"]);
}

#[cfg(windows)]
#[test]
fn an_online_only_file_is_listed_and_does_not_fail_the_backup() {
    let lab = Lab::new();
    lab.write("here.txt", b"here");
    lab.write("cloud.txt", b"elsewhere");
    let marked = std::process::Command::new("attrib")
        .arg("+O")
        .arg(lab.source().join("cloud.txt"))
        .status()
        .unwrap();
    assert!(marked.success());
    let mut plan = lab.plan();
    plan.skip_files_on_error = false;
    let outcome = lab.try_run(&plan, 0).unwrap();
    assert_eq!(outcome.skipped.len(), 1);
    assert!(outcome.skipped[0].reason.contains("only stored online"));
}

#[test]
fn single_files_can_come_from_another_date() {
    let lab = Lab::new();
    lab.write("a.txt", b"first a");
    lab.write("b.txt", b"first b");
    lab.run(0);
    let first = lab.latest();
    lab.write("a.txt", b"second a, longer");
    lab.write("b.txt", b"second b, longer");
    lab.run(1);
    let restore = |paths: Vec<String>| {
        let target = tempfile::tempdir().unwrap();
        let options = RestoreOptions {
            point: lab.latest(),
            paths,
            versions: vec![(first, "src/a.txt".into())],
            to: Restore::Folder(target.path().to_path_buf()),
            overwrite: false,
        };
        let report = lab
            .open()
            .restore(&options, &JobControl::new(), &mut |_| {})
            .unwrap();
        assert!(report.failed.is_empty() && report.renamed.is_empty());
        snapshot(&target.path().join("src"))
    };
    // A folder that holds it: the rest as shown, that file from before.
    let both = restore(vec!["src".into()]);
    assert_eq!(both["a.txt"], b"first a");
    assert_eq!(both["b.txt"], b"second b, longer");
    // On its own it does not bring everything else with it.
    let one = restore(Vec::new());
    assert_eq!(one.len(), 1);
    assert_eq!(one["a.txt"], b"first a");
}
