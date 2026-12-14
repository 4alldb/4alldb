// SPDX-License-Identifier: AGPL-3.0-only
//! EXPORT and IMPORT (FR-90, FR-91; ADR-0022).
//!
//! `EXPORT` writes a portable bundle: JSON lines per collection, the free and shared graph, the
//! original binaries and a manifest with a BLAKE3 per file. Records are named by their old ID,
//! used only as a key inside the bundle. `IMPORT` re-inserts everything through the normal
//! insert path, so every record gets an ID the database generates; the old one stays readable
//! in `_origin.id` (`META.origin.id`), and `id_map-<database>.jsonl` lists old → new.
//!
//! IMPORT is idempotent: records whose `_origin.id` already exists are skipped, and the graph
//! phases record their completion in the database (`meta` table) inside the same transaction.

//! This file holds what both directions share; see `transfer/export.rs` and `transfer/import.rs`.

use serde_json::Value;
use uuid::Uuid;

use super::{DbError, kv};

mod cypher;
mod export;
mod import;
mod restore;

pub(crate) use export::export;
pub(crate) use import::import;

pub(super) const FORMAT: &str = "4alldb-export";
pub(super) const VERSION: u64 = 1;
pub(super) fn io_err(e: impl std::fmt::Display) -> DbError {
    kv::storage(e.to_string())
}

pub(super) fn free_owner() -> Uuid {
    Uuid::nil()
}

pub(super) fn jsonl(lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in lines {
        out.extend_from_slice(l.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

pub(super) fn string_list(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}
