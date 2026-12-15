// SPDX-License-Identifier: AGPL-3.0-only
//! Graph storage: adjacency lists, label and property indexes, ownership (FR-16..FR-20).
use super::DbError;
use super::kv::{
    self, ADJ_IN, ADJ_OUT, ANCHOR, Kv, LABEL_IX, META, NODES, OWNED, PROP_IX, RELS, key, split,
};
use crate::cypher::{Dir, GraphDelta, GraphSource, NodeData, RelData, Uuid};
use serde_json::{Map, Value, json};

crate::flag::flag_enum! {
    /// Whether an index entry is written or removed.
    enum IndexOp { /** Remove the entries. */ Remove, /** Write the entries. */ Insert }
}
crate::flag::flag_enum! {
    /// Whether the record's anchor node survives `remove_owned`.
    pub(crate) enum AnchorMode { /** The anchor goes too. */ Remove, /** The anchor stays. */ Keep }
}
crate::flag::flag_enum! {
    /// `FORCE` on a graph write: override ownership guards (admin only).
    pub(crate) enum Force { /** Guards apply. */ No, /** Guards overridden. */ Yes }
}
const KIND_NODE: u8 = 0;
const KIND_REL: u8 = 1;
fn id_key(id: u64) -> [u8; 8] {
    id.to_be_bytes()
}
fn node_to_json(n: &NodeData) -> Value {
    json!({"labels": n.labels, "props": n.props, "owner": n.owner.map(|o| o.to_string())})
}
fn rel_to_json(r: &RelData) -> Value {
    json!({"type": r.rel_type, "from": r.from, "to": r.to, "props": r.props, "owner": r.owner.map(|o| o.to_string())})
}
fn owner_of(v: &Value) -> Option<Uuid> {
    v.get("owner")
        .and_then(Value::as_str)
        .and_then(crate::id::parse_owner)
}
fn props_of(v: &Value) -> Map<String, Value> {
    v.get("props")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}
pub(crate) fn node_from_json(v: &Value) -> NodeData {
    NodeData {
        labels: v
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        props: props_of(v),
        owner: owner_of(v),
    }
}
pub(crate) fn rel_from_json(v: &Value) -> RelData {
    RelData {
        rel_type: v
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        from: v.get("from").and_then(Value::as_u64).unwrap_or_default(),
        to: v.get("to").and_then(Value::as_u64).unwrap_or_default(),
        props: props_of(v),
        owner: owner_of(v),
    }
}
/// [`GraphSource`] over any transaction.
pub(crate) struct KvGraph<'a> {
    pub kv: &'a dyn Kv,
}
impl GraphSource for KvGraph<'_> {
    fn node(&self, id: u64) -> Option<NodeData> {
        kv::json_get::<Value>(self.kv, NODES, &id_key(id))
            .ok()
            .flatten()
            .map(|v| node_from_json(&v))
    }
    fn rel(&self, id: u64) -> Option<RelData> {
        kv::json_get::<Value>(self.kv, RELS, &id_key(id))
            .ok()
            .flatten()
            .map(|v| rel_from_json(&v))
    }
    fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        self.kv
            .scan(LABEL_IX, &key(&[label.as_bytes()]))
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, _)| tail_id(k))
            .collect()
    }
    fn all_nodes(&self) -> Vec<u64> {
        self.kv
            .scan(NODES, &[])
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, _)| k.as_slice().try_into().ok().map(u64::from_be_bytes))
            .collect()
    }
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64> {
        let t = if dir == Dir::Out { ADJ_OUT } else { ADJ_IN };
        self.kv
            .scan(t, &key(&[&id_key(node)]))
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, _)| tail_id(k))
            .collect()
    }
    fn nodes_with_prop(&self, label: &str, k: &str, value: &Value) -> Option<Vec<u64>> {
        let enc = prop_value(value)?;
        Some(
            self.kv
                .scan(PROP_IX, &key(&[label.as_bytes(), k.as_bytes(), &enc]))
                .ok()?
                .iter()
                .filter_map(|(k, _)| tail_id(k))
                .collect(),
        )
    }
    fn next_ids(&self) -> (u64, u64) {
        let get = |k: &str| {
            self.kv
                .get(META, k.as_bytes())
                .ok()
                .flatten()
                .and_then(|b| b.as_slice().try_into().ok())
                .map_or(1, u64::from_be_bytes)
        };
        (get("next_node_id"), get("next_rel_id"))
    }
}
fn tail_id(k: &[u8]) -> Option<u64> {
    split(k)
        .last()
        .and_then(|b| (*b).try_into().ok())
        .map(u64::from_be_bytes)
}
/// Canonical bytes of an indexable scalar property value.
fn prop_value(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Array(_) | Value::Object(_) | Value::Null => None,
        Value::Number(n)
            if n.as_f64()
                .is_some_and(|f| f.fract() == 0.0 && f.abs() < 9e15) =>
        {
            Some(format!("{}", n.as_f64()? as i64).into_bytes())
        }
        other => {
            let s = serde_json::to_vec(other).ok()?;
            (s.len() <= 1024).then_some(s)
        }
    }
}
fn index_node(
    tx: &redb::WriteTransaction,
    id: u64,
    n: &NodeData,
    op: IndexOp,
) -> Result<(), DbError> {
    let idk = id_key(id);
    for l in &n.labels {
        let k = key(&[l.as_bytes(), &idk]);
        if op.is_on() {
            kv::put(tx, LABEL_IX, &k, &[])?
        } else {
            kv::del(tx, LABEL_IX, &k)?
        }
        for (pk, pv) in &n.props {
            if let Some(enc) = prop_value(pv) {
                let k = key(&[l.as_bytes(), pk.as_bytes(), &enc, &idk]);
                if op.is_on() {
                    kv::put(tx, PROP_IX, &k, &[])?
                } else {
                    kv::del(tx, PROP_IX, &k)?
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn put_node(tx: &redb::WriteTransaction, id: u64, n: &NodeData) -> Result<(), DbError> {
    let old = KvGraph { kv: tx }.node(id);
    if let Some(o) = &old {
        index_node(tx, id, o, IndexOp::Remove)?;
        if let Some(prev) = o.owner {
            kv::del(
                tx,
                OWNED,
                &key(&[&prev.into_bytes(), &[KIND_NODE], &id_key(id)]),
            )?;
        }
    }
    kv::json_put(tx, NODES, &id_key(id), &node_to_json(n))?;
    index_node(tx, id, n, IndexOp::Insert)?;
    if let Some(o) = n.owner {
        kv::put(
            tx,
            OWNED,
            &key(&[&o.into_bytes(), &[KIND_NODE], &id_key(id)]),
            &[],
        )?;
    }
    bump(tx, "next_node_id", id + 1)
}
pub(crate) fn put_rel(tx: &redb::WriteTransaction, id: u64, r: &RelData) -> Result<(), DbError> {
    if let Some(old) = (KvGraph { kv: tx }).rel(id)
        && let Some(prev) = old.owner
    {
        kv::del(
            tx,
            OWNED,
            &key(&[&prev.into_bytes(), &[KIND_REL], &id_key(id)]),
        )?;
    }
    kv::json_put(tx, RELS, &id_key(id), &rel_to_json(r))?;
    kv::put(tx, ADJ_OUT, &key(&[&id_key(r.from), &id_key(id)]), &[])?;
    kv::put(tx, ADJ_IN, &key(&[&id_key(r.to), &id_key(id)]), &[])?;
    if let Some(o) = r.owner {
        kv::put(
            tx,
            OWNED,
            &key(&[&o.into_bytes(), &[KIND_REL], &id_key(id)]),
            &[],
        )?;
    }
    bump(tx, "next_rel_id", id + 1)
}
fn bump(tx: &redb::WriteTransaction, name: &str, at_least: u64) -> Result<(), DbError> {
    let cur = tx
        .get(META, name.as_bytes())?
        .and_then(|b| b.as_slice().try_into().ok())
        .map_or(1, u64::from_be_bytes);
    if at_least > cur {
        kv::put(tx, META, name.as_bytes(), &at_least.to_be_bytes())?;
    }
    Ok(())
}
pub(crate) fn delete_rel(tx: &redb::WriteTransaction, id: u64) -> Result<(), DbError> {
    let Some(r) = (KvGraph { kv: tx }).rel(id) else {
        return Ok(());
    };
    kv::del(tx, RELS, &id_key(id))?;
    kv::del(tx, ADJ_OUT, &key(&[&id_key(r.from), &id_key(id)]))?;
    kv::del(tx, ADJ_IN, &key(&[&id_key(r.to), &id_key(id)]))?;
    if let Some(o) = r.owner {
        kv::del(
            tx,
            OWNED,
            &key(&[&o.into_bytes(), &[KIND_REL], &id_key(id)]),
        )?;
    }
    Ok(())
}
pub(crate) fn delete_node(tx: &redb::WriteTransaction, id: u64) -> Result<(), DbError> {
    let g = KvGraph { kv: tx };
    let Some(n) = g.node(id) else { return Ok(()) };
    for rid in g
        .rels_of(id, Dir::Out)
        .into_iter()
        .chain(g.rels_of(id, Dir::In))
    {
        delete_rel(tx, rid)?;
    }
    index_node(tx, id, &n, IndexOp::Remove)?;
    if let Some(o) = n.owner {
        kv::del(
            tx,
            OWNED,
            &key(&[&o.into_bytes(), &[KIND_NODE], &id_key(id)]),
        )?;
    }
    kv::del(tx, NODES, &id_key(id))
}
/// Writes a delta produced by a graph statement.
pub(crate) fn apply(tx: &redb::WriteTransaction, d: &GraphDelta) -> Result<(), DbError> {
    for (id, n) in d.created_nodes.iter().chain(&d.updated_nodes) {
        put_node(tx, *id, n)?;
    }
    for (id, r) in d.created_rels.iter().chain(&d.updated_rels) {
        put_rel(tx, *id, r)?;
    }
    Ok(())
}
/// Elements owned by a record.
pub(crate) fn owned(kv: &dyn Kv, rec: Uuid) -> Result<(Vec<u64>, Vec<u64>), DbError> {
    let (mut nodes, mut rels) = (Vec::new(), Vec::new());
    for (k, _) in kv.scan(OWNED, &key(&[&rec.into_bytes()]))? {
        let parts = split(&k);
        let Some(id) = parts
            .get(2)
            .and_then(|b| (*b).try_into().ok())
            .map(u64::from_be_bytes)
        else {
            continue;
        };
        match parts.get(1).and_then(|b| b.first()) {
            Some(&KIND_NODE) => nodes.push(id),
            Some(&KIND_REL) => rels.push(id),
            _ => {}
        }
    }
    Ok((nodes, rels))
}
pub(crate) fn anchor_of(kv: &dyn Kv, rec: Uuid) -> Result<Option<u64>, DbError> {
    Ok(kv
        .get(ANCHOR, &rec.into_bytes())?
        .and_then(|b| b.as_slice().try_into().ok())
        .map(u64::from_be_bytes))
}
/// Creates the anchor node of a new record (FR-17); returns its id.
pub(crate) fn create_anchor(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    collection: &str,
) -> Result<u64, DbError> {
    let id = KvGraph { kv: tx }.next_ids().0;
    let mut props = Map::new();
    props.insert("_id".into(), Value::String(rec.to_string()));
    props.insert("collection".into(), Value::String(collection.to_owned()));
    put_node(
        tx,
        id,
        &NodeData {
            labels: vec!["Record".into()],
            props,
            owner: Some(rec),
        },
    )?;
    kv::put(tx, ANCHOR, &rec.into_bytes(), &id.to_be_bytes())?;
    Ok(id)
}
/// Relationships owned by someone else that touch the record's anchor; deleting the record
/// removes them (`GRF-DANGLING`).
pub(crate) fn foreign_links(kv: &dyn Kv, rec: Uuid) -> Result<usize, DbError> {
    let Some(anchor) = anchor_of(kv, rec)? else {
        return Ok(0);
    };
    let g = KvGraph { kv };
    Ok(g.rels_of(anchor, Dir::Out)
        .into_iter()
        .chain(g.rels_of(anchor, Dir::In))
        .filter(|r| g.rel(*r).is_some_and(|r| r.owner != Some(rec)))
        .count())
}
/// Removes the record's owned graph. `keep_anchor` keeps the anchor and its system relationship
/// types (`HAS_BINARY`) — used by UPDATE GRAPH. Returns how many owned nodes were kept because other
/// records still use them (`GRAPH-ORPHAN-KEPT`).
pub(crate) fn remove_owned(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    anchor_mode: AnchorMode,
) -> Result<usize, DbError> {
    let keep_anchor = anchor_mode.is_on();
    let anchor = anchor_of(tx, rec)?;
    let (nodes, rels) = owned(tx, rec)?;
    let g = KvGraph { kv: tx };
    let mut touched = Vec::new();
    for rid in rels {
        let Some(r) = g.rel(rid) else { continue };
        if keep_anchor && r.rel_type == "HAS_BINARY" {
            continue;
        }
        touched.extend([r.from, r.to]);
        delete_rel(tx, rid)?;
    }
    if !keep_anchor && let Some(a) = anchor {
        let g = KvGraph { kv: tx };
        for rid in g
            .rels_of(a, Dir::Out)
            .into_iter()
            .chain(g.rels_of(a, Dir::In))
        {
            if let Some(r) = g.rel(rid) {
                touched.extend([r.from, r.to]);
            }
        }
        delete_node(tx, a)?;
        kv::del(tx, ANCHOR, &rec.into_bytes())?;
    }
    let mut kept = 0;
    for nid in nodes {
        if Some(nid) == anchor {
            continue;
        }
        let g = KvGraph { kv: tx };
        let still_used =
            !g.rels_of(nid, Dir::Out).is_empty() || !g.rels_of(nid, Dir::In).is_empty();
        if still_used {
            if let Some(mut n) = g.node(nid) {
                n.owner = None;
                put_node(tx, nid, &n)?;
            }
            kept += 1;
        } else {
            delete_node(tx, nid)?;
        }
    }
    if keep_anchor
        && let Some(a) = anchor
        && let Some(mut n) = (KvGraph { kv: tx }).node(a)
    {
        n.labels.retain(|l| l == "Record");
        n.props
            .retain(|k, _| k.starts_with('_') || k == "collection");
        put_node(tx, a, &n)?;
    }
    collect_garbage(tx, touched)?;
    Ok(kept)
}
/// Deletes nodes that no record owns and no relationship uses any more (orphans left by earlier
/// deletes, shared nodes whose last user is gone). Anchors are never collected here.
pub(crate) fn collect_garbage(
    tx: &redb::WriteTransaction,
    candidates: Vec<u64>,
) -> Result<(), DbError> {
    let mut queue = candidates;
    while let Some(id) = queue.pop() {
        let g = KvGraph { kv: tx };
        let Some(n) = g.node(id) else { continue };
        if n.owner.is_some() || n.labels.iter().any(|l| l == "Record") {
            continue;
        }
        let rels: Vec<u64> = g
            .rels_of(id, Dir::Out)
            .into_iter()
            .chain(g.rels_of(id, Dir::In))
            .collect();
        // A node whose only relationships are system OF_TYPE links (Binary -> MediaType) and that
        // nothing else points to is garbage too.
        let only_type_links = rels.iter().all(|r| {
            g.rel(*r)
                .is_some_and(|r| r.rel_type == "OF_TYPE" && r.from == id)
        });
        if rels.is_empty() || (only_type_links && n.labels.iter().any(|l| l == "Binary")) {
            for r in &rels {
                if let Some(r) = g.rel(*r) {
                    queue.push(r.to);
                }
            }
            delete_node(tx, id)?;
        }
    }
    Ok(())
}
/// Owned graph of a record for `full` output.
pub(crate) fn describe_owned(kv: &dyn Kv, rec: Uuid) -> Result<Value, DbError> {
    let (nodes, rels) = owned(kv, rec)?;
    let g = KvGraph { kv };
    let anchor = anchor_of(kv, rec)?;
    let nodes: Vec<Value> = nodes
        .iter()
        .filter_map(|id| {
            g.node(*id).map(|mut n| {
                // The row already carries the record ID (ADR-0030).
                if anchor == Some(*id) {
                    n.props.shift_remove("_id");
                }
                json!({"id": id, "labels": n.labels, "properties": n.props})
            })
        })
        .collect();
    let rels: Vec<Value> = rels
        .iter()
        .filter_map(|id| g.rel(*id).map(|r| json!({"id": id, "type": r.rel_type, "from": r.from, "to": r.to, "properties": r.props})))
        .collect();
    Ok(json!({"nodes": nodes, "relationships": rels}))
}
/// Guards (FR-72/INV-16) + apply of a GRAPH WRITE delta; returns affected elements.
/// Anchors and reserved labels/types are never targets, even with FORCE;
/// owned/legacy elements require FORCE (admin is enforced by `required_role`).
pub(crate) fn check_graph_write_guards(
    tx: &redb::WriteTransaction,
    d: &GraphDelta,
    force: Force,
) -> Result<(), DbError> {
    let g = KvGraph { kv: tx };
    let nil = Uuid::nil();
    let owned_err = |what: &str, id: u64| {
        DbError::new(
            "4QL-GRAPH-OWNERSHIP",
            &[(
                "detail",
                format!("{what} {id} is owned by another record or legacy; FORCE + admin required"),
            )],
        )
    };
    let node_guard = |id: u64, n: &NodeData| -> Result<(), DbError> {
        if n.labels
            .iter()
            .any(|l| l == "Record" || l == "Binary" || l == "MediaType")
        {
            return Err(DbError::new(
                "GRF-FORBIDDEN",
                &[(
                    "detail",
                    format!("node {id} is an anchor or has a reserved label"),
                )],
            ));
        }
        match n.owner {
            Some(o) if o != nil && !force.is_on() => return Err(owned_err("node", id)),
            None if !force.is_on() => return Err(owned_err("node", id)),
            _ => {}
        }
        Ok(())
    };
    for id in &d.deleted_nodes {
        if let Some(n) = g.node(*id) {
            node_guard(*id, &n)?;
        }
    }
    for (id, n) in &d.updated_nodes {
        node_guard(*id, n)?;
    }
    let rel_guard = |id: u64, r: &RelData| -> Result<(), DbError> {
        // Generated relations (ADR-0041) are rewritten by the engine, never by a graph write.
        let generated = r.props.get("_auto") == Some(&Value::Bool(true));
        if generated
            || [
                "HAS_BINARY",
                "OF_TYPE",
                "REFERS_TO",
                "LINKS_TO",
                "IN_LANGUAGE",
            ]
            .contains(&r.rel_type.as_str())
        {
            return Err(DbError::new(
                "GRF-FORBIDDEN",
                &[(
                    "detail",
                    format!("relationship type {} is reserved", r.rel_type),
                )],
            ));
        }
        match r.owner {
            Some(o) if o != nil && !force.is_on() => return Err(owned_err("relationship", id)),
            None if !force.is_on() => return Err(owned_err("relationship", id)),
            _ => {}
        }
        Ok(())
    };
    for id in &d.deleted_rels {
        if let Some(r) = g.rel(*id) {
            rel_guard(*id, &r)?;
        }
    }
    for (id, r) in &d.updated_rels {
        rel_guard(*id, r)?;
    }
    Ok(())
}
pub(crate) fn apply_graph_write(
    tx: &redb::WriteTransaction,
    d: &GraphDelta,
    force: Force,
) -> Result<usize, DbError> {
    check_graph_write_guards(tx, d, force)?;
    apply(tx, d)?;
    for id in &d.deleted_nodes {
        delete_node(tx, *id)?;
    }
    for id in &d.deleted_rels {
        delete_rel(tx, *id)?;
    }
    Ok(d.created_nodes.len()
        + d.created_rels.len()
        + d.updated_nodes.len()
        + d.updated_rels.len()
        + d.deleted_nodes.len()
        + d.deleted_rels.len())
}
