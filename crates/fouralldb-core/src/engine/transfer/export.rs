// SPDX-License-Identifier: AGPL-3.0-only
//! EXPORT: writes the bundle (see the parent module).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{FORMAT, VERSION, free_owner, io_err, jsonl};
use crate::cypher::{Dir, GraphSource};
use crate::engine::graph::{self, KvGraph};
use crate::engine::kv::{self, ATTACHMENTS, COLLECTIONS, INDEXES, Kv, NODES, NOTES, RECORDS, RELS};
use crate::engine::records;
use crate::engine::{Ctx, DbError, Outcome};
use crate::fql::{Cond, Find, Scope};

/// Endpoint keys inside the bundle: `self`, `n<k>` (owned node), `rec:<old id>` (another
/// record's anchor) or `node:<id>` (a node listed in `graph.jsonl`).
struct Endpoints<'a> {
    anchor: Option<u64>,
    owned: &'a HashMap<u64, String>,
    external: &'a mut HashSet<u64>,
}

impl Endpoints<'_> {
    fn key(&mut self, g: &KvGraph<'_>, id: u64) -> String {
        if Some(id) == self.anchor {
            return "self".into();
        }
        if let Some(k) = self.owned.get(&id) {
            return k.clone();
        }
        anchor_key(g, id).unwrap_or_else(|| {
            self.external.insert(id);
            format!("node:{id}")
        })
    }
}

fn anchor_key(g: &KvGraph<'_>, id: u64) -> Option<String> {
    let n = g.node(id)?;
    if !n.labels.iter().any(|l| l == "Record") {
        return None;
    }
    n.props
        .get("_id")
        .and_then(Value::as_str)
        .map(|s| format!("rec:{s}"))
}

const SYSTEM_LABELS: [&str; 2] = ["Binary", "MediaType"];
const SYSTEM_TYPES: [&str; 2] = ["HAS_BINARY", "OF_TYPE"];

fn user_props(m: &Map<String, Value>) -> Map<String, Value> {
    m.iter()
        .filter(|(k, _)| !k.starts_with('_') && k.as_str() != "collection")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The records chosen by `EXPORT ... WHERE`; links to others are dropped and counted.
struct Subset {
    ids: Option<HashSet<Uuid>>,
    dropped: u64,
}

impl Subset {
    /// True when `key` is another record's anchor that the subset does not contain.
    fn leaves_out(&self, key: &str) -> bool {
        let Some(ids) = &self.ids else { return false };
        key.strip_prefix("rec:")
            .and_then(|s| Uuid::parse_str(s).ok())
            .is_some_and(|id| !ids.contains(&id))
    }
}

fn matching_ids(ctx: &Ctx<'_>, colls: &[String], cond: &Cond) -> Result<HashSet<Uuid>, DbError> {
    let mut out = HashSet::new();
    for c in colls {
        let f = Find {
            scope: Scope::One(c.to_owned()),
            kind: None,
            filter: Some(cond.clone()),
            ret: Vec::new(),
            order: Vec::new(),
            skip: None,
            limit: None,
            join: None,
        };
        out.extend(
            records::find(ctx, &f)?
                .ids
                .iter()
                .filter_map(|s| Uuid::parse_str(s).ok()),
        );
    }
    Ok(out)
}

fn all_ids(kv: &dyn Kv, colls: &[String]) -> Result<HashSet<Uuid>, DbError> {
    let mut out = HashSet::new();
    for c in colls {
        for (_, v) in kv.scan(RECORDS, &kv::key(&[c.as_bytes()]))? {
            let d: Value = serde_json::from_slice(&v).map_err(io_err)?;
            out.extend(d["_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()));
        }
    }
    Ok(out)
}

/// Writes a file and remembers its size and BLAKE3 for the manifest.
struct Files {
    root: PathBuf,
    list: Vec<Value>,
}

impl Files {
    fn write(&mut self, rel: &str, bytes: &[u8]) -> Result<(), DbError> {
        let p = self.root.join(rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(io_err)?;
        }
        std::fs::write(&p, bytes).map_err(io_err)?;
        self.add(rel, bytes.len() as u64, blake3::hash(bytes));
        Ok(())
    }

    fn add(&mut self, rel: &str, size: u64, hash: blake3::Hash) {
        self.list.push(json!({
            "path": rel,
            "size": size,
            "blake3": crate::blob::hex(hash.as_bytes()),
        }));
    }
}

/// Hashes what goes to a file, so a binary is never held whole in memory (FR-24).
struct Hashed {
    file: std::io::BufWriter<std::fs::File>,
    hash: blake3::Hasher,
    size: u64,
}

impl std::io::Write for Hashed {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(b)?;
        self.hash.update(&b[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

pub(crate) fn export(
    ctx: &Ctx<'_>,
    scope: Option<&Scope>,
    filter: Option<&Cond>,
    target: &str,
) -> Result<Outcome, DbError> {
    let dest = Path::new(target);
    let bad = || DbError::new("EXP-TARGET", &[("name", target.to_owned())]);
    if dest.exists() && std::fs::read_dir(dest).map_err(|_| bad())?.next().is_some() {
        return Err(bad());
    }
    std::fs::create_dir_all(dest).map_err(|_| bad())?;
    let kv = kv::read(&ctx.engine.db)?;
    let colls = match scope {
        Some(s) => records::resolve_scope(ctx, &kv, s)?,
        None => kv
            .scan(COLLECTIONS, &[])?
            .into_iter()
            .map(|(k, _)| String::from_utf8_lossy(&k).into_owned())
            .collect(),
    };
    let mut files = Files {
        root: dest.to_owned(),
        list: Vec::new(),
    };
    let g = KvGraph { kv: &kv };
    // WHERE: the records to export, found with the normal FIND machinery (same conditions).
    let mut subset = Subset {
        // Choosing collections is a subset too: links out of it cannot travel.
        ids: match (filter, scope) {
            (Some(c), _) => Some(matching_ids(ctx, &colls, c)?),
            (None, Some(_)) => Some(all_ids(&kv, &colls)?),
            (None, None) => None,
        },
        dropped: 0,
    };
    let mut coll_lines = Vec::new();
    let mut external: HashSet<u64> = HashSet::new();
    let mut binaries: HashSet<String> = HashSet::new();
    let mut n_records = 0u64;
    for coll in &colls {
        let c = records::collection(&kv, coll)?;
        let mut indexes = Vec::new();
        for (k, v) in kv.scan(INDEXES, &kv::key(&[coll.as_bytes()]))? {
            let parts = kv::split(&k);
            let m: Value = serde_json::from_slice(&v).map_err(io_err)?;
            indexes.push(json!({
                "name": parts.get(1).map(|b| String::from_utf8_lossy(b).into_owned()),
                "path": m["path"],
                "unique": m["unique"],
            }));
        }
        coll_lines
            .push(json!({"name": coll, "compression": c.get("compression"), "indexes": indexes}));
        let mut lines = Vec::new();
        for (_, v) in kv.scan(RECORDS, &kv::key(&[coll.as_bytes()]))? {
            let d: Map<String, Value> = serde_json::from_slice(&v).map_err(io_err)?;
            let Some(id) = d
                .get("_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if subset.ids.as_ref().is_some_and(|s| !s.contains(&id)) {
                continue;
            }
            lines.push(export_record(
                ctx,
                &kv,
                &g,
                id,
                d,
                &mut external,
                &mut binaries,
                &mut files,
                &mut subset,
            )?);
            n_records += 1;
        }
        files.write(&format!("records/{coll}.jsonl"), &jsonl(&lines))?;
    }
    files.write("collections.jsonl", &jsonl(&coll_lines))?;
    let (graph_lines, n_nodes) = export_graph(&kv, &g, &mut external, &mut subset)?;
    files.write("graph.jsonl", &jsonl(&graph_lines))?;
    let readme = format!(
        "4alldb export bundle (format {FORMAT} v{VERSION}).\n\
         Re-insert it with:  IMPORT FROM '<this directory>'\n\
         or into another database:  IN DATABASE <name> IMPORT FROM '<this directory>'\n\
         Add DRY RUN to check first. IDs are generated again; the old ID stays in META.origin.id\n\
         and id_map-<database>.jsonl lists old -> new.\n"
    );
    files.write("README.txt", readme.as_bytes())?;
    let manifest = json!({
        "format": FORMAT,
        "version": VERSION,
        "bundle": Uuid::now_v7().to_string(),
        "created": ctx.now(),
        "server": env!("CARGO_PKG_VERSION"),
        "database": ctx.engine.cfg.database,
        "model": {"name": ctx.engine.model.name(), "version": ctx.engine.model.version()},
        "counts": {"collections": colls.len(), "records": n_records, "nodes": n_nodes, "binaries": binaries.len()},
        "files": files.list,
    });
    let text = serde_json::to_vec_pretty(&manifest).map_err(io_err)?;
    std::fs::write(dest.join("manifest.json"), text).map_err(io_err)?;
    let bytes: u64 = manifest["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["size"].as_u64())
        .sum();
    let mut out = Outcome::new(ctx.verbosity);
    if subset.dropped > 0 {
        out.warn(
            "EXP-LINKS-DROPPED",
            &[("count", subset.dropped.to_string())],
        );
    }
    Ok(out
        .count("links_dropped", subset.dropped)
        .count("collections", colls.len() as u64)
        .count("records", n_records)
        .count("nodes", n_nodes)
        .count("binaries", binaries.len() as u64)
        .count("bytes", bytes)
        .summary(
            "summary.exported",
            &[
                ("count", n_records.to_string()),
                ("name", target.to_owned()),
            ],
        ))
}

#[allow(
    clippy::too_many_arguments,
    reason = "one record needs the snapshot, the graph view and three accumulators of the bundle"
)]
fn export_record(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    g: &KvGraph<'_>,
    id: Uuid,
    mut d: Map<String, Value>,
    external: &mut HashSet<u64>,
    binaries: &mut HashSet<String>,
    files: &mut Files,
    subset: &mut Subset,
) -> Result<Value, DbError> {
    // The system keys go to `meta`; what is left is the user's document (moved, not copied).
    let (created, updated, version) = (
        d.remove("_created"),
        d.remove("_updated"),
        d.remove("_version"),
    );
    // The level lives in the document's `_binary`; the attachment row only names the hash.
    let (binary_name, binary_level) = match d.remove("_binary") {
        Some(mut b) => (
            b.get_mut("name").map(Value::take),
            b.get_mut("compression").map(Value::take),
        ),
        None => (None, None),
    };
    d.retain(|k, _| !k.starts_with('_'));
    let doc = d;
    let note = kv
        .get(NOTES, &id.into_bytes())?
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let anchor = graph::anchor_of(kv, id)?;
    let (coll, generated_label) = anchor
        .and_then(|a| g.node(a))
        .map(|a| {
            let coll = a
                .props
                .get("collection")
                .and_then(Value::as_str)
                .unwrap_or("");
            let how = a.props.get("_graph").and_then(Value::as_str);
            (coll.to_owned(), matches!(how, Some("auto" | "user+auto")))
        })
        .unwrap_or_default();
    let (nodes, rels) = graph::owned(kv, id)?;
    let mut owned: HashMap<u64, String> = HashMap::new();
    let mut node_lines = Vec::new();
    for nid in nodes {
        if Some(nid) == anchor {
            continue;
        }
        let Some(n) = g.node(nid) else { continue };
        if n.labels.iter().any(|l| SYSTEM_LABELS.contains(&l.as_str())) {
            continue;
        }
        // A node only generated relations reach is regenerated by IMPORT (ADR-0041).
        let only_generated = {
            let links = [Dir::Out, Dir::In].map(|d| g.rels_of(nid, d));
            let all: Vec<_> = links.iter().flatten().filter_map(|r| g.rel(*r)).collect();
            !all.is_empty()
                && all
                    .iter()
                    .all(|r| r.props.get("_auto") == Some(&Value::Bool(true)))
        };
        if only_generated {
            continue;
        }
        let k = format!("n{}", owned.len() + 1);
        owned.insert(nid, k.clone());
        node_lines.push(json!({"key": k, "labels": n.labels, "props": n.props}));
    }
    let mut ep = Endpoints {
        anchor,
        owned: &owned,
        external,
    };
    let mut rel_lines = Vec::new();
    for rid in rels {
        let Some(r) = g.rel(rid) else { continue };
        if SYSTEM_TYPES.contains(&r.rel_type.as_str())
            || r.props.get("_auto") == Some(&Value::Bool(true))
        {
            continue;
        }
        let (from, to) = (ep.key(g, r.from), ep.key(g, r.to));
        if subset.leaves_out(&from) || subset.leaves_out(&to) {
            subset.dropped += 1;
            continue;
        }
        rel_lines.push(json!({
            "type": r.rel_type,
            "from": from,
            "to": to,
            "props": r.props,
        }));
    }
    let (labels, props) = match anchor.and_then(|a| g.node(a)) {
        Some(a) => (
            a.labels
                .into_iter()
                // The collection label of a generated graph follows a RENAME on IMPORT.
                .filter(|l| l != "Record" && !(generated_label && *l == coll))
                .collect::<Vec<_>>(),
            user_props(&a.props),
        ),
        None => (Vec::new(), Map::new()),
    };
    let binary = match kv::json_get::<Value>(kv, ATTACHMENTS, &id.into_bytes())? {
        Some(att) => {
            let hash = att["hash"].as_str().unwrap_or_default().to_owned();
            if binaries.insert(hash.clone()) {
                let (bin, list) = records::binary_chunks(kv, &hash)?
                    .ok_or_else(|| kv::storage("binary metadata missing"))?;
                let size = bin.get("size").and_then(Value::as_u64).unwrap_or(0);
                let rel = format!("binaries/{hash}");
                std::fs::create_dir_all(files.root.join("binaries")).map_err(io_err)?;
                let mut out = Hashed {
                    file: std::io::BufWriter::new(
                        std::fs::File::create(files.root.join(&rel)).map_err(io_err)?,
                    ),
                    hash: blake3::Hasher::new(),
                    size: 0,
                };
                ctx.engine
                    .blobs
                    .read_range(&list, 0, size, &mut out)
                    .map_err(io_err)?;
                std::io::Write::flush(&mut out).map_err(io_err)?;
                files.add(&rel, out.size, out.hash.finalize());
            }
            json!({
                "file": hash,
                "name": binary_name,
                "compression": binary_level,
            })
        }
        None => Value::Null,
    };
    Ok(json!({
        "ref": id.to_string(),
        "doc": doc,
        "meta": {"created": created, "updated": updated, "version": version},
        "note": note,
        "graph": {"labels": labels, "props": props, "nodes": node_lines, "rels": rel_lines},
        "binary": binary,
    }))
}

/// Free elements (`GRAPH WRITE`) plus the nodes records point to that they do not own.
fn export_graph(
    kv: &dyn Kv,
    g: &KvGraph<'_>,
    external: &mut HashSet<u64>,
    subset: &mut Subset,
) -> Result<(Vec<Value>, u64), DbError> {
    let free = Some(free_owner());
    let mut rel_lines = Vec::new();
    for (_, v) in kv.scan(RELS, &[])? {
        let r = graph::rel_from_json(&serde_json::from_slice(&v).map_err(io_err)?);
        if r.owner != free {
            continue;
        }
        let mut key = |id: u64| {
            anchor_key(g, id).unwrap_or_else(|| {
                external.insert(id);
                format!("node:{id}")
            })
        };
        let (from, to) = (key(r.from), key(r.to));
        if subset.leaves_out(&from) || subset.leaves_out(&to) {
            subset.dropped += 1;
            continue;
        }
        rel_lines.push(
            json!({"kind": "rel", "type": r.rel_type, "from": from, "to": to, "props": r.props}),
        );
    }
    for (k, v) in kv.scan(NODES, &[])? {
        let n = graph::node_from_json(&serde_json::from_slice(&v).map_err(io_err)?);
        if n.owner == free
            && let Ok(b) = <[u8; 8]>::try_from(k.as_slice())
        {
            external.insert(u64::from_be_bytes(b));
        }
    }
    let mut ids: Vec<u64> = external.iter().copied().collect();
    ids.sort_unstable();
    let mut out = Vec::new();
    for id in &ids {
        let Some(n) = g.node(*id) else { continue };
        let owner = if n.owner == free { "free" } else { "shared" };
        out.push(json!({"kind": "node", "key": format!("node:{id}"), "labels": n.labels, "props": n.props, "owner": owner}));
    }
    let n = out.len() as u64;
    out.extend(rel_lines);
    Ok((out, n))
}
