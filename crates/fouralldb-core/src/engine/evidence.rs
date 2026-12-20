// SPDX-License-Identifier: AGPL-3.0-only
//! Evidence in the engine (ADR-0034, ADR-0035, FR-113, FR-114): one Merkle leaf per record
//! write, appended in the writer's transaction, signed checkpoints and the statements that
//! hand out bundles a client verifies offline with `fouralldb-evidence`.

use super::graph::{self, KvGraph};
use super::kv::{
    self, ATTACHMENTS, EV_CHECKPOINTS, EV_CURRENT, EV_LEAVES, EV_META, EV_TOMBSTONES, EV_TREE, Kv,
};
use super::records::{collection, load_doc, record_ids};
use super::{Ctx, DbError, Engine, Outcome};
use crate::cypher::{GraphSource, Uuid};
use crate::fql::{Arg, Cond, EvidenceCmd, Find};
use fouralldb_evidence::bundle::{
    Bundle, RecordProof, Snapshot, Witness, insight_hash, insight_payload, leaf_payload,
    tombstone_payload,
};
use fouralldb_evidence::canon::{
    RecordParts, canonical_json, domain_hash, graph_value, record_hash,
};
use fouralldb_evidence::checkpoint::{Checkpoint, Signer};
use fouralldb_evidence::merkle::{
    MemNodes, Nodes, NodesMut, append, inclusion_path, leaf_hash, root,
};
use fouralldb_evidence::{Hash, b64, hex};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

/// Whether the engine records evidence (`evidence = off | enforce`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EvidenceMode {
    /// No leaves, no proofs.
    Off,
    /// Every record write appends a leaf; if that fails the write fails.
    #[default]
    Enforce,
}

/// Rows a `PROVE FIND` may prove at once.
const MAX_PROOF_ROWS: usize = 100;

/// The signing key and the checkpoint rhythm of an open engine.
pub(crate) struct State {
    signer: Signer,
    every: u64,
}

fn io_err(e: impl std::fmt::Display) -> DbError {
    DbError::new("EVD-KEY-IO", &[("detail", e.to_string())])
}

/// Loads the checkpoint key of `dir`, creating it on first use (ADR-0035). The 32-byte seed is
/// the whole secret: it lives in `<dir>/evidence/checkpoint.key` with mode 0600, never in the
/// database file, so a backup of the data never carries it.
pub(crate) fn open_state(
    dir: &Path,
    mode: EvidenceMode,
    every: u64,
) -> Result<Option<State>, DbError> {
    if mode == EvidenceMode::Off {
        return Ok(None);
    }
    let folder = dir.join("evidence");
    let file = folder.join("checkpoint.key");
    std::fs::create_dir_all(&folder).map_err(io_err)?;
    let signer = match std::fs::read_to_string(&file) {
        Ok(text) => {
            let seed = fouralldb_evidence::unhex(text.trim())
                .ok_or_else(|| io_err("unreadable key file"))?;
            Signer::from_seed(&seed)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let s = Signer::generate();
            let mut f = std::fs::OpenOptions::new();
            f.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
            let mut f = f.open(&file).map_err(io_err)?;
            std::io::Write::write_all(&mut f, format!("{}\n", hex(&s.seed())).as_bytes())
                .map_err(io_err)?;
            f.sync_all().map_err(io_err)?;
            if let Ok(d) = std::fs::File::open(&folder) {
                let _ = d.sync_all();
            }
            s
        }
        Err(e) => return Err(io_err(e)),
    };
    Ok(Some(State {
        signer,
        every: every.max(1),
    }))
}

fn node_key(level: u8, index: u64) -> Vec<u8> {
    let mut k = vec![level];
    k.extend_from_slice(&index.to_be_bytes());
    k
}

/// The stored tree, read-only.
struct KvNodes<'a>(&'a dyn Kv);

impl Nodes for KvNodes<'_> {
    fn node(&self, level: u8, index: u64) -> Option<Hash> {
        self.0
            .get(EV_TREE, &node_key(level, index))
            .ok()
            .flatten()?
            .try_into()
            .ok()
    }
}

/// The stored tree, writable inside a transaction; the first write error is kept for the caller.
struct TxNodes<'a> {
    tx: &'a redb::WriteTransaction,
    err: RefCell<Option<DbError>>,
}

impl Nodes for TxNodes<'_> {
    fn node(&self, level: u8, index: u64) -> Option<Hash> {
        KvNodes(self.tx).node(level, index)
    }
}

impl NodesMut for TxNodes<'_> {
    fn put(&mut self, level: u8, index: u64, h: Hash) {
        if let Err(e) = kv::put(self.tx, EV_TREE, &node_key(level, index), &h) {
            self.err.get_mut().get_or_insert(e);
        }
    }
}

fn tree_size(kv: &dyn Kv) -> Result<u64, DbError> {
    Ok(kv::json_get::<u64>(kv, EV_META, b"tree_size")?.unwrap_or(0))
}

fn cur_key(coll: &str, id: Uuid) -> Vec<u8> {
    kv::key(&[coll.as_bytes(), &id.into_bytes()])
}

/// Everything a record commits to, as the verifier will recompute it.
pub(crate) struct Computed {
    pub(crate) hash: Hash,
    witness: Witness,
}

fn user_props(m: &Map<String, Value>) -> Map<String, Value> {
    m.iter()
        .filter(|(k, _)| !k.starts_with('_') && k.as_str() != "collection")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn sorted_labels(labels: &[String], skip: &[&str]) -> Vec<String> {
    let mut l: Vec<String> = labels
        .iter()
        .filter(|x| !skip.contains(&x.as_str()))
        .cloned()
        .collect();
    l.sort();
    l
}

/// The owned graph in the canonical shape of ADR-0034: the anchor as `self`, other endpoints by
/// the hash of their content, or `rec:<id>` for another record's anchor.
fn owned_graph(kv: &dyn Kv, id: Uuid) -> Result<Value, DbError> {
    let g = KvGraph { kv };
    let anchor = graph::anchor_of(kv, id)?;
    let (nodes, rels) = graph::owned(kv, id)?;
    let describe = |nid: u64| -> Option<Value> {
        let n = g.node(nid)?;
        Some(json!({"labels": sorted_labels(&n.labels, &[]), "props": user_props(&n.props)}))
    };
    let descriptor = |nid: u64| -> String {
        if Some(nid) == anchor {
            return "self".into();
        }
        let Some(n) = g.node(nid) else {
            return "missing".into();
        };
        if n.labels.iter().any(|l| l == "Record")
            && let Some(other) = n.props.get("_id").and_then(Value::as_str)
        {
            return format!("rec:{other}");
        }
        describe(nid)
            .and_then(|v| canonical_json(&v).ok())
            .map_or_else(String::new, |b| {
                hex(&domain_hash("4alldb/evidence/node/v1", &b))
            })
    };
    let mut node_values = Vec::new();
    for nid in nodes {
        if Some(nid) == anchor {
            continue;
        }
        let Some(n) = g.node(nid) else { continue };
        if n.labels.iter().any(|l| l == "Binary" || l == "MediaType") {
            continue;
        }
        node_values.extend(describe(nid));
    }
    if let Some(a) = anchor.and_then(|a| g.node(a)) {
        node_values.push(json!({
            "anchor": true,
            "labels": sorted_labels(&a.labels, &["Record"]),
            "props": user_props(&a.props),
        }));
    }
    let mut rel_values = Vec::new();
    for rid in rels {
        let Some(r) = g.rel(rid) else { continue };
        if r.rel_type == "HAS_BINARY" || r.rel_type == "OF_TYPE" {
            continue;
        }
        let props: Map<String, Value> = r
            .props
            .iter()
            .filter(|(k, _)| !k.starts_with('_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        rel_values.push(json!({
            "type": r.rel_type, "from": descriptor(r.from), "to": descriptor(r.to), "props": props,
        }));
    }
    Ok(graph_value(node_values, rel_values))
}

pub(crate) fn compute(
    kv: &dyn Kv,
    coll: &str,
    id: Uuid,
    d: &Map<String, Value>,
) -> Result<Computed, DbError> {
    let note = kv
        .get(super::kv::NOTES, &id.into_bytes())?
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let note: String = note.nfc().collect();
    let doc = Value::Object(
        d.iter()
            .filter(|(k, _)| !k.starts_with('_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    let graph = owned_graph(kv, id)?;
    let binary_hash = match kv::json_get::<Value>(kv, ATTACHMENTS, &id.into_bytes())? {
        Some(a) => a["hash"].as_str().map(str::to_owned),
        None => None,
    };
    let binary_meta = d.get("_binary").cloned();
    let text = |k: &str| {
        d.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (created, updated) = (text("_created"), text("_updated"));
    let version = d.get("_version").and_then(Value::as_u64).unwrap_or(1);
    let id_s = id.to_string();
    let parts = RecordParts {
        collection: coll,
        id: &id_s,
        version,
        created: &created,
        updated: &updated,
        doc: &doc,
        note_nfc: &note,
        graph: &graph,
        binary_hash: binary_hash.as_deref().and_then(fouralldb_evidence::unhex),
        binary_meta: binary_meta.as_ref(),
    };
    let hash = record_hash(&parts).map_err(|_| DbError::new("EVD-HASH-MISMATCH", &[]))?;
    Ok(Computed {
        hash,
        witness: Witness {
            created,
            updated,
            doc,
            note,
            graph,
            binary_hash,
            binary_meta,
        },
    })
}

fn append_leaf(tx: &redb::WriteTransaction, payload: &[u8]) -> Result<u64, DbError> {
    let size = tree_size(tx)?;
    kv::put(tx, EV_LEAVES, &size.to_be_bytes(), payload)?;
    let mut nodes = TxNodes {
        tx,
        err: RefCell::new(None),
    };
    append(&mut nodes, size, leaf_hash(payload));
    if let Some(e) = nodes.err.into_inner() {
        return Err(e);
    }
    kv::json_put(tx, EV_META, b"tree_size", &(size + 1))?;
    Ok(size)
}

fn latest_checkpoint(kv: &dyn Kv) -> Result<Option<Checkpoint>, DbError> {
    Ok(kv
        .scan(EV_CHECKPOINTS, &[])?
        .into_iter()
        .next_back()
        .and_then(|(_, v)| serde_json::from_slice(&v).ok()))
}

/// Signs the current root unless the latest checkpoint already covers it.
fn ensure_checkpoint(
    tx: &redb::WriteTransaction,
    e: &Engine,
    st: &State,
) -> Result<Option<Checkpoint>, DbError> {
    let size = tree_size(tx)?;
    if size == 0 {
        return Ok(None);
    }
    if let Some(cp) = latest_checkpoint(tx)?
        && cp.tree_size == size
    {
        return Ok(Some(cp));
    }
    let r = root(&KvNodes(tx), size).ok_or_else(|| DbError::new("EVD-TREE-CORRUPT", &[]))?;
    let cp = st.signer.sign(&e.cfg.database, size, &r, &e.now_rfc3339());
    kv::json_put(tx, EV_CHECKPOINTS, &size.to_be_bytes(), &cp)?;
    Ok(Some(cp))
}

/// Appends the leaf of a record that was just written. Call in the writer's transaction, after
/// the document, note, graph and binary are final.
pub(crate) fn record_written(
    tx: &redb::WriteTransaction,
    e: &Engine,
    coll: &str,
    id: Uuid,
    d: &Map<String, Value>,
) -> Result<(), DbError> {
    let Some(st) = &e.evidence else { return Ok(()) };
    let c = compute(tx, coll, id, d)?;
    let version = d.get("_version").and_then(Value::as_u64).unwrap_or(1);
    let h = hex(&c.hash);
    let seq = append_leaf(tx, &leaf_payload(coll, &id.to_string(), version, &h))?;
    kv::json_put(
        tx,
        EV_CURRENT,
        &cur_key(coll, id),
        &json!({"seq": seq, "version": version, "hash": h}),
    )?;
    if (seq + 1) % st.every == 0 {
        ensure_checkpoint(tx, e, st)?;
    }
    Ok(())
}

/// Appends the tombstone of a record that is being deleted.
pub(crate) fn record_deleted(
    tx: &redb::WriteTransaction,
    e: &Engine,
    coll: &str,
    id: Uuid,
) -> Result<(), DbError> {
    if e.evidence.is_none() {
        return Ok(());
    }
    let key = cur_key(coll, id);
    let Some(cur) = kv::json_get::<Value>(tx, EV_CURRENT, &key)? else {
        return Ok(());
    };
    let (version, hash) = (
        cur["version"].as_u64().unwrap_or(0),
        cur["hash"].as_str().unwrap_or_default().to_owned(),
    );
    let seq = append_leaf(
        tx,
        &tombstone_payload(coll, &id.to_string(), version, &hash),
    )?;
    kv::json_put(
        tx,
        EV_TOMBSTONES,
        &key,
        &json!({"seq": seq, "version": version, "hash": hash}),
    )?;
    kv::del(tx, EV_CURRENT, &key)
}

fn state<'a>(ctx: &'a Ctx<'_>) -> Result<&'a State, DbError> {
    ctx.engine
        .evidence
        .as_ref()
        .ok_or_else(|| DbError::new("EVD-DISABLED", &[]))
}

fn snapshot(
    tx: &redb::WriteTransaction,
    ctx: &Ctx<'_>,
    st: &State,
) -> Result<(Checkpoint, bool), DbError> {
    let before = latest_checkpoint(tx)?.map(|c| c.tree_size);
    let cp = ensure_checkpoint(tx, ctx.engine, st)?
        .ok_or_else(|| DbError::new("EVD-NOT-ENROLLED", &[]))?;
    Ok((cp.clone(), before != Some(cp.tree_size)))
}

fn bundle_value(b: &Bundle) -> Value {
    serde_json::to_value(b).unwrap_or(Value::Null)
}

fn finish(ctx: &Ctx<'_>, tx: redb::WriteTransaction, new_checkpoint: bool) -> Result<(), DbError> {
    ctx.engine.commit_deferred(tx)?;
    if new_checkpoint {
        ctx.engine.barrier()?;
    }
    Ok(())
}

fn id_of(ctx: &Ctx<'_>, a: &Arg) -> Result<Uuid, DbError> {
    let s = ctx.bind_str(a)?;
    crate::id::parse_id(&s).ok_or_else(|| DbError::new("4QL-ID-INVALID", &[("id", s)]))
}

/// One proof per `(collection, id)`, all against one checkpoint.
fn prove(ctx: &Ctx<'_>, items: &[(String, Uuid)], payload: bool) -> Result<Value, DbError> {
    let st = state(ctx)?;
    let _g = ctx.engine.write_guard();
    let tx = kv::begin_write(&ctx.engine.db)?;
    for (coll, _) in items {
        collection(&tx, coll)?;
    }
    let (cp, fresh) = snapshot(&tx, ctx, st)?;
    let nodes = KvNodes(&tx);
    let mut proofs = Vec::new();
    for (coll, id) in items {
        let coll = coll.as_str();
        let key = cur_key(coll, *id);
        if kv::json_get::<Value>(&tx, EV_TOMBSTONES, &key)?.is_some() {
            return Err(DbError::new("EVD-TOMBSTONED", &[("id", id.to_string())]));
        }
        let Some(cur) = kv::json_get::<Value>(&tx, EV_CURRENT, &key)? else {
            let code = if load_doc(&tx, coll, *id)?.is_some() {
                "EVD-NOT-ENROLLED"
            } else {
                "EVD-NOT-FOUND"
            };
            return Err(DbError::new(code, &[("id", id.to_string())]));
        };
        let d = load_doc(&tx, coll, *id)?
            .ok_or_else(|| DbError::new("EVD-NOT-FOUND", &[("id", id.to_string())]))?;
        let c = compute(&tx, coll, *id, &d)?;
        if hex(&c.hash) != cur["hash"].as_str().unwrap_or_default() {
            return Err(DbError::new("EVD-HASH-MISMATCH", &[("id", id.to_string())]));
        }
        let seq = cur["seq"].as_u64().unwrap_or(0);
        let path = inclusion_path(&nodes, seq, cp.tree_size)
            .ok_or_else(|| DbError::new("EVD-TREE-CORRUPT", &[]))?;
        proofs.push(RecordProof {
            collection: coll.into(),
            id: id.to_string(),
            version: cur["version"].as_u64().unwrap_or(1),
            record_hash: hex(&c.hash),
            leaf_index: seq,
            path: path.iter().map(|h| hex(h)).collect(),
            witness: payload.then_some(c.witness),
        });
    }
    let b = Bundle {
        version: 1,
        kind: "record".into(),
        level: "L1".into(),
        scope: if payload { "payload" } else { "hash" }.into(),
        database: ctx.engine.cfg.database.clone(),
        snapshot: Snapshot {
            tree_size: cp.tree_size,
            root: cp.root.clone(),
            checkpoint: cp,
        },
        proofs,
        insight: None,
    };
    finish(ctx, tx, fresh)?;
    Ok(bundle_value(&b))
}

fn with_bundle(mut out: Outcome, bundle: Value, proved: u64) -> Outcome {
    out.extra.insert("evidence".into(), bundle);
    out.count("proved", proved)
        .summary("summary.proved", &[("count", proved.to_string())])
}

pub(crate) fn prove_record(
    ctx: &Ctx<'_>,
    coll: &str,
    id: &Arg,
    payload: bool,
) -> Result<Outcome, DbError> {
    let id = id_of(ctx, id)?;
    let b = prove(ctx, &[(coll.to_owned(), id)], payload)?;
    Ok(with_bundle(Outcome::new(ctx.verbosity), b, 1))
}

/// Whether a condition reads the derived layer, which a proof of inclusion does not cover.
fn reads_derived(c: &Cond) -> bool {
    match c {
        Cond::GraphMatch { derived, .. } => *derived,
        Cond::And(v) | Cond::Or(v) => v.iter().any(reads_derived),
        Cond::Not(x) => reads_derived(x),
        _ => false,
    }
}

pub(crate) fn prove_find(ctx: &Ctx<'_>, f: &Find, payload: bool) -> Result<Outcome, DbError> {
    let derived = f.filter.as_ref().is_some_and(reads_derived);
    let plain = f.kind.is_none() && !derived;
    let Some(coll) = f.scope.one().filter(|_| plain) else {
        return Err(DbError::new("EVD-SCOPE", &[]));
    };
    state(ctx)?;
    let (found, matched) = super::records::find_matched(ctx, f)?;
    if found.rows.len() + matched.len() > MAX_PROOF_ROWS {
        return Err(DbError::new(
            "EVD-PROOF-TOO-LARGE",
            &[("limit", MAX_PROOF_ROWS.to_string())],
        ));
    }
    // A JOIN row may project no ID: its roots come from the returned IDs (FR-139).
    let roots: Vec<Uuid> = if f.join.is_some() {
        found
            .ids
            .iter()
            .filter_map(|s| crate::id::parse_id(s))
            .collect()
    } else {
        found
            .rows
            .iter()
            .filter_map(|r| {
                r.get("id")
                    .and_then(Value::as_str)
                    .and_then(crate::id::parse_id)
            })
            .collect()
    };
    let mut items: Vec<(String, Uuid)> =
        roots.into_iter().map(|id| (coll.to_owned(), id)).collect();
    for m in matched {
        if !items.contains(&m) {
            items.push(m);
        }
    }
    let n = items.len() as u64;
    let b = if items.is_empty() {
        Value::Null
    } else {
        prove(ctx, &items, payload)?
    };
    let mut out = found;
    out.extra.insert("evidence".into(), b);
    Ok(out.count("proved", n))
}

pub(crate) fn prove_absence(ctx: &Ctx<'_>, coll: &str, id: &Arg) -> Result<Outcome, DbError> {
    let id = id_of(ctx, id)?;
    let st = state(ctx)?;
    let _g = ctx.engine.write_guard();
    let tx = kv::begin_write(&ctx.engine.db)?;
    collection(&tx, coll)?;
    let key = cur_key(coll, id);
    let Some(t) = kv::json_get::<Value>(&tx, EV_TOMBSTONES, &key)? else {
        return Err(DbError::new(
            "EVD-NOT-TOMBSTONED",
            &[("id", id.to_string())],
        ));
    };
    let (cp, fresh) = snapshot(&tx, ctx, st)?;
    let seq = t["seq"].as_u64().unwrap_or(0);
    let path = inclusion_path(&KvNodes(&tx), seq, cp.tree_size)
        .ok_or_else(|| DbError::new("EVD-TREE-CORRUPT", &[]))?;
    let b = Bundle {
        version: 1,
        kind: "absence".into(),
        level: "L1".into(),
        scope: "tombstone".into(),
        database: ctx.engine.cfg.database.clone(),
        snapshot: Snapshot {
            tree_size: cp.tree_size,
            root: cp.root.clone(),
            checkpoint: cp,
        },
        proofs: vec![RecordProof {
            collection: coll.into(),
            id: id.to_string(),
            version: t["version"].as_u64().unwrap_or(0),
            record_hash: t["hash"].as_str().unwrap_or_default().to_owned(),
            leaf_index: seq,
            path: path.iter().map(|h| hex(h)).collect(),
            witness: None,
        }],
        insight: None,
    };
    finish(ctx, tx, fresh)?;
    Ok(with_bundle(
        Outcome::new(ctx.verbosity),
        bundle_value(&b),
        1,
    ))
}

/// Commits one insight to the log and returns the bundle that proves the engine reported it
/// (L2d, `derived-committed`): not that the pattern is real.
pub(crate) fn prove_insight(ctx: &Ctx<'_>, coll: &str, id: &Arg) -> Result<Outcome, DbError> {
    let wanted = ctx.bind_str(id)?;
    let st = state(ctx)?;
    let (version, insight) = super::discover::insight(ctx, coll, &wanted)?
        .ok_or_else(|| DbError::new("DRV-RULE-NOT-FOUND", &[("id", wanted.clone())]))?;
    let h = hex(&insight_hash(&insight));
    let _g = ctx.engine.write_guard();
    let tx = kv::begin_write(&ctx.engine.db)?;
    let seq = append_leaf(&tx, &insight_payload(coll, &wanted, version, &h))?;
    let (cp, _) = snapshot(&tx, ctx, st)?;
    let path = inclusion_path(&KvNodes(&tx), seq, cp.tree_size)
        .ok_or_else(|| DbError::new("EVD-TREE-CORRUPT", &[]))?;
    let b = Bundle {
        version: 1,
        kind: "insight".into(),
        level: "L2d".into(),
        scope: "derived-committed".into(),
        database: ctx.engine.cfg.database.clone(),
        snapshot: Snapshot {
            tree_size: cp.tree_size,
            root: cp.root.clone(),
            checkpoint: cp,
        },
        proofs: vec![RecordProof {
            collection: coll.into(),
            id: wanted,
            version,
            record_hash: h,
            leaf_index: seq,
            path: path.iter().map(|h| hex(h)).collect(),
            witness: None,
        }],
        insight: Some(insight),
    };
    ctx.engine.commit_deferred(tx)?;
    ctx.engine.barrier()?;
    Ok(with_bundle(
        Outcome::new(ctx.verbosity),
        bundle_value(&b),
        1,
    ))
}

pub(crate) fn run(ctx: &Ctx<'_>, cmd: &EvidenceCmd) -> Result<Outcome, DbError> {
    match cmd {
        EvidenceCmd::Status => status(ctx),
        EvidenceCmd::Checkpoint => checkpoint(ctx),
        EvidenceCmd::Check(coll) => check(ctx, coll.as_deref()),
    }
}

fn status(ctx: &Ctx<'_>) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let size = tree_size(&kv)?;
    let mut out = Outcome::new(ctx.verbosity)
        .count("tree_size", size)
        .count("leaves", kv.count(EV_LEAVES)?)
        .count("checkpoints", kv.count(EV_CHECKPOINTS)?)
        .count("tombstones", kv.count(EV_TOMBSTONES)?);
    let mut ev = json!({"mode": if ctx.engine.evidence.is_some() { "enforce" } else { "off" }});
    if let Some(st) = &ctx.engine.evidence {
        ev["alg"] = json!(fouralldb_evidence::checkpoint::ALG);
        ev["key_id"] = json!(st.signer.key_id());
        ev["public_key"] = json!(b64::encode(&st.signer.public_key()));
        ev["root"] = root(&KvNodes(&kv), size).map_or(Value::Null, |r| json!(hex(&r)));
        ev["latest_checkpoint"] = latest_checkpoint(&kv)?.map_or(Value::Null, |c| json!(c));
    }
    out.extra.insert("evidence".into(), ev);
    let data: Vec<Value> = out
        .counts
        .iter()
        .map(|(k, v)| json!({"counter": k, "value": v}))
        .collect();
    super::admin::rows(&mut out, &["counter", "value"], data);
    Ok(out.summary("summary.evidence_status", &[]))
}

fn checkpoint(ctx: &Ctx<'_>) -> Result<Outcome, DbError> {
    let st = state(ctx)?;
    let _g = ctx.engine.write_guard();
    let tx = kv::begin_write(&ctx.engine.db)?;
    let (cp, fresh) = snapshot(&tx, ctx, st)?;
    finish(ctx, tx, fresh)?;
    let mut out = Outcome::new(ctx.verbosity).count("tree_size", cp.tree_size);
    out.extra
        .insert("evidence".into(), json!({"checkpoint": cp}));
    Ok(out.summary(
        "summary.evidence_checkpoint",
        &[("size", cp.tree_size.to_string())],
    ))
}

/// Recomputes every record hash and the whole tree, and reports what disagrees (read only).
fn check(ctx: &Ctx<'_>, only: Option<&str>) -> Result<Outcome, DbError> {
    state(ctx)?;
    let kv = kv::read(&ctx.engine.db)?;
    let colls: Vec<String> = match only {
        Some(c) => {
            collection(&kv, c)?;
            vec![c.to_owned()]
        }
        None => kv
            .scan(super::kv::COLLECTIONS, &[])?
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .collect(),
    };
    let (mut checked, mut bad) = (0u64, Vec::new());
    for coll in &colls {
        for id in record_ids(&kv, coll)? {
            checked += 1;
            let Some(d) = load_doc(&kv, coll, id)? else {
                continue;
            };
            let want = kv::json_get::<Value>(&kv, EV_CURRENT, &cur_key(coll, id))?;
            let reason = match want {
                None => Some("not enrolled"),
                Some(cur)
                    if cur["hash"].as_str()
                        != Some(hex(&compute(&kv, coll, id, &d)?.hash).as_str()) =>
                {
                    Some("hash differs")
                }
                Some(_) => None,
            };
            if let Some(r) = reason {
                bad.push(json!({"collection": coll, "id": id.to_string(), "reason": r}));
            }
        }
    }
    // The whole tree again from the leaves, against the stored nodes.
    let size = tree_size(&kv)?;
    let mut mem = MemNodes::default();
    let leaves = kv.scan(EV_LEAVES, &[])?;
    if leaves.len() as u64 != size {
        bad.push(
            json!({"collection": null, "id": null, "reason": "leaf count differs from tree size"}),
        );
    }
    for (i, (_, payload)) in leaves.iter().enumerate() {
        append(&mut mem, i as u64, leaf_hash(payload));
    }
    if root(&mem, leaves.len() as u64) != root(&KvNodes(&kv), size) {
        bad.push(json!({"collection": null, "id": null, "reason": "tree differs from its leaves"}));
    }
    let n = bad.len() as u64;
    let mut out = Outcome::new(ctx.verbosity)
        .count("checked", checked)
        .count("divergences", n);
    super::admin::rows(&mut out, &["collection", "id", "reason"], bad);
    Ok(out.summary(
        "summary.evidence_check",
        &[
            ("checked", checked.to_string()),
            ("divergences", n.to_string()),
        ],
    ))
}
