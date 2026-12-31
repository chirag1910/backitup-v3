use crate::ConnectorError;
use std::io;
use std::path::Path;

pub(crate) fn validate_remote_name(name: &str) -> Result<(), ConnectorError> {
    backitup_core::validate_archive_name(name)
        .map_err(|err| ConnectorError::Config(format!("invalid remote file name: {err}")))
}

/// Of the files at a destination, the dated copies beyond the newest `keep`.
/// `current` is the copy just made and always counts as one of those kept.
pub(crate) fn expired_versions<T>(
    files: impl IntoIterator<Item = (String, T)>,
    base: &str,
    current: &str,
    keep: u32,
) -> Vec<T> {
    let mut older: Vec<((String, u32), T)> = files
        .into_iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(current))
        .filter_map(|(name, file)| {
            // Written by older versions with one copy kept: the oldest.
            if is_undated(&name, base) {
                return Some(((String::new(), 0), file));
            }
            let stamp = backitup_core::version_stamp(&name, base)?;
            let (time, again) = stamp.split_at(15);
            let again = again.trim_start_matches('-').parse().unwrap_or(1);
            Some(((time.to_string(), again), file))
        })
        .collect();
    older.sort_by(|a, b| b.0.cmp(&a.0));
    let others = (keep as usize).saturating_sub(1);
    older
        .into_iter()
        .skip(others)
        .map(|(_, file)| file)
        .collect()
}

/// Which copies to delete, oldest first, so that `needed` bytes fit where `free`
/// are available. `files` are (name, size, how to delete it); the newest older
/// one is never picked. None, if even deleting all the others would not be
/// enough; none of them, if there is already room.
pub(crate) fn copies_to_remove<T>(
    files: Vec<(String, u64, T)>,
    base: &str,
    current: &str,
    needed: u64,
    free: Option<i64>,
) -> Option<Vec<(String, T)>> {
    let files = files
        .into_iter()
        .map(|(name, size, file)| (name.clone(), (name, size, file)));
    let oldest_first = expired_versions(files, base, current, 2).into_iter().rev();
    // With no way to know what is missing, one copy is all that may go.
    let Some(free) = free else {
        let (name, _, file) = { oldest_first }.next()?;
        return Some(vec![(name, file)]);
    };
    let mut short = i128::from(needed) - i128::from(free);
    let mut picked = Vec::new();
    for (name, size, file) in oldest_first {
        if short <= 0 {
            break;
        }
        short -= i128::from(size);
        picked.push((name, file));
    }
    (short <= 0).then_some(picked)
}

/// `name` is the archive called `base`, with no date.
fn is_undated(name: &str, base: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let base = base.to_ascii_lowercase();
    [
        ".zip",
        ".zip.age",
        ".tar.zst",
        ".tar.zst.age",
        ".tar.zstd",
        ".tar.zstd.age",
    ]
    .iter()
    .any(|suffix| lower.strip_suffix(suffix) == Some(base.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn making_room_takes_only_what_is_missing_and_never_the_newest() {
        let files = || {
            [
                ("Cloud 20261228-090000.zip", 10),
                ("Cloud 20261226-090000.zip", 10),
                ("Cloud 20261227-090000.zip", 10),
                ("Cloud 20261225-090000.zip", 10),
                ("Other 20261201-090000.zip", 90),
            ]
            .map(|(name, size)| (name.to_string(), size, ()))
            .to_vec()
        };
        let pick = |needed, free| {
            copies_to_remove(files(), "Cloud", "Cloud 20261229-090000.zip", needed, free).map(
                |picked| {
                    let days = picked.iter().map(|(name, ())| name[12..14].to_string());
                    days.collect::<Vec<_>>().join(" ")
                },
            )
        };
        let days = |text: &str| Some(text.to_string());
        assert_eq!(pick(15, Some(5)), days("25"));
        assert_eq!(pick(25, Some(5)), days("25 26"));
        assert_eq!(pick(15, Some(-10)), days("25 26 27"));
        assert_eq!(pick(15, Some(20)), days(""));
        assert_eq!(pick(15, None), days("25"));
        // Three can go, 30 in all. Short of that, keep them.
        assert_eq!(pick(45, Some(4)), None);
        let one = files()[..1].to_vec();
        assert!(copies_to_remove(one, "Cloud", "new", 1, None).is_none());
    }

    #[test]
    fn only_the_oldest_dated_copies_expire() {
        let names = [
            "Cloud.zip",
            "Cloud 20261224-090000.zip",
            "Cloud 20261226-090000.zip",
            "Cloud 20261226-090000-2.tar.zst",
            "Cloud 20261227-090000.zip.age",
            "Cloud 20261228-090000.zip",
            "Cloud notes.zip",
            "Cloud 20261201-090000.txt",
            "Other 20261201-090000.zip",
        ];
        let files = names.map(|name| (name.to_string(), name));
        assert_eq!(
            expired_versions(files, "cloud", "Cloud 20261228-090000.zip", 3),
            [
                "Cloud 20261226-090000.zip",
                "Cloud 20261224-090000.zip",
                "Cloud.zip"
            ]
        );
    }
}

/// Replace a local or network destination atomically. Canonicalizing the
/// parent gives an extended-length path on Windows, so destinations longer
/// than 260 characters work too.
#[cfg(windows)]
pub(crate) fn atomic_replace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let source_abs = std::fs::canonicalize(source)?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = destination.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name")
    })?;
    let destination_abs = std::fs::canonicalize(parent)?.join(name);
    let from: Vec<u16> = source_abs
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let to: Vec<u16> = destination_abs
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) fn atomic_replace(source: &Path, destination: &Path) -> io::Result<()> {
    std::fs::rename(source, destination)
}
