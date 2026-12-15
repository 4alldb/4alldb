// SPDX-License-Identifier: AGPL-3.0-only
//! IMPORT: re-inserts a bundle with new IDs (see the parent module).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::cypher::{LinkMode, graph_text};
use super::{FORMAT, VERSION, free_owner, io_err, jsonl, string_list};
use crate::cypher::{GraphSource, NodeData, RelData};
use crate::engine::graph::{self, KvGraph};
use crate::engine::kv::{self, COLLECTIONS, Kv, META, RECORDS};
use crate::engine::records;
use crate::engine::{BinaryIo, Ctx, DbError, DownloadMeta, Outcome};
use crate::fql::{Arg, BinarySpec, RecordParts, Scope, Stmt, Target, Text, UpdateAction};

/// Records per insert transaction (one fsync each).
const BATCH: usize = 100;

crate::flag::flag_enum! {
    /// Whether IMPORT only reports what it would do.
    pub(crate) enum DryRun {
        /// Import for real.
        No,
        /// Report only.
        Yes,
    }
}

/// Reads `binaries/<hash>` of the bundle as the BINARY STREAM source.
struct BundleIo {
    dir: PathBuf,
    /// Bundle file of each BINARY STREAM of the current statement, in statement order; the
    /// statement itself names the original file, which drives detection and `_binary.name`.
    files: Vec<String>,
}

impl BinaryIo for BundleIo {
    fn upload(
        &mut self,
        index: usize,
        _source: &str,
    ) -> Result<Box<dyn std::io::Read + Send + '_>, DbError> {
        let file = self.files.get(index).cloned().unwrap_or_default();
        let f = std::fs::File::open(self.dir.join("binaries").join(&file))
            .map_err(|_| DbError::new("IMP-CHECKSUM", &[("name", format!("binaries/{file}"))]))?;
        Ok(Box::new(std::io::BufReader::new(f)))
    }
    fn download(&mut self, _meta: &DownloadMeta) -> Result<Box<dyn Write + '_>, DbError> {
        Err(DbError::new("BIN-NONE", &[("id", String::new())]))
    }
}

struct Bundle {
    dir: PathBuf,
    manifest: Value,
    collections: Vec<Value>,
    graph: Vec<Value>,
    /// Collection (as exported) → record lines.
    records: Vec<(String, Vec<Value>)>,
}

fn read_bundle(source: &str) -> Result<Bundle, DbError> {
    let dir = PathBuf::from(source);
    let bad = |code: &str, name: &str| DbError::new(code, &[("name", name.to_owned())]);
    let manifest: Value = std::fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| bad("IMP-MANIFEST", source))?;
    if manifest["format"] != json!(FORMAT) || manifest["version"].as_u64() != Some(VERSION) {
        return Err(DbError::new(
            "IMP-FORMAT",
            &[("version", manifest["version"].to_string())],
        ));
    }
    let mut lines: HashMap<String, Vec<Value>> = HashMap::new();
    for f in manifest["files"].as_array().into_iter().flatten() {
        let path = f["path"].as_str().unwrap_or_default();
        // Paths come from the bundle: never leave its directory.
        if path.split('/').any(|p| p == ".." || p.is_empty()) || path.starts_with('/') {
            return Err(bad("IMP-MANIFEST", path));
        }
        // Only the line files are held in memory; a binary is hashed as it is read (FR-24).
        let mut bytes = Vec::new();
        let mut hasher = blake3::Hasher::new();
        let mut file =
            std::fs::File::open(dir.join(path)).map_err(|_| bad("IMP-CHECKSUM", path))?;
        if path.ends_with(".jsonl") {
            file.read_to_end(&mut bytes).map_err(io_err)?;
            hasher.update(&bytes);
        } else {
            std::io::copy(&mut file, &mut hasher).map_err(io_err)?;
        }
        if crate::blob::hex(hasher.finalize().as_bytes())
            != f["blake3"].as_str().unwrap_or_default()
        {
            return Err(bad("IMP-CHECKSUM", path));
        }
        if path.ends_with(".jsonl") {
            let mut v = Vec::new();
            for l in bytes.lines() {
                let l = l.map_err(io_err)?;
                if !l.trim().is_empty() {
                    v.push(serde_json::from_str(&l).map_err(|_| bad("IMP-MANIFEST", path))?);
                }
            }
            lines.insert(path.to_owned(), v);
        }
    }
    let collections = lines.remove("collections.jsonl").unwrap_or_default();
    let graph = lines.remove("graph.jsonl").unwrap_or_default();
    let mut records = Vec::new();
    for c in &collections {
        let name = c["name"].as_str().unwrap_or_default().to_owned();
        let recs = lines
            .remove(&format!("records/{name}.jsonl"))
            .unwrap_or_default();
        records.push((name, recs));
    }
    Ok(Bundle {
        dir,
        manifest,
        collections,
        graph,
        records,
    })
}

/// Old record ID → (collection, new ID) for records already imported (`_origin.id`).
fn imported_origins(
    ctx: &Ctx<'_>,
    colls: &[String],
) -> Result<HashMap<String, (String, Uuid)>, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let mut out = HashMap::new();
    for c in colls {
        for (_, v) in kv.scan(RECORDS, &kv::key(&[c.as_bytes()]))? {
            let d: Value = serde_json::from_slice(&v).map_err(io_err)?;
            if let (Some(old), Some(new)) = (
                d["_origin"]["id"].as_str(),
                d["_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()),
            ) {
                out.insert(old.to_owned(), (c.to_owned(), new));
            }
        }
    }
    Ok(out)
}

fn meta_get(ctx: &Ctx<'_>, k: &str) -> Result<Option<Value>, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    kv::json_get(&kv, META, k.as_bytes())
}

pub(crate) fn import(
    ctx: &Ctx<'_>,
    source: &str,
    renames: &[(String, String)],
    dry_run: DryRun,
) -> Result<Outcome, DbError> {
    let mut b = read_bundle(source)?;
    // A bundle can depend on what another edition adds (masks): refuse rather than drop it.
    for need in string_list(&b.manifest["requires"]) {
        if !ctx.engine.cfg.supports.contains(&need.as_str()) {
            return Err(DbError::new("SRV-EDITION-REQUIRED", &[("feature", need)]));
        }
    }
    let rename = |c: &str| {
        renames
            .iter()
            .find(|(from, _)| from == c)
            .map_or_else(|| c.to_owned(), |(_, to)| to.to_owned())
    };
    let targets: Vec<String> = b.records.iter().map(|(c, _)| rename(c)).collect();
    let total: u64 = b.records.iter().map(|(_, r)| r.len() as u64).sum();
    let mut out = Outcome::new(ctx.verbosity);
    if dry_run.is_on() {
        let kv = kv::read(&ctx.engine.db)?;
        out.columns = vec!["collection".into(), "records".into(), "exists".into()];
        for ((_, recs), t) in b.records.iter().zip(&targets) {
            let exists = kv.get(COLLECTIONS, t.as_bytes())?.is_some();
            let mut r = Map::new();
            r.insert("collection".into(), json!(t));
            r.insert("records".into(), json!(recs.len()));
            r.insert("exists".into(), json!(exists));
            out.rows.push(r);
        }
        return Ok(out
            .count("records", total)
            .count("imported", 0)
            .count("nodes", b.manifest["counts"]["nodes"].as_u64().unwrap_or(0))
            .summary("summary.import_dry_run", &[("count", total.to_string())]));
    }
    let bundle_id = b.manifest["bundle"].as_str().unwrap_or_default().to_owned();
    // 1. Collections and indexes (idempotent).
    for (c, t) in b.collections.iter().zip(&targets) {
        let compression = c["compression"]
            .as_str()
            .and_then(crate::blob::Level::parse);
        crate::engine::admin::run(
            ctx,
            &Stmt::CreateCollection {
                name: t.clone(),
                if_not_exists: true,
                compression,
            },
        )?;
        for ix in c["indexes"].as_array().into_iter().flatten() {
            let Some(path) = ix["path"]
                .as_str()
                .and_then(|p| crate::doc::DocPath::parse(p).ok())
            else {
                continue;
            };
            let r = crate::engine::admin::run(
                ctx,
                &Stmt::CreateIndex {
                    unique: ix["unique"].as_bool().unwrap_or(false),
                    name: ix["name"].as_str().map(str::to_owned),
                    collection: t.clone(),
                    path,
                },
            );
            match r {
                Err(e) if e.code == "4QL-INDEX-EXISTS" => {}
                other => {
                    other?;
                }
            }
        }
    }
    // 2. Free and shared nodes, free relationships between them.
    let nodes = import_graph_nodes(ctx, &b, &bundle_id)?;
    // 3. Records, in batches; links to records not yet present wait for step 4.
    let mut known = imported_origins(ctx, &targets)?;
    let skipped = b
        .records
        .iter()
        .flat_map(|(_, r)| r)
        .filter(|r| r["ref"].as_str().is_some_and(|x| known.contains_key(x)))
        .count() as u64;
    let mut io = BundleIo {
        dir: b.dir.clone(),
        files: Vec::new(),
    };
    let mut imported = 0u64;
    for ((_, recs), coll) in b.records.iter_mut().zip(&targets) {
        let mut todo: Vec<&mut Value> = recs
            .iter_mut()
            .filter(|r| r["ref"].as_str().is_some_and(|x| !known.contains_key(x)))
            .collect();
        for batch in todo.chunks_mut(BATCH) {
            let mut params = crate::engine::Params::new();
            let mut parts = Vec::new();
            io.files.clear();
            for (j, r) in batch.iter_mut().enumerate() {
                // The document and note are only needed here: move them instead of copying.
                let (doc, note, meta) = (r["doc"].take(), r["note"].take(), r["meta"].take());
                let (text, p) =
                    graph_text(r, &format!("x{j}_"), &known, &nodes, LinkMode::KnownOnly);
                params.extend(p);
                parts.push(RecordParts {
                    doc: Arg::Lit(doc),
                    note: Text {
                        arg: Arg::Lit(note),
                        offset: 0,
                    },
                    graph: Some(Text {
                        arg: Arg::Lit(json!(text)),
                        offset: 0,
                    }),
                    no_auto: false,
                    binary: r["binary"]["file"].as_str().map(|h| {
                        io.files.push(h.to_owned());
                        BinarySpec {
                            source: Arg::Lit(json!(r["binary"]["name"].as_str().unwrap_or(h))),
                            compression: r["binary"]["compression"]
                                .as_str()
                                .and_then(crate::blob::Level::parse),
                        }
                    }),
                    require: crate::fql::RequireMatch::No,
                    origin: Some(json!({
                        "id": r["ref"],
                        "database": b.manifest["database"],
                        "created": meta["created"],
                        "updated": meta["updated"],
                        "version": meta["version"],
                        "exported_at": b.manifest["created"],
                    })),
                });
            }
            let c2 = with_params(ctx, &params);
            let o = records::insert(&c2, coll, &parts, Some(&mut io))?;
            ctx.engine.barrier()?;
            no_unmatched(&o)?;
            for (r, id) in batch.iter().zip(&o.ids) {
                let new = Uuid::parse_str(id).map_err(io_err)?;
                known.insert(
                    r["ref"].as_str().unwrap_or_default().to_owned(),
                    (coll.clone(), new),
                );
                imported += 1;
            }
        }
    }
    // 4. Links between records and free relationships touching records.
    let done_key = format!("import:{bundle_id}:links");
    if meta_get(ctx, &done_key)?.is_none() {
        for ((_, recs), coll) in b.records.iter().zip(&targets) {
            for r in recs {
                let has_rec_link = r["graph"]["rels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|l| is_rec(&l["from"]) || is_rec(&l["to"]));
                let Some((_, new)) = r["ref"].as_str().and_then(|x| known.get(x)) else {
                    continue;
                };
                if !has_rec_link {
                    continue;
                }
                let (text, params) = graph_text(r, "", &known, &nodes, LinkMode::All);
                let c2 = with_params(ctx, &params);
                let o = records::update(
                    &c2,
                    &Scope::One(coll.clone()),
                    &Target::Id(Arg::Lit(json!(new.to_string()))),
                    None,
                    None,
                    None,
                    &[UpdateAction::Graph(
                        Text {
                            arg: Arg::Lit(json!(text)),
                            offset: 0,
                        },
                        crate::fql::RequireMatch::No,
                        false,
                    )],
                    None,
                )?;
                ctx.engine.barrier()?;
                no_unmatched(&o)?;
            }
        }
        finish_links(ctx, &b, &known, &nodes, &done_key)?;
    }
    write_id_map(ctx, &b, &known)?;
    Ok(out
        .count("records", total)
        .count("imported", imported)
        .count("skipped", skipped)
        .count("nodes", nodes.len() as u64)
        .summary(
            "summary.imported",
            &[
                ("count", imported.to_string()),
                ("skipped", skipped.to_string()),
            ],
        ))
}

/// The same context with the parameters of one generated statement.
fn with_params<'a>(ctx: &'a Ctx<'_>, params: &'a crate::engine::Params) -> Ctx<'a> {
    Ctx {
        engine: ctx.engine,
        params,
        verbosity: ctx.verbosity,
        cancel: ctx.cancel.clone(),
    }
}

fn is_rec(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.starts_with("rec:"))
}

pub(super) fn no_unmatched(o: &Outcome) -> Result<(), DbError> {
    match o.warnings.iter().find(|w| w.code == "4QL-GRAPH-NO-MATCH") {
        Some(_) => Err(DbError::new("IMP-GRAPH", &[])),
        None => Ok(()),
    }
}

fn write_id_map(
    ctx: &Ctx<'_>,
    b: &Bundle,
    known: &HashMap<String, (String, Uuid)>,
) -> Result<(), DbError> {
    let mut lines = Vec::new();
    for (_, recs) in &b.records {
        for r in recs {
            if let Some(old) = r["ref"].as_str()
                && let Some((c, new)) = known.get(old)
            {
                lines.push(json!({"old": old, "new": new.to_string(), "collection": c}));
            }
        }
    }
    let name = format!("id_map-{}.jsonl", ctx.engine.cfg.database);
    std::fs::write(b.dir.join(name), jsonl(&lines)).map_err(io_err)
}

/// Bundle key (`node:<old id>`) → new node id. Created once per bundle; the map is stored in
/// the same transaction, so a second IMPORT reuses it instead of creating the nodes again.
fn import_graph_nodes(
    ctx: &Ctx<'_>,
    b: &Bundle,
    bundle_id: &str,
) -> Result<BTreeMap<String, u64>, DbError> {
    let key = format!("import:{bundle_id}:nodes");
    if let Some(m) = meta_get(ctx, &key)? {
        return serde_json::from_value(m).map_err(io_err);
    }
    let _g = ctx
        .engine
        .write_lock
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let tx = ctx.engine.db.begin_write().map_err(kv::storage)?;
    let mut map = BTreeMap::new();
    for n in b.graph.iter().filter(|l| l["kind"] == json!("node")) {
        let id = KvGraph { kv: &tx }.next_ids().0;
        let owner = (n["owner"] == json!("free")).then(free_owner);
        graph::put_node(
            &tx,
            id,
            &NodeData {
                labels: string_list(&n["labels"]),
                props: n["props"].as_object().cloned().unwrap_or_default(),
                owner,
            },
        )?;
        map.insert(n["key"].as_str().unwrap_or_default().to_owned(), id);
    }
    for r in b.graph.iter().filter(|l| l["kind"] == json!("rel")) {
        if let (Some(from), Some(to)) = (
            r["from"].as_str().and_then(|k| map.get(k)),
            r["to"].as_str().and_then(|k| map.get(k)),
        ) {
            put_free_rel(&tx, r, *from, *to)?;
        }
    }
    kv::json_put(&tx, META, key.as_bytes(), &map)?;
    ctx.engine.commit_deferred(tx)?;
    drop(_g);
    ctx.engine.barrier()?;
    Ok(map)
}

pub(super) fn put_free_rel(
    tx: &redb::WriteTransaction,
    r: &Value,
    from: u64,
    to: u64,
) -> Result<(), DbError> {
    let id = KvGraph { kv: tx }.next_ids().1;
    graph::put_rel(
        tx,
        id,
        &RelData {
            rel_type: r["type"].as_str().unwrap_or_default().to_owned(),
            from,
            to,
            props: r["props"].as_object().cloned().unwrap_or_default(),
            owner: Some(free_owner()),
        },
    )
}

/// Free relationships that touch records, once the records exist; marks the bundle as linked.
fn finish_links(
    ctx: &Ctx<'_>,
    b: &Bundle,
    known: &HashMap<String, (String, Uuid)>,
    nodes: &BTreeMap<String, u64>,
    done_key: &str,
) -> Result<(), DbError> {
    let _g = ctx
        .engine
        .write_lock
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let tx = ctx.engine.db.begin_write().map_err(kv::storage)?;
    let resolve = |k: &str| -> Result<Option<u64>, DbError> {
        match k.strip_prefix("rec:") {
            Some(old) => match known.get(old) {
                Some((_, new)) => graph::anchor_of(&tx, *new),
                None => Ok(None),
            },
            None => Ok(nodes.get(k).copied()),
        }
    };
    for r in b.graph.iter().filter(|l| l["kind"] == json!("rel")) {
        let (f, t) = (
            r["from"].as_str().unwrap_or_default(),
            r["to"].as_str().unwrap_or_default(),
        );
        if !f.starts_with("rec:") && !t.starts_with("rec:") {
            continue;
        }
        if let (Some(from), Some(to)) = (resolve(f)?, resolve(t)?) {
            put_free_rel(&tx, r, from, to)?;
        }
    }
    kv::json_put(&tx, META, done_key.as_bytes(), &json!(true))?;
    ctx.engine.commit_deferred(tx)?;
    drop(_g);
    ctx.engine.barrier()
}
