// SPDX-License-Identifier: AGPL-3.0-only
//! Change queue of the derived layer (ADR-0040, FR-107). A write only appends a row to
//! `DV_QUEUE` in its own transaction; `Engine::derive_step` consumes the rows later, outside
//! the writer's path, so a failure here never fails a write.

use super::kv::{self, DV_QUEUE, Kv, META};
use super::{DbError, Engine};
use crate::cypher::Uuid;
use serde_json::json;

/// How much of the derived layer runs (`derive = off | suggest | auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeriveMode {
    /// Nothing is queued or derived.
    Off,
    /// Insights are computed on request; no automatic rule is activated.
    #[default]
    Suggest,
    /// Rules that pass their confidence test are activated by the engine.
    Auto,
}

const SEQ: &[u8] = b"derive:seq";
const DONE: &[u8] = b"derive:done";

fn counter(kv: &dyn Kv, key: &[u8]) -> Result<u64, DbError> {
    Ok(kv::json_get::<u64>(kv, META, key)?.unwrap_or(0))
}

/// Queues one change of a record, in the writer's transaction. `op` is `insert`, `update` or
/// `delete`.
pub(crate) fn enqueue(
    tx: &redb::WriteTransaction,
    mode: DeriveMode,
    coll: &str,
    id: Uuid,
    op: &str,
) -> Result<(), DbError> {
    // The only consumer re-evaluates rules, which happens in `auto` alone: elsewhere a row would
    // be written by the insert and deleted later for nothing.
    if mode != DeriveMode::Auto {
        return Ok(());
    }
    let seq = counter(tx, SEQ)? + 1;
    kv::json_put(tx, META, SEQ, &seq)?;
    kv::json_put(
        tx,
        DV_QUEUE,
        &seq.to_be_bytes(),
        &json!({"coll": coll, "id": id.to_string(), "op": op}),
    )
}

/// Changes waiting and changes consumed so far.
pub(crate) fn counts(kv: &dyn Kv) -> Result<(u64, u64), DbError> {
    Ok((kv.count(DV_QUEUE)?, counter(kv, DONE)?))
}

impl Engine {
    /// Consumes up to `max` queued changes, oldest first, and returns how many. The methods of
    /// the derived layer hook in here; the queue itself is the contract (a row leaves only in
    /// the transaction that processed it).
    pub fn derive_step(&self, max: usize) -> Result<usize, DbError> {
        // An empty queue still checks whether a collection is due for kg maturation.
        let rkv = kv::read(&self.db)?;
        let queued = rkv.count(DV_QUEUE)?;
        let due = super::kg::due_collections(&rkv, &self.cfg)?;
        // Learning reads up to MAX_SCAN records per collection: on this snapshot, without the
        // write lock, so writes are not held back for the whole pass.
        let mut learned = Vec::new();
        for coll in &due {
            if let Some(l) = super::kg::learn(&rkv, self, coll)? {
                learned.push((coll.clone(), l));
            }
        }
        drop(rkv);
        if queued == 0 && learned.is_empty() {
            return Ok(0);
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let tx = kv::begin_write(&self.db)?;
        let rows: Vec<(Vec<u8>, Vec<u8>)> = if queued == 0 {
            Vec::new()
        } else {
            tx.scan(DV_QUEUE, &[])?.into_iter().take(max).collect()
        };
        let batch: Vec<Vec<u8>> = rows.iter().map(|(k, _)| k.clone()).collect();
        // A collection that has doubled since its last pass gets its rules re-evaluated (auto mode).
        let touched: std::collections::BTreeSet<String> = rows
            .iter()
            .filter_map(|(_, v)| serde_json::from_slice::<serde_json::Value>(v).ok())
            .filter(|v| v["op"] != "delete")
            .filter_map(|v| v["coll"].as_str().map(str::to_owned))
            .collect();
        for coll in &touched {
            super::discover::mature(&tx, self, coll)?;
        }
        for (coll, l) in &learned {
            super::kg::store(&tx, coll, l)?;
        }
        for k in &batch {
            kv::del(&tx, DV_QUEUE, k)?;
        }
        let taken = batch.len();
        let done = counter(&tx, DONE)? + taken as u64;
        kv::json_put(&tx, META, DONE, &done)?;
        self.commit_deferred(tx)?;
        Ok(taken)
    }
}
