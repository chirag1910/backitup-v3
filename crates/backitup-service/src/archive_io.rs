//! Password protection for finished archives.
//!
//! BackItUp wraps the already-produced ZIP or TAR.ZST in an age container
//! (`.age`). age supplies scrypt passphrase hardening and authenticated
//! streaming encryption; BackItUp never invents its own file cipher. The
//! container is format-agnostic, so the same password flow protects both
//! archive formats and files remain decryptable with standard age/rage tools.

use crate::error::{Result, ServiceError};
use age::secrecy::SecretString;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::TempPath;

const BUFFER_SIZE: usize = 1024 * 1024;

/// A record of an unprotected temporary file, so that one left behind by a
/// killed program is removed at the next start. The record is held open
/// against every other reader for as long as its owner lives.
pub(crate) struct Noted {
    record: Option<(File, PathBuf)>,
}

impl Noted {
    /// Best effort: failing to note it must not fail the job.
    pub(crate) fn new(data_dir: &Path, temporary: &Path) -> Self {
        let folder = data_dir.join(RECORDS);
        let open = || -> io::Result<(File, PathBuf)> {
            std::fs::create_dir_all(&folder)?;
            let (mut file, path) = tempfile::Builder::new()
                .make_in(&folder, |path| {
                    let mut options = std::fs::OpenOptions::new();
                    options.write(true).create_new(true);
                    #[cfg(windows)]
                    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
                    options.open(path)
                })?
                .keep()?;
            file.write_all(temporary.to_string_lossy().as_bytes())?;
            file.flush()?;
            Ok((file, path))
        };
        Self {
            record: open().ok(),
        }
    }
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let Some((file, path)) = self.record.take() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }
}

const RECORDS: &str = "unprotected-temporaries";

/// Remove what programs that are gone left behind.
pub(crate) fn sweep(data_dir: &Path) {
    let Ok(records) = std::fs::read_dir(data_dir.join(RECORDS)) else {
        return;
    };
    for record in records.flatten() {
        // Fails while the owner is alive.
        let Ok(temporary) = std::fs::read_to_string(record.path()) else {
            continue;
        };
        let temporary = PathBuf::from(temporary);
        if let Some(name) = temporary.file_name() {
            // Only ever files this program names.
            let name = name.to_string_lossy();
            if name.starts_with(".~backitup-plain-") || name.starts_with("backitup-decrypted-") {
                let _ = std::fs::remove_file(temporary.with_file_name(format!(".~{name}")));
                let _ = std::fs::remove_file(&temporary);
            }
        }
        let _ = std::fs::remove_file(record.path());
    }
}

/// An archive ready to be read by the engine. For an encrypted input this
/// owns a temporary decrypted copy; dropping it removes that copy.
pub(crate) struct PreparedArchive {
    pub path: PathBuf,
    _temp: Option<TempPath>,
    _noted: Option<Noted>,
}

impl PreparedArchive {
    fn original(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            _temp: None,
            _noted: None,
        }
    }
}

/// True when the final filename component uses BackItUp's encrypted wrapper.
pub fn is_encrypted_archive(path: &Path) -> bool {
    path.file_name()
        .map(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".age")
        })
        .unwrap_or(false)
}

fn inner_extension(path: &Path) -> Result<&'static str> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let inner = name.strip_suffix(".age").unwrap_or(&name);
    if inner.ends_with(".tar.zst") || inner.ends_with(".tar.zstd") {
        Ok("tar.zst")
    } else if inner.ends_with(".zip") {
        Ok("zip")
    } else {
        Err(ServiceError::InvalidInput(format!(
            "{} is not a supported encrypted archive (expected .zip.age or .tar.zst.age)",
            path.display()
        )))
    }
}

/// Resolve an archive for inspection/verification/extraction. Plain archives
/// pass through untouched. Encrypted archives require `password` and are
/// decrypted to a private temporary file with the original archive extension.
pub(crate) fn prepare_for_read(
    data_dir: &Path,
    path: &Path,
    password: Option<&str>,
) -> Result<PreparedArchive> {
    if !is_encrypted_archive(path) {
        return Ok(PreparedArchive::original(path));
    }
    let password = password.filter(|value| !value.is_empty()).ok_or_else(|| {
        ServiceError::Config(format!(
            "{} is encrypted. Supply its password with the stored archive password, BACKITUP_ARCHIVE_PASSWORD, or --password-stdin.",
            path.display()
        ))
    })?;
    let extension = inner_extension(path)?;
    let file = File::open(path)?;
    let buffered = BufReader::with_capacity(BUFFER_SIZE, file);
    let decryptor = age::Decryptor::new_buffered(buffered).map_err(|err| {
        ServiceError::InvalidInput(format!(
            "could not read the encrypted archive {}: {err}",
            path.display()
        ))
    })?;
    let identity = age::scrypt::Identity::new(SecretString::from(password.to_owned()));
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|_| {
            ServiceError::InvalidInput(format!(
                "could not decrypt {}: the password is incorrect or the file is damaged",
                path.display()
            ))
        })?;

    let suffix = format!(".{extension}");
    let mut temp = tempfile::Builder::new()
        .prefix("backitup-decrypted-")
        .suffix(&suffix)
        .tempfile()?;
    let noted = Noted::new(data_dir, temp.path());
    let copy_result = io::copy(&mut reader, &mut temp);
    if let Err(err) = copy_result {
        let _ = temp.close();
        return Err(ServiceError::InvalidInput(format!(
            "could not decrypt {}: the password is incorrect or the file is damaged ({err})",
            path.display()
        )));
    }
    temp.as_file_mut().flush()?;
    temp.as_file().sync_all()?;
    let temp_path = temp.into_temp_path();
    Ok(PreparedArchive {
        path: temp_path.to_path_buf(),
        _temp: Some(temp_path),
        _noted: Some(noted),
    })
}

/// Encrypt an already-written plaintext archive and atomically replace
/// `destination`. A hidden sibling ciphertext temp is synced before the
/// replace; any previous archive at `destination` survives a failure.
pub(crate) fn encrypt_file(plaintext: &Path, destination: &Path, password: &str) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut ciphertext = tempfile::Builder::new()
        .prefix(".~backitup-encrypted-")
        .suffix(".age.tmp")
        .tempfile_in(parent)?;
    {
        let encryptor =
            age::Encryptor::with_user_passphrase(SecretString::from(password.to_owned()));
        let mut writer = encryptor.wrap_output(&mut ciphertext)?;
        let mut input = BufReader::with_capacity(BUFFER_SIZE, File::open(plaintext)?);
        let mut buffer = vec![0u8; BUFFER_SIZE];
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
        }
        writer.finish()?;
    }
    ciphertext.as_file().sync_all()?;
    let ciphertext_path = ciphertext.into_temp_path();
    backitup_engine::replace_file(&ciphertext_path, destination)
}

/// A small RAII adapter for the plaintext archive produced inside a
/// directory. The engine replaces the placeholder with the finished archive;
/// dropping this guard deletes the plaintext if it is still present.
pub(crate) struct WorkPath {
    guard: TempPath,
}

impl WorkPath {
    pub fn new(directory: &Path, extension: &str) -> io::Result<Self> {
        let suffix = format!(".{extension}");
        let placeholder = tempfile::Builder::new()
            .prefix(".~backitup-plain-")
            .suffix(&suffix)
            .tempfile_in(directory)?;
        let guard = placeholder.into_temp_path();
        Ok(Self { guard })
    }

    pub fn path(&self) -> &Path {
        self.guard.as_ref()
    }
}

#[cfg(test)]
mod leftovers {
    use super::*;

    #[test]
    fn only_a_gone_programs_temporaries_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join(".~backitup-plain-x.zip");
        std::fs::write(&plain, b"secret").unwrap();
        let noted = Noted::new(dir.path(), &plain);
        sweep(dir.path());
        assert!(plain.is_file(), "still in use");
        // A killed program drops its handle but leaves the record.
        let (file, _) = { noted }.record.take().unwrap();
        drop(file);
        sweep(dir.path());
        assert!(!plain.exists());
    }
}
