// SPDX-License-Identifier: AGPL-3.0-only
//! Cypher subset (FR-16..FR-22, `docs/spec/cypher-subset.md`): parser and executor with ownership.

pub mod ast;
mod exec;
mod lexer;
pub mod mem;
mod parser;
mod validate;

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
pub use uuid::Uuid;

/// Parameters bound to `$name`.
pub type Params = BTreeMap<String, Value>;

/// Whether a statement may write (record G) or only read (`CYPHER`, `GRAPH MATCH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Graph statement of an INSERT/UPDATE.
    Write,
    /// Read-only query.
    Read,
    /// Standalone graph write (GRAPH WRITE, FR-72): no `self`, deletions allowed.
    Graph,
}

/// Stable error codes of this module.
pub mod codes {
    /// Syntax error.
    pub const SYNTAX: &str = "4QL-CYPHER-SYNTAX";
    /// Feature outside the subset.
    pub const UNSUPPORTED: &str = "4QL-CYPHER-UNSUPPORTED";
    /// Write graph statement without `self`.
    pub const NO_SELF: &str = "4QL-CYPHER-NO-SELF";
    /// Write clause in a read-only query.
    pub const READONLY: &str = "4QL-CYPHER-READONLY";
    /// Change to an element owned by another record.
    pub const OWNERSHIP: &str = "4QL-GRAPH-OWNERSHIP";
    /// Too many created elements.
    pub const LIMIT: &str = "4QL-GRAPH-LIMIT";
    /// Variable-length path without bound or above the limit.
    pub const HOPS: &str = "4QL-GRAPH-HOPS";
    /// Missing parameter value.
    pub const PARAM: &str = "4QL-PARAM-MISSING";
    /// Query ran longer than allowed.
    pub const TIMEOUT: &str = "SRV-TIMEOUT";
    /// Invalid value (type error at runtime).
    pub const VALUE: &str = "4QL-VALUE";
}

/// A Cypher error with a byte span inside the Cypher text.
#[derive(Debug, Clone, PartialEq)]
pub struct CypherError {
    /// Stable code (see [`codes`]).
    pub code: &'static str,
    /// Detail in English for logs/debug; user messages come from the i18n catalog.
    pub detail: String,
    /// Byte offset of the offending fragment.
    pub offset: usize,
    /// Byte length of the offending fragment.
    pub len: usize,
}

impl CypherError {
    pub(crate) fn new(
        code: &'static str,
        detail: impl Into<String>,
        offset: usize,
        len: usize,
    ) -> Self {
        CypherError {
            code,
            detail: detail.into(),
            offset,
            len,
        }
    }
}

/// Execution limits (FR-21, FR-22, NFR-03).
#[derive(Debug, Clone)]
pub struct Limits {
    /// Maximum nodes + relationships created by one statement (default 10 000).
    pub max_creates: usize,
    /// Maximum hops of a variable-length path (default 10).
    pub max_hops: u32,
    /// Maximum pattern-matching steps before `SRV-TIMEOUT`.
    pub max_steps: u64,
    /// Set by the client (Ctrl-C) or the query timeout: the executor stops with `SRV-TIMEOUT`.
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_creates: 10_000,
            max_hops: 10,
            max_steps: 50_000_000,
            cancel: None,
        }
    }
}

/// Stored node.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeData {
    /// Labels.
    pub labels: Vec<String>,
    /// Properties.
    pub props: Map<String, Value>,
    /// Owning record, if any.
    pub owner: Option<Uuid>,
}

/// Stored relationship.
#[derive(Debug, Clone, PartialEq)]
pub struct RelData {
    /// Relationship type.
    pub rel_type: String,
    /// Start node.
    pub from: u64,
    /// End node.
    pub to: u64,
    /// Properties.
    pub props: Map<String, Value>,
    /// Owning record, if any.
    pub owner: Option<Uuid>,
}

/// Direction for adjacency lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Outgoing.
    Out,
    /// Incoming.
    In,
}

/// Read access to the stored graph (implemented by the KV store and by [`mem::MemGraph`]).
pub trait GraphSource {
    /// Node by id.
    fn node(&self, id: u64) -> Option<NodeData>;
    /// Relationship by id.
    fn rel(&self, id: u64) -> Option<RelData>;
    /// Ids of nodes with a label.
    fn nodes_with_label(&self, label: &str) -> Vec<u64>;
    /// Ids of all nodes.
    fn all_nodes(&self) -> Vec<u64>;
    /// Relationship ids leaving (`Out`) or entering (`In`) a node.
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64>;
    /// Ids of nodes with `label` whose property `key` equals `value`, when an index can answer.
    fn nodes_with_prop(&self, label: &str, key: &str, value: &Value) -> Option<Vec<u64>> {
        let _ = (label, key, value);
        None
    }
    /// First free node id and relationship id for new elements.
    fn next_ids(&self) -> (u64, u64);
}

/// Changes produced by a write graph statement.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphDelta {
    /// New nodes (id → data).
    pub created_nodes: BTreeMap<u64, NodeData>,
    /// New relationships.
    pub created_rels: BTreeMap<u64, RelData>,
    /// Existing nodes whose labels/properties changed (full new data).
    pub updated_nodes: BTreeMap<u64, NodeData>,
    /// Existing relationships whose properties changed.
    pub updated_rels: BTreeMap<u64, RelData>,
    /// Nodes removed by the statement (FR-73 tombstones).
    pub deleted_nodes: BTreeSet<u64>,
    /// Relationships removed by the statement.
    pub deleted_rels: BTreeSet<u64>,
    /// Non-optional MATCH clauses that matched nothing for some row (finding a02).
    pub unmatched_matches: usize,
}

impl GraphDelta {
    /// Number of created nodes and relationships.
    pub fn created(&self) -> usize {
        self.created_nodes.len() + self.created_rels.len()
    }
}

/// Result of a read query.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Table {
    /// Column names.
    pub columns: Vec<String>,
    /// Rows; nodes as `{"_node": id, "labels", "properties"}`, relationships as `{"_rel": id, "type", "properties"}`.
    pub rows: Vec<Vec<Value>>,
}

/// A parsed statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub(crate) query: ast::Query,
    pub(crate) mode: Mode,
}

/// Parses Cypher text in the given mode, checking the subset and (write mode) the `self` reference.
pub fn parse(src: &str, mode: Mode) -> Result<Statement, CypherError> {
    let query = parser::parse(src)?;
    validate::validate(&query, mode, src)?;
    Ok(Statement { query, mode })
}

impl Statement {
    /// Runs a write statement for record `owner` whose anchor node is `anchor`.
    pub fn run_write(
        &self,
        g: &dyn GraphSource,
        anchor: u64,
        owner: Uuid,
        params: &Params,
        lim: &Limits,
    ) -> Result<GraphDelta, CypherError> {
        exec::run_write(self, g, anchor, owner, params, lim)
    }

    /// Runs a standalone graph write (FR-72); deletion permission is checked by the engine.
    pub fn run_graph(
        &self,
        g: &dyn GraphSource,
        params: &Params,
        lim: &Limits,
    ) -> Result<GraphDelta, CypherError> {
        exec::run_graph(self, g, params, lim)
    }

    /// Runs a read query; `self_node` binds `self` when present (GRAPH MATCH in FIND).
    pub fn run_read(
        &self,
        g: &dyn GraphSource,
        self_node: Option<u64>,
        params: &Params,
        lim: &Limits,
    ) -> Result<Table, CypherError> {
        exec::run_read(self, g, self_node, params, lim)
    }
}

#[cfg(test)]
mod tests;
