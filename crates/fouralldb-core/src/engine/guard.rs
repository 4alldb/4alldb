// SPDX-License-Identifier: AGPL-3.0-only
//! The hook an edition uses to check document writes inside their own transaction (ADR-0026).

use serde_json::{Map, Value};
use uuid::Uuid;

use super::{DbError, ExtTx, ExtView};

/// One document before and after a write; `None` on the side where it does not exist.
#[derive(Debug, Clone)]
pub struct Change {
    /// Collection of the record.
    pub collection: String,
    /// Record ID.
    pub id: Uuid,
    /// Stored document before the write.
    pub before: Option<Map<String, Value>>,
    /// Stored document after the write.
    pub after: Option<Map<String, Value>>,
}

/// Checks writes before they commit; an error aborts the whole statement.
pub trait WriteGuard: Send + Sync + std::fmt::Debug {
    /// Every document the statement changed, after all of them were applied.
    ///
    /// # Errors
    /// The reason to refuse the statement.
    fn check(&self, tx: &ExtTx<'_>, changes: &[Change]) -> Result<(), DbError>;

    /// `DROP COLLECTION name`, after its records were checked as removed.
    ///
    /// # Errors
    /// The reason to refuse the statement.
    fn drop_collection(&self, tx: &ExtTx<'_>, name: &str) -> Result<(), DbError>;

    /// The rules a JOIN follows, read in the statement's snapshot; `None` without rules
    /// (ADR-0050, FR-140).
    ///
    /// # Errors
    /// Unreadable rules.
    fn join_schema(&self, view: &ExtView<'_>) -> Result<Option<Box<dyn JoinSchema>>, DbError> {
        let _ = view;
        Ok(None)
    }
}

/// What an edition's rules say about the documents a JOIN compares (ADR-0050, FR-140).
pub trait JoinSchema {
    /// Whether a rule declares `path` (dotted) in `collection`.
    fn declared(&self, collection: &str, path: &str) -> bool;
    /// The strict key of `doc` over `paths` (dotted) in `collection`; `None` when a part is absent.
    fn key(&self, collection: &str, paths: &[String], doc: &Map<String, Value>) -> Option<String>;
    /// Each declared relationship between `outer` and `inner`, as `(outer path, inner path)` pairs.
    fn references(&self, outer: &str, inner: &str) -> Vec<Vec<(String, String)>>;
}
