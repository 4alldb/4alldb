// SPDX-License-Identifier: AGPL-3.0-only
//! Chunk backends outside the pack files (Strategy, ADR-0021): a local directory or an object store.
//! A chunk is stored as one object holding the same record as a pack entry (hash, raw and stored
//! sizes, flags, bytes), so verification is shared with the packs.

use std::sync::Arc;

/// Where the bytes of a chunk live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Store {
    /// Pack files inside the data directory (default).
    #[default]
    Packs,
    /// One file per chunk in a configured directory.
    Directory,
    /// One object per chunk in an object store (S3, GCS, Azure).
    Object,
}

impl Store {
    /// Stable byte for the `chunks` table.
    pub fn code(self) -> u8 {
        match self {
            Store::Packs => 0,
            Store::Directory => 1,
            Store::Object => 2,
        }
    }

    /// Inverse of [`Store::code`]; unknown bytes are `None`.
    pub fn from_code(b: u8) -> Option<Store> {
        match b {
            0 => Some(Store::Packs),
            1 => Some(Store::Directory),
            2 => Some(Store::Object),
            _ => None,
        }
    }

    /// Name used in configuration and output.
    pub fn as_str(self) -> &'static str {
        match self {
            Store::Packs => "internal",
            Store::Directory => "directory",
            Store::Object => "object",
        }
    }
}

/// A backend holding one record per chunk, keyed by the chunk hash.
pub trait ExternalStore: Send + Sync + std::fmt::Debug {
    /// Which [`Store`] this is.
    fn kind(&self) -> Store;
    /// Stores `record` durably before returning (it precedes the KV commit, FR-03).
    fn put(&self, hash: &[u8; 32], record: &[u8]) -> std::io::Result<()>;
    /// Reads the record of `hash`.
    fn get(&self, hash: &[u8; 32]) -> std::io::Result<Vec<u8>>;
    /// Deletes the record of `hash` (missing is not an error).
    fn delete(&self, hash: &[u8; 32]) -> std::io::Result<()>;
    /// Every stored hash.
    fn list(&self) -> std::io::Result<Vec<[u8; 32]>>;
}

/// Parses a 64-character lowercase hex hash.
pub fn parse_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Opens the external backend an edition provides.
pub trait BackendProvider: Send + Sync + std::fmt::Debug {
    /// The same backend restricted to one database (its own subdirectory or key prefix).
    fn scoped(&self, database: &str) -> Arc<dyn BackendProvider>;
    /// Opens the store.
    fn open(&self) -> std::io::Result<Arc<dyn ExternalStore>>;
    /// Opens another store of the same kind with these settings (a backup mirror).
    fn open_target(&self, _target: &str) -> std::io::Result<Arc<dyn ExternalStore>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// The local directory holding the chunks, if this store is one.
    fn local_dir(&self) -> Option<std::path::PathBuf> {
        None
    }
}

/// Where new chunks go.
#[derive(Debug, Clone, Default)]
pub enum BinaryBackend {
    /// Pack files inside the data directory (default).
    #[default]
    Internal,
    /// A store provided by the edition.
    External(Arc<dyn BackendProvider>),
}

impl BinaryBackend {
    /// The same backend restricted to one database.
    pub fn scoped(&self, database: &str) -> BinaryBackend {
        match self {
            BinaryBackend::Internal => BinaryBackend::Internal,
            BinaryBackend::External(p) => BinaryBackend::External(p.scoped(database)),
        }
    }

    /// Opens the backend; `None` means the packs.
    pub fn open(&self) -> std::io::Result<Option<Arc<dyn ExternalStore>>> {
        match self {
            BinaryBackend::Internal => Ok(None),
            BinaryBackend::External(p) => p.open().map(Some),
        }
    }
}
