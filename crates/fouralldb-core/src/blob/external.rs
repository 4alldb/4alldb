// SPDX-License-Identifier: AGPL-3.0-only
//! `BlobStore` methods for chunks kept outside the packs (ADR-0021): attach a backend, read it,
//! sweep dead chunks, raw records.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use super::{BlobError, BlobStore, ChunkLoc, ExternalStore, RECORD_HEADER, Store, pack_path};

impl BlobStore {
    /// Writes new chunks to `ext` instead of the packs; pack chunks stay readable (ADR-0021).
    pub fn with_external(mut self, ext: Arc<dyn ExternalStore>) -> BlobStore {
        self.external = Some(ext);
        self
    }

    /// The attached external store.
    pub fn external(&self) -> Option<&Arc<dyn ExternalStore>> {
        self.external.as_ref()
    }

    /// Backend that receives new chunks.
    pub fn store_kind(&self) -> Store {
        self.external.as_ref().map_or(Store::Packs, |e| e.kind())
    }

    pub(super) fn external_for(&self, kind: Store) -> std::io::Result<&dyn ExternalStore> {
        match &self.external {
            Some(e) if e.kind() == kind => Ok(e.as_ref()),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                format!("binary store '{}' is not configured", kind.as_str()),
            )),
        }
    }

    /// The stored record of a chunk (header and bytes, as it sits where `loc` says).
    pub fn record(&self, hash: &[u8; 32], loc: &ChunkLoc) -> Result<Vec<u8>, BlobError> {
        if loc.store != Store::Packs {
            return Ok(self.external_for(loc.store)?.get(hash)?);
        }
        let mut f = File::open(pack_path(&self.dir, loc.pack))?;
        f.seek(SeekFrom::Start(loc.offset))?;
        let mut record = vec![0u8; RECORD_HEADER + loc.stored as usize];
        f.read_exact(&mut record)?;
        Ok(record)
    }

    /// Deletes external chunks that are not in `live`; returns how many were removed.
    pub fn sweep_external(&self, live: &HashSet<[u8; 32]>) -> Result<u64, BlobError> {
        let Some(ext) = &self.external else {
            return Ok(0);
        };
        let mut removed = 0;
        for h in ext.list()? {
            if !live.contains(&h) {
                ext.delete(&h)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}
