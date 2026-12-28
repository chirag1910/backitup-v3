//! Tells a backup that is still running apart from one that was cut off. Each
//! running backup holds the lock file open; history is only repaired when
//! nothing holds it. Windows releases it even if the process is killed.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::time::Duration;

const NAME: &str = "backup.lock";

/// Held for as long as a backup runs. Any number can hold it at once.
pub(crate) fn running(data_dir: &Path) -> Option<File> {
    let path = data_dir.join(NAME);
    // Fails harmlessly while another backup holds it: the file then exists.
    let _ = OpenOptions::new().append(true).create(true).open(&path);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path).ok()
}

/// `Some` when no backup is running, keeping new ones out while it is held.
pub(crate) fn idle(data_dir: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(data_dir.join(NAME)).ok()
}

/// Held while a backup writes, so there is only ever one: a second one waits
/// here, whichever process started it. `None` if `give_up` said to stop
/// waiting; `waiting` is told once, when there is someone ahead.
pub(crate) fn turn(
    data_dir: &Path,
    give_up: impl Fn() -> bool,
    waiting: impl FnOnce(),
) -> Option<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let path = data_dir.join("backup.turn");
    let mut waiting = Some(waiting);
    loop {
        if let Ok(file) = options.open(&path) {
            return Some(file);
        }
        // Without a turn file to share there is nothing to wait for.
        if !path.exists() || give_up() {
            return None;
        }
        if let Some(tell) = waiting.take() {
            tell();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_second_backup_waits_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let first = turn(dir.path(), || false, || panic!("nothing to wait for")).unwrap();
        assert!(turn(dir.path(), || true, || {}).is_none());
        let mut told = false;
        let mut held = Some(first);
        let second = turn(
            dir.path(),
            || false,
            || {
                told = true;
                held.take();
            },
        );
        assert!(told && second.is_some());
    }

    #[test]
    fn not_idle_while_any_backup_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(idle(dir.path()).is_some());
        let first = running(dir.path()).unwrap();
        let second = running(dir.path()).unwrap();
        drop(first);
        assert!(idle(dir.path()).is_none());
        drop(second);
        assert!(idle(dir.path()).is_some());
    }
}
