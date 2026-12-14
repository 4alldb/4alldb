// SPDX-License-Identifier: AGPL-3.0-only
//! The hook an edition uses to check document writes inside their own transaction (ADR-0026).

use serde_json::{Map, Value};
use uuid::Uuid;

use super::{DbError, ExtTx};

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
}
