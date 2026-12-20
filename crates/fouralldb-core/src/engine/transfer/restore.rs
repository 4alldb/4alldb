// SPDX-License-Identifier: AGPL-3.0-only
//! Restore primitives: records found by the ID they had where they came from, and graph elements
//! re-created from JSON once per `dump`. The same Cypher builder as IMPORT: values are parameters.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use uuid::Uuid;

use super::cypher::{LinkMode, graph_text};
use super::import::{no_unmatched, put_free_rel};
use super::{free_owner, string_list};
use crate::cypher::{GraphSource, NodeData};
use crate::engine::graph::{self, KvGraph};
use crate::engine::kv::{self, Kv, META, RECORD_COLL};
use crate::engine::records;
use crate::engine::{Ctx, DbError, Engine, Params};
use crate::fql::{Arg, RequireMatch, Scope, Target, Text, UpdateAction, Verbosity};

/// The graph names an element the database does not hold.
fn missing() -> DbError {
    DbError::new("IMP-GRAPH", &[])
}

impl Engine {
    /// Collection and ID of the record inserted with `_origin.id = old`, while it exists.
    ///
    /// # Errors
    /// Storage.
    pub fn record_by_origin(&self, old: &str) -> Result<Option<(String, Uuid)>, DbError> {
        let kv = kv::read(&self.db)?;
        let Some(id) = kv::json_get::<String>(&kv, META, format!("origin:{old}").as_bytes())?
            .and_then(|s| Uuid::parse_str(&s).ok())
        else {
            return Ok(None);
        };
        Ok(kv
            .get(RECORD_COLL, &id.into_bytes())?
            .map(|c| (String::from_utf8_lossy(&c).into_owned(), id)))
    }

    fn restored(&self, key: &str) -> Result<Option<Value>, DbError> {
        let kv = kv::read(&self.db)?;
        kv::json_get(&kv, META, key.as_bytes())
    }

    /// Writes each `(mark, item)` not yet marked, all in one transaction with its mark, then
    /// waits for one fsync.
    fn once<T>(
        &self,
        items: impl IntoIterator<Item = (String, T)>,
        mut write: impl FnMut(&redb::WriteTransaction, T) -> Result<Value, DbError>,
    ) -> Result<(), DbError> {
        let guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let tx = kv::begin_write(&self.db)?;
        for (key, item) in items {
            if tx.get(META, key.as_bytes())?.is_some() {
                continue;
            }
            let mark = write(&tx, item)?;
            kv::json_put(&tx, META, key.as_bytes(), &mark)?;
        }
        self.commit_deferred(tx)?;
        drop(guard);
        self.barrier()
    }

    /// Creates the free or shared nodes of `dump`, each `{key, labels, props, free}`.
    ///
    /// # Errors
    /// Storage.
    pub fn restore_nodes(&self, dump: &str, nodes: &[Value]) -> Result<(), DbError> {
        let items = nodes.iter().map(|n| {
            let key = n["key"].as_str().unwrap_or_default();
            (format!("restore:{dump}:{key}"), n)
        });
        self.once(items, |tx, n| {
            let id = KvGraph { kv: tx }.next_ids().0;
            let node = NodeData {
                labels: string_list(&n["labels"]),
                props: n["props"].as_object().cloned().unwrap_or_default(),
                owner: (n["free"] == json!(true)).then(free_owner),
            };
            graph::put_node(tx, id, &node)?;
            Ok(json!(id))
        })
    }

    /// Node id of the anchor or restored node named `key` (`rec:<old>` or `node:<k>`).
    fn endpoint(&self, dump: &str, key: &str) -> Result<u64, DbError> {
        if let Some(old) = key.strip_prefix("rec:") {
            let (_, id) = self.record_by_origin(old)?.ok_or_else(missing)?;
            return graph::anchor_of(&kv::read(&self.db)?, id)?.ok_or_else(missing);
        }
        self.restored(&format!("restore:{dump}:{key}"))?
            .and_then(|v| v.as_u64())
            .ok_or_else(missing)
    }

    /// Creates the free relationships of `dump`, each `{n, type, from, to, props}`.
    ///
    /// # Errors
    /// `IMP-GRAPH` when an end does not exist; storage.
    pub fn restore_relationships(&self, dump: &str, rels: &[Value]) -> Result<(), DbError> {
        let mut items = Vec::with_capacity(rels.len());
        for rel in rels {
            let end = |k: &str| self.endpoint(dump, rel[k].as_str().unwrap_or_default());
            let key = format!("restore:{dump}:rel:{}", rel["n"]);
            items.push((key, (rel, end("from")?, end("to")?)));
        }
        self.once(items, |tx, (rel, from, to)| {
            put_free_rel(tx, rel, from, to)?;
            Ok(json!(true))
        })
    }

    /// Replaces the graph of each record, `{record: <former id>, graph}` (bundle shape).
    ///
    /// # Errors
    /// `IMP-GRAPH` when a record or a target does not exist; storage.
    pub fn restore_graphs(&self, dump: &str, records: &[Value]) -> Result<(), DbError> {
        let mut done = Vec::with_capacity(records.len());
        for r in records {
            let old = r["record"].as_str().ok_or_else(missing)?;
            let key = format!("restore:{dump}:graph:{old}");
            if self.restored(&key)?.is_none() {
                self.restore_graph(dump, old, &r["graph"])?;
                done.push((key, ()));
            }
        }
        self.once(done, |_, ()| Ok(json!(true)))
    }

    fn restore_graph(&self, dump: &str, old: &str, graph: &Value) -> Result<(), DbError> {
        let (coll, id) = self.record_by_origin(old)?.ok_or_else(missing)?;
        let mut known = HashMap::new();
        let mut nodes = BTreeMap::new();
        for l in graph["rels"].as_array().into_iter().flatten() {
            for k in [&l["from"], &l["to"]] {
                let k = k.as_str().unwrap_or_default();
                if let Some(target) = k.strip_prefix("rec:") {
                    let found = self.record_by_origin(target)?.ok_or_else(missing)?;
                    known.insert(target.to_owned(), found);
                } else if k.starts_with("node:") {
                    nodes.insert(k.to_owned(), self.endpoint(dump, k)?);
                }
            }
        }
        let record = json!({ "graph": graph });
        let (text, params): (String, Params) =
            graph_text(&record, "", &known, &nodes, LinkMode::All);
        let ctx = Ctx {
            engine: self,
            params: &params,
            verbosity: Verbosity::Quiet,
            cancel: None,
        };
        let o = records::update(
            &ctx,
            &Scope::One(coll),
            &Target::Id(Arg::Lit(json!(id.to_string()))),
            None,
            None,
            None,
            &[UpdateAction::Graph(
                Text {
                    arg: Arg::Lit(json!(text)),
                    offset: 0,
                },
                RequireMatch::No,
                false,
            )],
            None,
            None,
        )?;
        no_unmatched(&o)
    }
}
