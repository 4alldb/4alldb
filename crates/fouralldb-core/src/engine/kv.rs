// SPDX-License-Identifier: AGPL-3.0-only
//! redb tables, key encoding and a read trait shared by read and write transactions.

use super::DbError;
use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};

pub(crate) type Tbl = TableDefinition<'static, &'static [u8], &'static [u8]>;
/// Key/value pairs returned by a prefix scan.
pub(crate) type Pairs = Vec<(Vec<u8>, Vec<u8>)>;

macro_rules! tables {
    ($($name:ident = $s:literal),* $(,)?) => {
        $(pub(crate) const $name: Tbl = TableDefinition::new($s);)*
        pub(crate) const ALL: &[Tbl] = &[$($name),*];
    };
}

tables! {
    META = "meta",
    COLLECTIONS = "collections",
    RECORDS = "records",
    RECORD_COLL = "record_coll",
    NOTES = "notes",
    PASSAGES = "passages",
    NODES = "graph_nodes",
    RELS = "graph_rels",
    ADJ_OUT = "adj_out",
    ADJ_IN = "adj_in",
    LABEL_IX = "label_index",
    PROP_IX = "prop_index",
    OWNED = "owned",
    ANCHOR = "anchor",
    BINARIES = "binaries",
    ATTACHMENTS = "attachments",
    CHUNKS = "chunks",
    UPLOADS = "uploads",
    INDEXES = "indexes",
    IX_ENTRIES = "ix_entries",
    USERS = "users",
    TOKENS = "tokens",
    GRANTS = "grants",
    EXT_GUARD = "ext_guard",
    // Evidence (ADR-0034, ADR-0035): created with format 3, filled by the evidence track.
    EV_META = "ev_meta",
    EV_CURRENT = "ev_current",
    EV_LEAVES = "ev_leaves",
    EV_TREE = "ev_tree",
    EV_CHECKPOINTS = "ev_checkpoints",
    EV_TOMBSTONES = "ev_tombstones",
    // Derived layer (ADR-0040): a cache that can be dropped and rebuilt.
    DV_QUEUE = "dv_queue",
    DV_STATS = "dv_stats",
    DV_RULES = "dv_rules",
    DV_NODES = "dv_nodes",
    DV_RELS = "dv_rels",
    DV_ADJ_OUT = "dv_adj_out",
    DV_ADJ_IN = "dv_adj_in",
    DV_LABEL_IX = "dv_label_index",
    DV_INSIGHTS = "dv_insights",
    DV_META = "dv_meta",
}

pub(crate) fn storage(e: impl std::fmt::Display) -> DbError {
    let mut d = DbError::new("SRV-STORAGE", &[("detail", e.to_string())]);
    d.detail = e.to_string();
    d
}

/// Concatenates length-prefixed segments (prefix scans work on whole leading segments).
pub(crate) fn key(parts: &[&[u8]]) -> Vec<u8> {
    let mut k = Vec::with_capacity(parts.iter().map(|p| p.len() + 2).sum());
    for p in parts {
        let len = u16::try_from(p.len()).unwrap_or(u16::MAX);
        k.extend_from_slice(&len.to_be_bytes());
        k.extend_from_slice(&p[..len as usize]);
    }
    k
}

/// Splits a key built by [`key`].
pub(crate) fn split(k: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= k.len() {
        let len = u16::from_be_bytes([k[i], k[i + 1]]) as usize;
        let end = (i + 2 + len).min(k.len());
        out.push(&k[i + 2..end]);
        i = end;
    }
    out
}

pub(crate) fn upper(prefix: &[u8]) -> Vec<u8> {
    let mut u = prefix.to_vec();
    u.extend_from_slice(&[0xff, 0xff, 0xff]);
    u
}

/// Read access common to read and write transactions.
pub(crate) trait Kv {
    fn get(&self, t: Tbl, k: &[u8]) -> Result<Option<Vec<u8>>, DbError>;
    fn scan(&self, t: Tbl, prefix: &[u8]) -> Result<Pairs, DbError>;
    /// Keys of a prefix scan, without copying the values.
    fn scan_keys(&self, t: Tbl, prefix: &[u8]) -> Result<Vec<Vec<u8>>, DbError> {
        self.scan_keys_limit(t, prefix, usize::MAX)
    }
    /// The first `limit` keys of a prefix scan: the rest of the range is never read (values
    /// live in the same leaves, so reading every key reads the whole range from disk).
    fn scan_keys_limit(&self, t: Tbl, prefix: &[u8], limit: usize)
    -> Result<Vec<Vec<u8>>, DbError>;
    fn count(&self, t: Tbl) -> Result<u64, DbError>;
}

impl Kv for redb::ReadTransaction {
    fn get(&self, t: Tbl, k: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        Ok(tab.get(k).map_err(storage)?.map(|v| v.value().to_vec()))
    }
    fn scan(&self, t: Tbl, prefix: &[u8]) -> Result<Pairs, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        let hi = upper(prefix);
        let mut out = Vec::new();
        for item in tab.range(prefix..hi.as_slice()).map_err(storage)? {
            let (k, v) = item.map_err(storage)?;
            out.push((k.value().to_vec(), v.value().to_vec()));
        }
        Ok(out)
    }
    fn scan_keys_limit(
        &self,
        t: Tbl,
        prefix: &[u8],
        limit: usize,
    ) -> Result<Vec<Vec<u8>>, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        let hi = upper(prefix);
        let mut out = Vec::new();
        for item in tab
            .range(prefix..hi.as_slice())
            .map_err(storage)?
            .take(limit)
        {
            out.push(item.map_err(storage)?.0.value().to_vec());
        }
        Ok(out)
    }
    fn count(&self, t: Tbl) -> Result<u64, DbError> {
        self.open_table(t).map_err(storage)?.len().map_err(storage)
    }
}

impl Kv for redb::WriteTransaction {
    fn get(&self, t: Tbl, k: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        Ok(tab.get(k).map_err(storage)?.map(|v| v.value().to_vec()))
    }
    fn scan(&self, t: Tbl, prefix: &[u8]) -> Result<Pairs, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        let hi = upper(prefix);
        let mut out = Vec::new();
        for item in tab.range(prefix..hi.as_slice()).map_err(storage)? {
            let (k, v) = item.map_err(storage)?;
            out.push((k.value().to_vec(), v.value().to_vec()));
        }
        Ok(out)
    }
    fn scan_keys_limit(
        &self,
        t: Tbl,
        prefix: &[u8],
        limit: usize,
    ) -> Result<Vec<Vec<u8>>, DbError> {
        let tab = self.open_table(t).map_err(storage)?;
        let hi = upper(prefix);
        let mut out = Vec::new();
        for item in tab
            .range(prefix..hi.as_slice())
            .map_err(storage)?
            .take(limit)
        {
            out.push(item.map_err(storage)?.0.value().to_vec());
        }
        Ok(out)
    }
    fn count(&self, t: Tbl) -> Result<u64, DbError> {
        self.open_table(t).map_err(storage)?.len().map_err(storage)
    }
}

pub(crate) fn put(tx: &redb::WriteTransaction, t: Tbl, k: &[u8], v: &[u8]) -> Result<(), DbError> {
    tx.open_table(t)
        .map_err(storage)?
        .insert(k, v)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn del(tx: &redb::WriteTransaction, t: Tbl, k: &[u8]) -> Result<(), DbError> {
    tx.open_table(t)
        .map_err(storage)?
        .remove(k)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn del_prefix(
    tx: &redb::WriteTransaction,
    t: Tbl,
    prefix: &[u8],
) -> Result<u64, DbError> {
    let keys: Vec<Vec<u8>> = tx.scan(t, prefix)?.into_iter().map(|(k, _)| k).collect();
    for k in &keys {
        del(tx, t, k)?;
    }
    Ok(keys.len() as u64)
}

pub(crate) fn json_get<T: serde::de::DeserializeOwned>(
    kv: &dyn Kv,
    t: Tbl,
    k: &[u8],
) -> Result<Option<T>, DbError> {
    match kv.get(t, k)? {
        Some(b) => Ok(Some(serde_json::from_slice(&b).map_err(storage)?)),
        None => Ok(None),
    }
}

pub(crate) fn json_put<T: serde::Serialize>(
    tx: &redb::WriteTransaction,
    t: Tbl,
    k: &[u8],
    v: &T,
) -> Result<(), DbError> {
    put(tx, t, k, &serde_json::to_vec(v).map_err(storage)?)
}

pub(crate) fn create_all(db: &redb::Database) -> Result<(), DbError> {
    // Restarts skip the write (and its disk sync) when every table already exists.
    let rt = db.begin_read().map_err(storage)?;
    if ALL.iter().all(|t| rt.open_table(*t).is_ok()) {
        return Ok(());
    }
    drop(rt);
    let tx = begin_write(db)?;
    for t in ALL {
        tx.open_table(*t).map_err(storage)?;
    }
    tx.commit().map_err(storage)
}

/// Starts a write transaction with quick-repair: the allocator state is saved with each
/// commit, so reopening after a crash (or a killed server) takes milliseconds instead of a
/// walk over the whole file (a 4 GB database took 6 to 11 minutes on a hard disk).
pub(crate) fn begin_write(db: &redb::Database) -> Result<redb::WriteTransaction, DbError> {
    let mut tx = db.begin_write().map_err(storage)?;
    tx.set_quick_repair(true);
    Ok(tx)
}

pub(crate) fn read(db: &redb::Database) -> Result<redb::ReadTransaction, DbError> {
    db.begin_read().map_err(storage)
}

/// Sortable encoding of a JSON scalar for secondary indexes (`docs/spec/storage-formats.md`).
pub(crate) fn sortable(v: &serde_json::Value) -> Option<Vec<u8>> {
    use serde_json::Value;
    Some(match v {
        Value::Null => vec![0],
        Value::Bool(false) => vec![1],
        Value::Bool(true) => vec![2],
        Value::Number(n) => {
            let f = n.as_f64()?;
            let bits = f.to_bits();
            let ordered = if f.is_sign_negative() {
                !bits
            } else {
                bits ^ (1 << 63)
            };
            let mut out = vec![3];
            out.extend_from_slice(&ordered.to_be_bytes());
            out
        }
        Value::String(s) => {
            let mut out = vec![4];
            out.extend_from_slice(s.as_bytes());
            out
        }
        Value::Array(_) | Value::Object(_) => return None,
    })
}
