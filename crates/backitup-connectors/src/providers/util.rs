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
