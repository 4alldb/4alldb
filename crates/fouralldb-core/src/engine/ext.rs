// SPDX-License-Identifier: AGPL-3.0-only
//! Access to the account tables and chunk rows for an edition built on this engine (ADR-0026).

use super::kv::{self, CHUNKS, COLLECTIONS, EXT_GUARD, GRANTS, Kv, META, RECORDS, TOKENS, USERS};
use super::records::{decode_chunk, encode_chunk};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{DbError, Engine};
use crate::blob::ChunkLoc;

/// Tables an edition may read and write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtTable {
    /// Accounts.
    Users,
    /// API tokens.
    Tokens,
    /// Per-database roles.
    Grants,
    /// Whatever a write guard keeps next to the data.
    Guard,
}

impl ExtTable {
    fn table(self) -> kv::Tbl {
        match self {
            ExtTable::Users => USERS,
            ExtTable::Tokens => TOKENS,
            ExtTable::Grants => GRANTS,
            ExtTable::Guard => EXT_GUARD,
        }
    }
}

/// Documents with their IDs.
pub type ExtDocs = Vec<(Uuid, Map<String, Value>)>;

/// Key/value pairs of one table.
pub type ExtRows = Vec<(Vec<u8>, Vec<u8>)>;

/// One write transaction over the extension tables.
pub struct ExtTx<'a>(pub(super) &'a redb::WriteTransaction);

impl ExtTx<'_> {
    /// The value of `key`.
    pub fn get(&self, t: ExtTable, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        self.0.get(t.table(), key)
    }

    /// Stores `value` under `key`.
    pub fn put(&self, t: ExtTable, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        kv::put(self.0, t.table(), key, value)
    }

    /// Removes `key`.
    pub fn del(&self, t: ExtTable, key: &[u8]) -> Result<(), DbError> {
        kv::del(self.0, t.table(), key).map(drop)
    }

    /// Every row of the table.
    pub fn scan(&self, t: ExtTable) -> Result<ExtRows, DbError> {
        self.0.scan(t.table(), &[])
    }

    /// The rows whose key starts with `prefix`.
    pub fn scan_prefix(&self, t: ExtTable, prefix: &[u8]) -> Result<ExtRows, DbError> {
        self.0.scan(t.table(), prefix)
    }

    /// Whether the collection exists.
    pub fn has_collection(&self, name: &str) -> Result<bool, DbError> {
        Ok(self.0.get(COLLECTIONS, name.as_bytes())?.is_some())
    }

    /// Every document of a collection, as stored.
    pub fn documents(&self, collection: &str) -> Result<ExtDocs, DbError> {
        self.0
            .scan(RECORDS, &kv::key(&[collection.as_bytes()]))?
            .into_iter()
            .map(|(_, v)| {
                let d: Map<String, Value> = serde_json::from_slice(&v).map_err(kv::storage)?;
                let id = d
                    .get("_id")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or_else(|| kv::storage("record without ID"))?;
                Ok((id, d))
            })
            .collect()
    }

    /// Records that the data now depends on `feature` (see [`super::MASKS`]).
    pub fn require_feature(&self, feature: &str) -> Result<(), DbError> {
        kv::put(self.0, META, format!("feature:{feature}").as_bytes(), &[1])
    }
}

/// Read access to the extension tables in a statement's snapshot.
pub struct ExtView<'a>(pub(super) &'a dyn Kv);

impl ExtView<'_> {
    /// The value of `key`.
    pub fn get(&self, t: ExtTable, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        self.0.get(t.table(), key)
    }

    /// The rows whose key starts with `prefix`.
    pub fn scan_prefix(&self, t: ExtTable, prefix: &[u8]) -> Result<ExtRows, DbError> {
        self.0.scan(t.table(), prefix)
    }
}

/// A chunk row: hash, location and reference count.
pub type ChunkRow = ([u8; 32], ChunkLoc, u64);

impl Engine {
    /// Runs the write guard, if any, over `changes` inside `tx`.
    pub(crate) fn guard(
        &self,
        tx: &redb::WriteTransaction,
        changes: &[super::Change],
    ) -> Result<(), DbError> {
        match &self.cfg.guard {
            Some(g) => g.check(&ExtTx(tx), changes),
            None => Ok(()),
        }
    }

    /// What the edition's rules say about JOIN keys, in the snapshot `kv` (FR-140).
    pub(crate) fn join_schema(
        &self,
        kv: &dyn Kv,
    ) -> Result<Option<Box<dyn super::JoinSchema>>, DbError> {
        match &self.cfg.guard {
            Some(g) => g.join_schema(&ExtView(kv)),
            None => Ok(None),
        }
    }

    /// Tells the write guard, if any, that `collection` is being dropped.
    pub(crate) fn guard_drop(
        &self,
        tx: &redb::WriteTransaction,
        collection: &str,
    ) -> Result<(), DbError> {
        match &self.cfg.guard {
            Some(g) => g.drop_collection(&ExtTx(tx), collection),
            None => Ok(()),
        }
    }

    /// The value of `key` in an extension table.
    pub fn ext_get(&self, t: ExtTable, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        kv::read(&self.db)?.get(t.table(), key)
    }

    /// Every row of an extension table.
    pub fn ext_scan(&self, t: ExtTable) -> Result<ExtRows, DbError> {
        kv::read(&self.db)?.scan(t.table(), &[])
    }

    /// Runs `f` in one write transaction; nothing is committed if it fails.
    pub fn ext_update<T>(
        &self,
        f: impl FnOnce(&ExtTx) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let _g = self.write_guard();
        let tx = kv::begin_write(&self.db)?;
        let out = f(&ExtTx(&tx))?;
        tx.commit().map_err(kv::storage)?;
        Ok(out)
    }

    /// The chunk store of this database.
    pub fn blobs(&self) -> &crate::blob::BlobStore {
        &self.blobs
    }

    /// Where new binary chunks go.
    pub fn binary_backend(&self) -> &crate::blob::BinaryBackend {
        &self.cfg.binaries
    }

    /// Every chunk row.
    pub fn chunk_rows(&self) -> Result<Vec<ChunkRow>, DbError> {
        Ok(kv::read(&self.db)?
            .scan(CHUNKS, &[])?
            .into_iter()
            .filter_map(|(k, v)| {
                let (loc, refs) = decode_chunk(&v)?;
                Some((<[u8; 32]>::try_from(k.as_slice()).ok()?, loc, refs))
            })
            .collect())
    }

    /// Points chunk rows at new locations, skipping rows that changed meanwhile (a COMPACT may
    /// have moved them). Durable on return; gives (rows, stored bytes) updated.
    pub fn repoint_chunks(
        &self,
        moves: &[([u8; 32], ChunkLoc, ChunkLoc)],
    ) -> Result<(u64, u64), DbError> {
        let (mut n, mut bytes) = (0, 0);
        let g = self.write_guard();
        let tx = kv::begin_write(&self.db)?;
        for (h, old, new) in moves {
            if let Some((cur, refs)) = tx.get(CHUNKS, h)?.and_then(|v| decode_chunk(&v))
                && cur == *old
            {
                kv::put(&tx, CHUNKS, h, &encode_chunk(new, refs))?;
                n += 1;
                bytes += u64::from(new.stored);
            }
        }
        self.commit_deferred(tx)?;
        drop(g);
        self.barrier()?;
        Ok((n, bytes))
    }
}
