// SPDX-License-Identifier: AGPL-3.0-only
//! The derived layer as a read-only overlay of the graph (ADR-0040, FR-107): the links that the
//! active rules imply for records whose own graph lacks them. Seen only with `WITH DERIVED`.
//!
//! shortcut: built per query, one pass over the collections with rules, so it is never stale and
//! there is nothing to drop or rebuild; materialize it in `DV_*` when a profile shows the pass.

use super::graph::{self, KvGraph};
use super::kv::{self, DV_RULES, Kv};
use super::records::{load_doc, record_ids};
use super::{DbError, autograph};
use crate::cypher::{Dir, GraphSource, NodeData, RelData};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

/// First id of a derived element, far above any stored one.
const FIRST: u64 = 1 << 62;

#[derive(Default)]
pub(crate) struct Layer {
    nodes: BTreeMap<u64, NodeData>,
    rels: BTreeMap<u64, RelData>,
    out: HashMap<u64, Vec<u64>>,
    into: HashMap<u64, Vec<u64>>,
}

/// The paths of `coll` that a rule currently treats as entities.
fn active_paths(kv: &dyn Kv, coll: &str) -> Result<Vec<String>, DbError> {
    Ok(kv
        .scan(DV_RULES, &kv::key(&[coll.as_bytes()]))?
        .into_iter()
        .filter(|(_, v)| {
            serde_json::from_slice::<Value>(v)
                .is_ok_and(|r| r["kind"] == "entity" && r["state"] == "active")
        })
        .filter_map(|(k, _)| Some(String::from_utf8_lossy(kv::split(&k).get(1)?).into_owned()))
        .collect())
}

pub(crate) fn build(kv: &dyn Kv) -> Result<Layer, DbError> {
    let g = KvGraph { kv };
    let mut layer = Layer::default();
    let mut next = FIRST;
    let mut entities: HashMap<(String, String, String), u64> = HashMap::new();
    for (name, _) in kv.scan(kv::COLLECTIONS, &[])? {
        let coll = String::from_utf8_lossy(&name).into_owned();
        let secret = super::derive_admin::quarantined(kv, &coll)?;
        let paths: Vec<(String, String)> = active_paths(kv, &coll)?
            .into_iter()
            .filter(|p| !secret.contains(p) && !crate::secrets::path_is_secret(p))
            .filter_map(|p| autograph::rel_type(&p).map(|t| (p, t)))
            .collect();
        if paths.is_empty() {
            continue;
        }
        for id in record_ids(kv, &coll)? {
            let (Some(anchor), Some(d)) = (graph::anchor_of(kv, id)?, load_doc(kv, &coll, id)?)
            else {
                continue;
            };
            let linked: HashSet<String> = g
                .rels_of(anchor, Dir::Out)
                .into_iter()
                .filter_map(|r| g.rel(r))
                .map(|r| r.rel_type)
                .collect();
            for (path, rel) in paths.iter().filter(|(_, t)| !linked.contains(t)) {
                for key in keys(&d, path) {
                    let slot = (coll.clone(), path.clone(), key.clone());
                    let to = match entities.get(&slot) {
                        Some(n) => *n,
                        None => {
                            let stored = g
                                .nodes_with_prop("Entity", "key", &json!(key))
                                .unwrap_or_default()
                                .into_iter()
                                .find(|n| {
                                    g.node(*n)
                                        .is_some_and(|n| n.props.get("path") == Some(&json!(path)))
                                });
                            let n = stored.unwrap_or_else(|| {
                                next += 1;
                                let mut props = Map::new();
                                props.insert("key".into(), json!(key));
                                props.insert("path".into(), json!(path));
                                props.insert("coll".into(), json!(coll));
                                layer.nodes.insert(
                                    next,
                                    NodeData {
                                        labels: vec!["Entity".into()],
                                        props,
                                        owner: None,
                                    },
                                );
                                next
                            });
                            entities.insert(slot, n);
                            n
                        }
                    };
                    next += 1;
                    let mut props = Map::new();
                    props.insert("_derived".into(), Value::Bool(true));
                    props.insert("field".into(), json!(path));
                    layer.rels.insert(
                        next,
                        RelData {
                            rel_type: rel.clone(),
                            from: anchor,
                            to,
                            props,
                            owner: None,
                        },
                    );
                    layer.out.entry(anchor).or_default().push(next);
                    layer.into.entry(to).or_default().push(next);
                }
            }
        }
    }
    Ok(layer)
}

/// The entity keys one document holds under `path`.
fn keys(d: &Map<String, Value>, path: &str) -> Vec<String> {
    let values: Vec<&str> = match d.get(path) {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut keys: Vec<String> = values
        .into_iter()
        .filter(|s| autograph::short_text(s))
        .map(autograph::key_of)
        .filter(|k| !k.is_empty())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// The stored graph plus the layer.
pub(crate) struct Layered<'a> {
    pub base: KvGraph<'a>,
    pub layer: &'a Layer,
}

impl GraphSource for Layered<'_> {
    fn node(&self, id: u64) -> Option<NodeData> {
        self.layer
            .nodes
            .get(&id)
            .cloned()
            .or_else(|| self.base.node(id))
    }
    fn rel(&self, id: u64) -> Option<RelData> {
        self.layer
            .rels
            .get(&id)
            .cloned()
            .or_else(|| self.base.rel(id))
    }
    fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        let mut out = self.base.nodes_with_label(label);
        out.extend(
            self.layer
                .nodes
                .iter()
                .filter(|(_, n)| n.labels.iter().any(|l| l == label))
                .map(|(i, _)| *i),
        );
        out
    }
    fn all_nodes(&self) -> Vec<u64> {
        let mut out = self.base.all_nodes();
        out.extend(self.layer.nodes.keys());
        out
    }
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64> {
        let mut out = self.base.rels_of(node, dir);
        let side = if dir == Dir::Out {
            &self.layer.out
        } else {
            &self.layer.into
        };
        out.extend(side.get(&node).into_iter().flatten());
        out
    }
    fn nodes_with_prop(&self, label: &str, k: &str, value: &Value) -> Option<Vec<u64>> {
        let mut out = self.base.nodes_with_prop(label, k, value)?;
        out.extend(
            self.layer
                .nodes
                .iter()
                .filter(|(_, n)| {
                    n.labels.iter().any(|l| l == label) && n.props.get(k) == Some(value)
                })
                .map(|(i, _)| *i),
        );
        Some(out)
    }
    fn next_ids(&self) -> (u64, u64) {
        self.base.next_ids()
    }
}
