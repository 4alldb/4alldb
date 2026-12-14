// SPDX-License-Identifier: AGPL-3.0-only
//! In-memory graph used by tests and as a reference implementation of [`GraphSource`].

use super::{Dir, GraphDelta, GraphSource, NodeData, RelData, Uuid};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// A simple in-memory property graph.
#[derive(Debug, Default, Clone)]
pub struct MemGraph {
    nodes: BTreeMap<u64, NodeData>,
    rels: BTreeMap<u64, RelData>,
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

impl MemGraph {
    /// Adds a node and returns its id.
    pub fn add_node(&mut self, labels: &[&str], props: Value, owner: Option<Uuid>) -> u64 {
        let id = self.next_ids().0;
        self.nodes.insert(
            id,
            NodeData {
                labels: labels.iter().map(|s| (*s).to_owned()).collect(),
                props: obj(props),
                owner,
            },
        );
        id
    }

    /// Adds the anchor node of a record.
    pub fn add_anchor(&mut self, record: Uuid, collection: &str) -> u64 {
        let props = serde_json::json!({"_id": record.to_string(), "collection": collection});
        self.add_node(&["Record"], props, Some(record))
    }

    /// Adds a relationship and returns its id.
    pub fn add_rel(
        &mut self,
        from: u64,
        to: u64,
        rel_type: &str,
        props: Value,
        owner: Option<Uuid>,
    ) -> u64 {
        let id = self.next_ids().1;
        self.rels.insert(
            id,
            RelData {
                rel_type: rel_type.to_owned(),
                from,
                to,
                props: obj(props),
                owner,
            },
        );
        id
    }

    /// Applies a delta produced by a write statement.
    pub fn apply(&mut self, d: &GraphDelta) {
        for (id, n) in d.created_nodes.iter().chain(&d.updated_nodes) {
            self.nodes.insert(*id, n.clone());
        }
        for (id, r) in d.created_rels.iter().chain(&d.updated_rels) {
            self.rels.insert(*id, r.clone());
        }
    }
}

impl GraphSource for MemGraph {
    fn node(&self, id: u64) -> Option<NodeData> {
        self.nodes.get(&id).cloned()
    }
    fn rel(&self, id: u64) -> Option<RelData> {
        self.rels.get(&id).cloned()
    }
    fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        self.nodes
            .iter()
            .filter(|(_, n)| n.labels.iter().any(|l| l == label))
            .map(|(i, _)| *i)
            .collect()
    }
    fn all_nodes(&self) -> Vec<u64> {
        self.nodes.keys().copied().collect()
    }
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64> {
        self.rels
            .iter()
            .filter(|(_, r)| match dir {
                Dir::Out => r.from == node,
                Dir::In => r.to == node,
            })
            .map(|(i, _)| *i)
            .collect()
    }
    fn next_ids(&self) -> (u64, u64) {
        (
            self.nodes.keys().next_back().map_or(1, |k| k + 1),
            self.rels.keys().next_back().map_or(1, |k| k + 1),
        )
    }
}
