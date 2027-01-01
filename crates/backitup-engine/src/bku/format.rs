//! The bytes of a `.bku` file: header, blocks, catalog and footer.
//!
//! ```text
//! header (4 KiB) | blocks | catalog | footer | blocks | catalog | footer ...
//! ```
//!
//! A run only adds to the end. The last good footer says what the file holds.
//! Nothing read from a file is trusted: every offset and size is checked
//! before it is used.

use crate::EngineError;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

pub(crate) const HEADER_LEN: u64 = 4096;
pub(crate) const FOOTER_LEN: u64 = 96;
const MAGIC: &[u8; 8] = b"BKITUP1\n";
const FOOTER_MAGIC: &[u8; 8] = b"BKUFOOT1";
const VERSION: u32 = 1;
const FLAG_ENCRYPTED: u32 = 1;
const SLOT_AT: [u64; 2] = [64, 320];
const SLOT_LEN: usize = 129;

/// Size of the pieces large files are cut into.
pub(crate) const CHUNK: usize = 4 * 1024 * 1024;
/// A block is closed once it holds `CHUNK` bytes, so it never exceeds this.
pub(crate) const MAX_BLOCK: usize = 2 * CHUNK;
/// Upper bound for one unpacked catalog or list.
const MAX_META: u64 = 1 << 30;
/// zstd level, the same as the old "Normal".
const LEVEL: i32 = 7;

/// Cost of turning a password into a key. Readers refuse anything larger.
pub const KDF_LOG_N: u8 = 17;
const MAX_LOG_N: u8 = 20;

pub(crate) type Key = [u8; 32];
pub(crate) type FileId = [u8; 16];

pub(crate) fn damaged(what: impl Into<String>) -> EngineError {
    EngineError::DamagedArchive(what.into())
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], EngineError> {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| EngineError::Io(io::Error::other(err.to_string())))?;
    Ok(bytes)
}

pub(crate) fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub(crate) fn hex(data: &[u8]) -> String {
    use std::fmt::Write;
    data.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

// ---- encryption ----

fn seal(key: &Key, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, EngineError> {
    let nonce = random::<24>()?;
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let sealed = cipher
        .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad })
        .map_err(|_| EngineError::Io(io::Error::other("encryption failed")))?;
    let mut out = Vec::with_capacity(24 + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn unseal(key: &Key, aad: &[u8], data: &[u8]) -> Result<Vec<u8>, EngineError> {
    if data.len() < 24 {
        return Err(damaged("an encrypted part is too short"));
    }
    let nonce: [u8; 24] = data[..24].try_into().expect("24 bytes");
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &data[24..],
                aad,
            },
        )
        .map_err(|_| damaged("an encrypted part was changed or is damaged"))
}

fn password_key(
    password: &str,
    salt: &[u8],
    log_n: u8,
    r: u32,
    p: u32,
) -> Result<Key, EngineError> {
    if log_n > MAX_LOG_N || r == 0 || r > 16 || p == 0 || p > 4 {
        return Err(damaged("the password settings are out of range"));
    }
    let params = scrypt::Params::new(log_n, r, p).map_err(|_| damaged("bad password settings"))?;
    let mut key = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut key)
        .map_err(|_| damaged("bad password settings"))?;
    Ok(key)
}

fn build_slot(
    id: &FileId,
    key: &Key,
    password: &str,
    log_n: u8,
) -> Result<[u8; SLOT_LEN], EngineError> {
    let salt = random::<16>()?;
    let (r, p) = (8u32, 1u32);
    let wrapping = password_key(password, &salt, log_n, r, p)?;
    let wrapped = seal(&wrapping, id, key)?;
    let mut slot = [0u8; SLOT_LEN];
    slot[0] = log_n;
    slot[1..5].copy_from_slice(&r.to_le_bytes());
    slot[5..9].copy_from_slice(&p.to_le_bytes());
    slot[9..25].copy_from_slice(&salt);
    // 24 bytes of nonce, 32 of key, 16 of tag.
    slot[25..97].copy_from_slice(&wrapped);
    let check = sha(&slot[..97]);
    slot[97..].copy_from_slice(&check);
    Ok(slot)
}

fn open_slot(id: &FileId, slot: &[u8], password: &str) -> Option<Key> {
    if sha(&slot[..97]) != slot[97..] {
        return None;
    }
    let r = u32::from_le_bytes(slot[1..5].try_into().ok()?);
    let p = u32::from_le_bytes(slot[5..9].try_into().ok()?);
    let wrapping = password_key(password, &slot[9..25], slot[0], r, p).ok()?;
    unseal(&wrapping, id, &slot[25..97]).ok()?.try_into().ok()
}

// ---- header ----

#[derive(Clone)]
pub(crate) struct Header {
    pub id: FileId,
    pub encrypted: bool,
    slots: [[u8; SLOT_LEN]; 2],
}

impl Header {
    /// A header for a new file, and the key that encrypts it.
    pub fn new(password: Option<&str>, log_n: u8) -> Result<(Self, Option<Key>), EngineError> {
        Self::with_id(random::<16>()?, password, log_n)
    }

    pub fn with_id(
        id: FileId,
        password: Option<&str>,
        log_n: u8,
    ) -> Result<(Self, Option<Key>), EngineError> {
        let mut header = Self {
            id,
            encrypted: password.is_some(),
            slots: [[0; SLOT_LEN]; 2],
        };
        let key = match password {
            Some(password) => {
                let key = random::<32>()?;
                let slot = build_slot(&id, &key, password, log_n)?;
                header.slots = [slot, slot];
                Some(key)
            }
            None => None,
        };
        Ok((header, key))
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_LEN as usize];
        out[..8].copy_from_slice(MAGIC);
        out[8..12].copy_from_slice(&VERSION.to_le_bytes());
        let flags = if self.encrypted { FLAG_ENCRYPTED } else { 0 };
        out[12..16].copy_from_slice(&flags.to_le_bytes());
        out[16..32].copy_from_slice(&self.id);
        let check = sha(&out[..32]);
        out[32..40].copy_from_slice(&check[..8]);
        for (at, slot) in SLOT_AT.iter().zip(&self.slots) {
            let at = *at as usize;
            out[at..at + SLOT_LEN].copy_from_slice(slot);
        }
        out
    }

    pub fn read(file: &mut File) -> Result<Self, EngineError> {
        let mut bytes = vec![0u8; HEADER_LEN as usize];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut bytes)
            .map_err(|_| damaged("this is not a BackItUp backup file"))?;
        if &bytes[..8] != MAGIC {
            return Err(damaged("this is not a BackItUp backup file"));
        }
        if sha(&bytes[..32])[..8] != bytes[32..40] {
            return Err(damaged("the start of the file is damaged"));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
        if version != VERSION {
            return Err(EngineError::UnsupportedArchive(
                "this backup was made by a newer BackItUp. Update the app to open it".into(),
            ));
        }
        let flags = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
        let slot = |at: u64| {
            let at = at as usize;
            bytes[at..at + SLOT_LEN].try_into().expect("slot length")
        };
        Ok(Self {
            id: bytes[16..32].try_into().expect("16 bytes"),
            encrypted: flags & FLAG_ENCRYPTED != 0,
            slots: [slot(SLOT_AT[0]), slot(SLOT_AT[1])],
        })
    }

    /// The key that opens this file. `None` when it is not encrypted.
    pub fn unlock(&self, password: Option<&str>) -> Result<Option<Key>, EngineError> {
        if !self.encrypted {
            return Ok(None);
        }
        let password = password.ok_or(EngineError::PasswordNeeded)?;
        self.slots
            .iter()
            .find_map(|slot| open_slot(&self.id, slot, password))
            .map(Some)
            .ok_or(EngineError::WrongPassword)
    }
}

/// Lock the same key with a new password. One slot is always readable, so an
/// interruption leaves either the old password or the new one working.
pub(crate) fn change_password(
    file: &mut File,
    header: &Header,
    key: &Key,
    password: &str,
    log_n: u8,
) -> Result<(), EngineError> {
    let slot = build_slot(&header.id, key, password, log_n)?;
    for at in [SLOT_AT[1], SLOT_AT[0]] {
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&slot)?;
        file.sync_all()?;
    }
    Ok(())
}

// ---- blocks ----

/// Where one block is and how to read it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BlockMeta {
    /// Offset in the file.
    pub o: u64,
    /// Bytes in the file.
    pub n: u32,
    /// Bytes once unpacked.
    pub r: u32,
    /// Compressed with zstd.
    pub z: bool,
    /// SHA-256 of the bytes in the file.
    pub h: String,
}

/// A block ready to be written.
pub(crate) struct Packed {
    pub bytes: Vec<u8>,
    pub raw: u32,
    pub compressed: bool,
}

/// Compress (when it helps) and encrypt.
pub(crate) fn pack(raw: &[u8], key: Option<&Key>, id: &FileId) -> Result<Packed, EngineError> {
    let squeezed = zstd::bulk::compress(raw, LEVEL)?;
    let compressed = squeezed.len() < raw.len();
    let body = if compressed { squeezed } else { raw.to_vec() };
    let bytes = match key {
        Some(key) => seal(key, id, &body)?,
        None => body,
    };
    Ok(Packed {
        bytes,
        raw: raw.len() as u32,
        compressed,
    })
}

pub(crate) fn read_at(file: &mut File, offset: u64, len: u64) -> Result<Vec<u8>, EngineError> {
    let end = file.metadata()?.len();
    if offset < HEADER_LEN || offset.checked_add(len).is_none_or(|stop| stop > end) {
        return Err(damaged("a part of the file is missing"));
    }
    let mut bytes = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn read_block(
    file: &mut File,
    meta: &BlockMeta,
    key: Option<&Key>,
    id: &FileId,
) -> Result<Vec<u8>, EngineError> {
    if meta.r as usize > MAX_BLOCK || meta.n as usize > MAX_BLOCK + 64 {
        return Err(damaged("a block is larger than it can be"));
    }
    let bytes = read_at(file, meta.o, u64::from(meta.n))?;
    if hex(&sha(&bytes)) != meta.h {
        return Err(damaged("a block does not match its check value"));
    }
    let body = match key {
        Some(key) => unseal(key, id, &bytes)?,
        None => bytes,
    };
    let raw = if meta.z {
        zstd::bulk::decompress(&body, meta.r as usize)
            .map_err(|_| damaged("a block cannot be unpacked"))?
    } else {
        body
    };
    if raw.len() != meta.r as usize {
        return Err(damaged("a block has the wrong size"));
    }
    Ok(raw)
}

// ---- catalog and footer ----

pub(crate) fn encode_meta<T: Serialize>(
    value: &T,
    key: Option<&Key>,
    id: &FileId,
) -> Result<Vec<u8>, EngineError> {
    let json = serde_json::to_vec(value).map_err(|err| EngineError::Io(err.into()))?;
    let squeezed = zstd::bulk::compress(&json, LEVEL)?;
    match key {
        Some(key) => seal(key, id, &squeezed),
        None => Ok(squeezed),
    }
}

pub(crate) fn decode_meta<T: DeserializeOwned>(
    bytes: &[u8],
    key: Option<&Key>,
    id: &FileId,
) -> Result<T, EngineError> {
    let opened;
    let squeezed = match key {
        Some(key) => {
            opened = unseal(key, id, bytes)?;
            &opened[..]
        }
        None => bytes,
    };
    let mut json = Vec::new();
    zstd::stream::read::Decoder::new(squeezed)?
        .take(MAX_META)
        .read_to_end(&mut json)
        .map_err(|_| damaged("the contents page cannot be unpacked"))?;
    serde_json::from_slice(&json).map_err(|_| damaged("the contents page cannot be read"))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Footer {
    pub at: u64,
    pub catalog_at: u64,
    pub catalog_len: u64,
    /// Goes up with every write, so an older copy can be told apart.
    pub sequence: u64,
    catalog_sha: [u8; 32],
}

impl Footer {
    /// Where the file ends once this footer is the last thing in it.
    pub fn end(&self) -> u64 {
        self.at + FOOTER_LEN
    }

    fn bytes(&self, id: &FileId) -> [u8; FOOTER_LEN as usize] {
        let mut out = [0u8; FOOTER_LEN as usize];
        out[..8].copy_from_slice(FOOTER_MAGIC);
        out[8..24].copy_from_slice(id);
        out[24..32].copy_from_slice(&self.at.to_le_bytes());
        out[32..40].copy_from_slice(&self.catalog_at.to_le_bytes());
        out[40..48].copy_from_slice(&self.catalog_len.to_le_bytes());
        out[48..56].copy_from_slice(&self.sequence.to_le_bytes());
        out[56..88].copy_from_slice(&self.catalog_sha);
        let check = sha(&out[..88]);
        out[88..].copy_from_slice(&check[..8]);
        out
    }

    /// A footer found at `at`, if it really is one of this file. It records
    /// its own position, so a copy stored as someone's data does not count.
    fn parse(bytes: &[u8], at: u64, id: &FileId) -> Option<Self> {
        if &bytes[..8] != FOOTER_MAGIC
            || &bytes[8..24] != id
            || sha(&bytes[..88])[..8] != bytes[88..]
        {
            return None;
        }
        let number = |from: usize| {
            u64::from_le_bytes(bytes[from..from + 8].try_into().ok().unwrap_or_default())
        };
        let footer = Self {
            at: number(24),
            catalog_at: number(32),
            catalog_len: number(40),
            sequence: number(48),
            catalog_sha: bytes[56..88].try_into().ok()?,
        };
        let inside = footer.catalog_at >= HEADER_LEN
            && footer
                .catalog_at
                .checked_add(footer.catalog_len)
                .is_some_and(|end| end <= at);
        (footer.at == at && inside).then_some(footer)
    }
}

/// Write a catalog and the footer that makes it current, at `at`.
pub(crate) fn write_end(
    file: &mut File,
    at: u64,
    catalog: &[u8],
    sequence: u64,
    id: &FileId,
) -> Result<Footer, EngineError> {
    file.seek(SeekFrom::Start(at))?;
    file.write_all(catalog)?;
    // The catalog must be on disk before a footer points at it.
    file.sync_data()?;
    let footer = Footer {
        at: at + catalog.len() as u64,
        catalog_at: at,
        catalog_len: catalog.len() as u64,
        sequence,
        catalog_sha: sha(catalog),
    };
    file.write_all(&footer.bytes(id))?;
    file.sync_all()?;
    Ok(footer)
}

/// The newest footer whose catalog is intact, searching back from the end.
pub(crate) fn last_footer(file: &mut File, id: &FileId) -> Result<(Footer, Vec<u8>), EngineError> {
    const WINDOW: u64 = 1 << 20;
    let length = file.metadata()?.len();
    let mut high = length;
    while high >= HEADER_LEN + FOOTER_LEN {
        let low = high.saturating_sub(WINDOW).max(HEADER_LEN);
        // Reach past `high` so a footer on the boundary is not missed.
        let stop = (high + FOOTER_LEN).min(length);
        let window = read_at(file, low, stop - low)?;
        let mut start = window.len().saturating_sub(FOOTER_LEN as usize) + 1;
        while start > 0 {
            start -= 1;
            let slice = &window[start..];
            if slice.len() < FOOTER_LEN as usize || slice[0] != FOOTER_MAGIC[0] {
                continue;
            }
            let at = low + start as u64;
            if let Some(footer) = Footer::parse(&slice[..FOOTER_LEN as usize], at, id) {
                let catalog = read_at(file, footer.catalog_at, footer.catalog_len)?;
                if sha(&catalog) == footer.catalog_sha {
                    return Ok((footer, catalog));
                }
            }
        }
        if low == HEADER_LEN {
            break;
        }
        high = low;
    }
    Err(damaged("no complete backup was found in the file"))
}
