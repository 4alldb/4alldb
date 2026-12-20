// SPDX-License-Identifier: AGPL-3.0-only
//! `FIND <kind>` — read-only queries over the system tables (FR-74/FR-78).

use super::{
    Ctx, DbError, Outcome, kv,
    records::{cmp_values, decode_chunk, eq_values},
    vector,
};
use crate::blob;
use crate::doc;
use crate::fql::ast::{CmpOp, Cond, Find, FindKind, OrderKey, Projection};
use crate::id;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use uuid::Uuid;

pub(crate) fn run(ctx: &Ctx<'_>, kind: FindKind, f: &Find) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let kept = collect(&kv, kind)?;
    let mut filtered = Vec::new();
    for row in kept {
        let ok = match &f.filter {
            Some(c) => eval_cond(ctx, c, &row)?,
            None => true,
        };
        if ok {
            filtered.push(row);
        }
    }
    if !f.order.is_empty() {
        filtered.sort_by(|a, b| {
            for (k, desc) in &f.order {
                let o = match (order_value(k, a), order_value(k, b)) {
                    (Some(x), Some(y)) => cmp_values(&x, &y).unwrap_or(Ordering::Equal),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                };
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
    }
    // Rows that passed WHERE, before SKIP/LIMIT: what the summary and `matched` report.
    let matched = filtered.len() as u64;
    let skip = f
        .skip
        .as_ref()
        .map(|a| ctx.bind_u64(a))
        .transpose()?
        .unwrap_or(0) as usize;
    let limit = f
        .limit
        .as_ref()
        .map(|a| ctx.bind_u64(a))
        .transpose()?
        .map_or(usize::MAX, |l| l as usize);
    let page: Vec<_> = filtered.into_iter().skip(skip).take(limit).collect();
    if page.len() > ctx.engine.cfg.max_result_rows {
        return Err(DbError::new(
            "SRV-RESULT-LIMIT",
            &[("limit", ctx.engine.cfg.max_result_rows.to_string())],
        ));
    }
    for p in &f.ret {
        if matches!(
            p,
            Projection::Doc
                | Projection::Note
                | Projection::NotePassages
                | Projection::Graph
                | Projection::Binary(_)
        ) {
            return Err(DbError::new(
                "4QL-KIND-PROJ",
                &[(
                    "detail",
                    format!("projection not available for {}", kind.as_str()),
                )],
            ));
        }
    }
    let mut out = Outcome::new(ctx.verbosity)
        .count("matched", matched)
        .count("returned", page.len() as u64);
    out.columns = if f.ret.is_empty() {
        columns_of(&page, ctx.verbosity)
    } else {
        out_columns(&f.ret, ctx.verbosity)
    };
    for row in &page {
        out.rows.push(project(row, &f.ret, ctx.verbosity));
    }
    Ok(out.summary(
        // One plural sentence per kind: "Found 1 node" / "Found 2 nodes" (FR-51).
        &format!("summary.kind.{}", kind.as_str()),
        &[("count", matched.to_string())],
    ))
}

/// All rows of one kind as plain JSON objects (FR-78: no record_ids scan).
fn collect(kv: &dyn super::kv::Kv, kind: FindKind) -> Result<Vec<Map<String, Value>>, DbError> {
    let mut rows = Vec::new();
    match kind {
        FindKind::Collections => {
            for (k, v) in kv.scan(super::kv::COLLECTIONS, &[])? {
                let mut row = serde_json::from_slice::<Map<String, Value>>(&v).unwrap_or_default();
                row.insert("name".into(), json!(String::from_utf8_lossy(&k)));
                row.entry("records".to_owned()).or_insert_with(|| json!(0));
                rows.push(row);
            }
        }
        FindKind::Binaries => {
            for (k, v) in kv.scan(super::kv::BINARIES, &[])? {
                let mut row = serde_json::from_slice::<Map<String, Value>>(&v).unwrap_or_default();
                row.insert("hash".into(), json!(String::from_utf8_lossy(&k)));
                rows.push(row);
            }
        }
        FindKind::Indexes => {
            for (k, v) in kv.scan(super::kv::INDEXES, &[])? {
                let parts = kv::split(&k);
                if parts.len() < 2 {
                    continue;
                }
                let mut row = serde_json::from_slice::<Map<String, Value>>(&v).unwrap_or_default();
                row.insert(
                    "collection".into(),
                    json!(String::from_utf8_lossy(parts[0])),
                );
                row.insert("name".into(), json!(String::from_utf8_lossy(parts[1])));
                let prefix = kv::key(&[parts[0], parts[1]]);
                row.insert(
                    "entries".into(),
                    json!(kv.scan(super::kv::IX_ENTRIES, &prefix)?.len()),
                );
                rows.push(row);
            }
        }
        FindKind::Nodes | FindKind::Relationships => {
            let (table, kind_node) = match kind {
                FindKind::Nodes => (super::kv::NODES, true),
                _ => (super::kv::RELS, false),
            };
            for (k, v) in kv.scan(table, &[])? {
                if k.len() != 8 {
                    continue;
                }
                let Ok(k8) = <[u8; 8]>::try_from(k.as_ref()) else {
                    continue;
                };
                let idv = u64::from_be_bytes(k8);
                let mut row = serde_json::from_slice::<Map<String, Value>>(&v).unwrap_or_default();
                if !kind_node && let Some(l) = row.remove("labels") {
                    row.insert("type".into(), l);
                }
                let props = row.remove("props").unwrap_or(json!({}));
                row.insert("p".into(), props);
                row.insert("id".into(), json!(idv));
                rows.push(row);
            }
        }
        FindKind::Passages => {
            for (k, v) in kv.scan(super::kv::PASSAGES, &[])? {
                let Some(p) = vector::decode(&k, &v) else {
                    continue;
                };
                let rec = kv::split(&k)
                    .first()
                    .copied()
                    .and_then(|b| <[u8; 16]>::try_from(b).ok())
                    .map(Uuid::from_bytes)
                    .unwrap_or_else(id::new_id);
                rows.push(json_object(json!({
                    "record": rec.to_string(),
                    "pos": p.position,
                    "source": if p.source == vector::SOURCE_USER { "user" } else { "auto" },
                    "lang": if p.lang.is_empty() { Value::Null } else { json!(p.lang) },
                    "text": p.text,
                    "model": p.model,
                    "model_version": p.version,
                    "owner": rec.to_string(),
                })));
            }
        }
        FindKind::Chunks => {
            for (k, v) in kv.scan(super::kv::CHUNKS, &[])? {
                let Some((loc, refs)) = decode_chunk(&v) else {
                    continue;
                };
                rows.push(json_object(json!({
                    "hash": blob::hex(&k),
                    "size": loc.raw,
                    "stored": loc.stored,
                    "compressed": loc.compressed,
                    "refcount": refs,
                    "store": loc.store.as_str(),
                    "pack": loc.pack,
                    "offset": loc.offset,
                })));
            }
        }
    }
    Ok(rows)
}

fn json_object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn eval_cond(ctx: &Ctx<'_>, c: &Cond, row: &Map<String, Value>) -> Result<bool, DbError> {
    Ok(match c {
        Cond::Or(v) => {
            for x in v {
                if eval_cond(ctx, x, row)? {
                    return Ok(true);
                }
            }
            false
        }
        Cond::And(v) => {
            for x in v {
                if !eval_cond(ctx, x, row)? {
                    return Ok(false);
                }
            }
            true
        }
        Cond::Not(x) => !eval_cond(ctx, x, row)?,
        Cond::Cmp(p, op, a) => {
            let want = ctx.bind(a)?;
            let vals = doc::get_path(row, p);
            let hit = |v: &Value| match op {
                CmpOp::Eq => eq_values(v, &want),
                CmpOp::Ne => !eq_values(v, &want),
                CmpOp::Lt => cmp_values(v, &want) == Some(Ordering::Less),
                CmpOp::Le => {
                    matches!(cmp_values(v, &want), Some(Ordering::Less | Ordering::Equal))
                }
                CmpOp::Gt => cmp_values(v, &want) == Some(Ordering::Greater),
                CmpOp::Ge => matches!(
                    cmp_values(v, &want),
                    Some(Ordering::Greater | Ordering::Equal)
                ),
            };
            match op {
                CmpOp::Ne => vals.iter().all(|v| hit(v)),
                CmpOp::Eq if want.is_null() => vals.is_empty() || vals.iter().any(|v| hit(v)),
                _ => vals
                    .iter()
                    .any(|v| hit(v) || matches!(v, Value::Array(a) if a.iter().any(&hit))),
            }
        }
        Cond::In(p, list) => {
            let mut want = Vec::new();
            for a in list {
                want.push(ctx.bind(a)?);
            }
            doc::get_path(row, p).iter().any(|v| {
                let items: Vec<&Value> = match v {
                    Value::Array(a) => a.iter().collect(),
                    other => vec![other],
                };
                items.iter().any(|x| want.iter().any(|w| eq_values(x, w)))
            })
        }
        Cond::Contains(p, a) => {
            let want = ctx.bind(a)?;
            doc::get_path(row, p).iter().any(|v| match (v, &want) {
                (Value::Array(a), w) => a.iter().any(|x| eq_values(x, w)),
                (Value::String(s), Value::String(w)) => s.contains(w.as_str()),
                _ => false,
            })
        }
        Cond::Exists(p) => !doc::get_path(row, p).is_empty(),
        Cond::Near { .. } | Cond::GraphMatch { .. } | Cond::IdEq(_) | Cond::Joined { .. } => {
            return Err(DbError::new(
                "4QL-KIND-COND",
                &[(
                    "detail",
                    "NEAR, GRAPH MATCH and ID apply to records only".to_owned(),
                )],
            ));
        }
    })
}

fn order_value(k: &OrderKey, row: &Map<String, Value>) -> Option<Value> {
    match k {
        OrderKey::Score => None,
        OrderKey::Id => row.get("id").cloned(),
        OrderKey::Path(p) => doc::get_path(row, p).into_iter().next().cloned(),
    }
}

fn out_columns(ret: &[Projection], v: crate::engine::Verbosity) -> Vec<String> {
    if v == crate::engine::Verbosity::Quiet {
        return vec!["id".into()];
    }
    ret.iter()
        .map(|p| match p {
            Projection::Path(path) => path.as_string(),
            Projection::Id => "id".into(),
            Projection::Owner => "owner".into(),
            Projection::Score => "score".into(),
            Projection::Collection => "collection".into(),
            _ => String::new(),
        })
        .collect()
}

/// Columns of a kind query without `RETURN`: the row keys themselves, `id` first, so the
/// table can project every value instead of a literal `*` that matches no key.
fn columns_of(page: &[Map<String, Value>], v: crate::engine::Verbosity) -> Vec<String> {
    if v == crate::engine::Verbosity::Quiet {
        return vec!["id".into()];
    }
    let mut cols: Vec<String> = Vec::new();
    for row in page {
        for k in row.keys() {
            if !cols.iter().any(|c| c == k) {
                cols.push(k.clone());
            }
        }
    }
    if let Some(i) = cols.iter().position(|c| c == "id") {
        let id = cols.remove(i);
        cols.insert(0, id);
    }
    cols
}

fn project(
    row: &Map<String, Value>,
    ret: &[Projection],
    v: crate::engine::Verbosity,
) -> Map<String, Value> {
    let mut r = Map::new();
    if v == crate::engine::Verbosity::Quiet {
        r.insert("id".into(), row.get("id").cloned().unwrap_or(Value::Null));
        return r;
    }
    if ret.is_empty() {
        return row.clone();
    }
    for p in ret {
        let name = match p {
            Projection::Path(path) => path.as_string(),
            Projection::Id => "id".into(),
            Projection::Owner => "owner".into(),
            Projection::Score => "score".into(),
            Projection::Collection => "collection".into(),
            _ => continue,
        };
        let value = match p {
            Projection::Path(path) => doc::get_path(row, path)
                .into_iter()
                .next()
                .cloned()
                .unwrap_or(Value::Null),
            Projection::Id => row.get("id").cloned().unwrap_or(Value::Null),
            Projection::Owner => row.get("owner").cloned().unwrap_or(Value::Null),
            Projection::Score => Value::Null,
            Projection::Collection => row.get("collection").cloned().unwrap_or(Value::Null),
            _ => continue,
        };
        r.insert(name, value);
    }
    r
}
