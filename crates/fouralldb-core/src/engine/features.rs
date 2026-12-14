// SPDX-License-Identifier: AGPL-3.0-only
//! A data directory records the edition features it uses, so that an edition lacking one refuses
//! to open it instead of losing data (ADR-0026).

use super::kv::{self, CHUNKS, Kv, META};
use super::records::decode_chunk;
use super::{DbError, EngineConfig};
use crate::blob::{BinaryBackend, Store};

/// Binary chunks kept outside the data directory.
pub const EXTERNAL_BINARIES: &str = "external-binaries";
/// DOC masks, which every write must obey.
pub const MASKS: &str = "masks";

const EXTERNAL_KEY: &[u8] = b"feature:external-binaries";
const SCANNED_KEY: &[u8] = b"features_scanned";

pub(super) fn check(db: &redb::Database, cfg: &EngineConfig) -> Result<(), DbError> {
    if kv::read(db)?
        .get(META, format!("feature:{MASKS}").as_bytes())?
        .is_some()
        && !cfg.supports.contains(&MASKS)
    {
        return Err(required(MASKS));
    }
    let used = {
        let snap = kv::read(db)?;
        let marked = snap.get(META, EXTERNAL_KEY)?.is_some();
        // Data written before the marker existed: look once at where the chunks are.
        let found = !marked
            && snap.get(META, SCANNED_KEY)?.is_none()
            && snap
                .scan(CHUNKS, &[])?
                .iter()
                .any(|(_, v)| decode_chunk(v).is_some_and(|(l, _)| l.store != Store::Packs));
        marked || found
    };
    let uses_now = matches!(cfg.binaries, BinaryBackend::External(_));
    let tx = db.begin_write().map_err(kv::storage)?;
    kv::put(&tx, META, SCANNED_KEY, &[1])?;
    if used || uses_now {
        kv::put(&tx, META, EXTERNAL_KEY, &[1])?;
    }
    tx.commit().map_err(kv::storage)?;
    if (used || uses_now) && !cfg.supports.contains(&EXTERNAL_BINARIES) {
        return Err(required(EXTERNAL_BINARIES));
    }
    Ok(())
}

pub(super) fn required(feature: &str) -> DbError {
    DbError::new("SRV-EDITION-REQUIRED", &[("feature", feature.into())])
}
