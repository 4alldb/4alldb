// SPDX-License-Identifier: AGPL-3.0-only
//! Record statements: INSERT, FIND, GET, UPDATE, DELETE, FETCH BINARY (UC-03..UC-10).

use super::Change;
use super::autograph;
use super::graph::{self, KvGraph};
use super::kv::{
    self, ATTACHMENTS, BINARIES, CHUNKS, COLLECTIONS, INDEXES, IX_ENTRIES, Kv, META, NOTES,
    PASSAGES, RECORD_COLL, RECORDS, key, split,
};
use super::vector::{self, Passage, SOURCE_AUTO, SOURCE_USER};
use super::{BinaryIo, Ctx, DbError, DownloadMeta, Outcome};
use crate::blob::{ChunkLoc, Ingested, Level};
use crate::cypher::{self, GraphSource, Uuid};
use crate::doc::{self, DocPath};
use crate::fql::NearMode;
use crate::fql::Scope;
use crate::fql::{
    Arg, CmpOp, Cond, Find, JoinSpec, OrderKey, Projection, RecordParts, Target, Text,
    UpdateAction, Verbosity,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::collections::{BTreeMap, HashMap};

crate::flag::flag_enum! {
    /// Whether the result has a `score` column (a `NOTE NEAR` condition ran).
    enum Scored { /** No score. */ No, /** Score column present. */ Yes }
}

pub(crate) fn rec_key(coll: &str, id: Uuid) -> Vec<u8> {
    key(&[coll.as_bytes(), &id.into_bytes()])
}

pub(crate) fn collection(kv: &dyn Kv, name: &str) -> Result<Map<String, Value>, DbError> {
    kv::json_get::<Map<String, Value>>(kv, COLLECTIONS, name.as_bytes())?
        .ok_or_else(|| DbError::new("4QL-COLL-NOT-FOUND", &[("name", name.to_owned())]))
}

pub(crate) fn load_doc(
    kv: &dyn Kv,
    coll: &str,
    id: Uuid,
) -> Result<Option<Map<String, Value>>, DbError> {
    kv::json_get(kv, RECORDS, &rec_key(coll, id))
}

pub(crate) fn record_ids(kv: &dyn Kv, coll: &str) -> Result<Vec<Uuid>, DbError> {
    record_ids_limit(kv, coll, usize::MAX)
}

/// The first `limit` record IDs of a collection, in key order, reading no further.
pub(crate) fn record_ids_limit(
    kv: &dyn Kv,
    coll: &str,
    limit: usize,
) -> Result<Vec<Uuid>, DbError> {
    Ok(kv
        .scan_keys_limit(RECORDS, &key(&[coll.as_bytes()]), limit)?
        .iter()
        .filter_map(|k| {
            split(k)
                .get(1)
                .and_then(|b| <[u8; 16]>::try_from(*b).ok())
                .map(Uuid::from_bytes)
        })
        .collect())
}

fn parse_id(s: &str) -> Result<Uuid, DbError> {
    crate::id::parse_id(s).ok_or_else(|| DbError::new("4QL-ID-INVALID", &[("name", s.to_owned())]))
}

fn cypher_err(e: cypher::CypherError, base: usize) -> DbError {
    let mut d = DbError::new(e.code, &[("detail", e.detail.clone())]);
    d.span = Some((base + e.offset, e.len));
    d.detail = e.detail;
    d
}

fn doc_err(e: doc::DocError) -> DbError {
    match e {
        doc::DocError::NotObject => DbError::new("4QL-DOC-NOT-OBJECT", &[]),
        doc::DocError::ReservedKey(k) => DbError::new("4QL-DOC-RESERVED-KEY", &[("name", k)]),
        doc::DocError::TooLarge { size, limit } => DbError::new(
            "4QL-DOC-TOO-LARGE",
            &[("size", size.to_string()), ("limit", limit.to_string())],
        ),
        doc::DocError::Limit(what) => DbError::new("4QL-DOC-LIMIT", &[("name", what.to_owned())]),
        doc::DocError::Path(p) => DbError::new("4QL-PATH", &[("name", p)]),
    }
}

/// A validated, embedded note.
pub(crate) struct PreparedNote {
    text: String,
    passages: Vec<Passage>,
}

/// `restored`: a record that already existed (`_origin`) keeps the note it had, even one that
/// today's rule refuses for new text.
fn prepare_note(ctx: &Ctx<'_>, t: &Text, restored: bool) -> Result<PreparedNote, DbError> {
    let raw = ctx.bind_str(&t.arg)?;
    let text = match crate::note::normalize_note(&raw) {
        Ok(text) => text,
        Err(_) if restored => raw,
        Err(_) => return Err(DbError::new("4QL-NOTE-EMPTY", &[])),
    };
    if text.len() > ctx.engine.cfg.max_note_size {
        return Err(DbError::new(
            "4QL-NOTE-TOO-LARGE",
            &[
                ("limit", ctx.engine.cfg.max_note_size.to_string()),
                ("size", text.len().to_string()),
            ],
        ));
    }
    let model = &ctx.engine.model;
    let chunks = crate::note::split_passages(&text, 200, 20);
    let vectors = embed_all(&chunks, model, ctx.engine.cfg.workers);
    let passages = chunks
        .into_iter()
        .zip(vectors)
        .enumerate()
        .map(|(i, (p, v))| Passage {
            source: SOURCE_USER,
            lang: super::lexical::language(&p).into(),
            position: i as u32,
            text: p,
            model: model.name().into(),
            version: model.version(),
            vector: v,
        })
        .collect();
    Ok(PreparedNote { text, passages })
}

/// What the in-memory note index needs from a passage.
fn indexed(p: &Passage) -> (Vec<f32>, String) {
    (p.vector.clone(), p.text.clone())
}

/// Embeds texts on up to `workers` threads, keeping the order.
fn embed_all(
    texts: &[String],
    model: &crate::embed::EmbeddingModel,
    workers: usize,
) -> Vec<Vec<f32>> {
    if texts.len() < 4 {
        return texts.iter().map(|t| model.embed(t)).collect();
    }
    let per = texts.len().div_ceil(workers.max(1));
    std::thread::scope(|s| {
        let parts: Vec<_> = texts
            .chunks(per)
            .map(|c| s.spawn(move || c.iter().map(|t| model.embed(t)).collect::<Vec<_>>()))
            .collect();
        parts
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

fn prepare_graph(ctx: &Ctx<'_>, t: &Text) -> Result<(cypher::Statement, usize), DbError> {
    let src = ctx.bind_str(&t.arg)?;
    let base = if matches!(t.arg, Arg::Lit(_)) {
        t.offset
    } else {
        0
    };
    let st = cypher::parse(&src, cypher::Mode::Write).map_err(|e| cypher_err(e, base))?;
    Ok((st, base))
}

/// A binary received and analysed before the write transaction.
struct PreparedBinary {
    ing: Ingested,
    meta: crate::extract::AutoMeta,
    passages: Vec<Passage>,
}

fn prepare_binary(
    ctx: &Ctx<'_>,
    io: &mut Option<&mut dyn BinaryIo>,
    index: usize,
    spec: &crate::fql::BinarySpec,
    coll_default: Level,
) -> Result<PreparedBinary, DbError> {
    let source = ctx.bind_str(&spec.source)?;
    let Some(io) = io.as_deref_mut() else {
        return Err(DbError::new("BIN-UPLOAD-NOT-FOUND", &[("id", source)]));
    };
    let level = spec.compression.unwrap_or(coll_default);
    let name = std::path::Path::new(&source)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    let ing = {
        let mut reader = io.upload(index, &source)?;
        let lookup = |h: &[u8; 32]| -> Option<ChunkLoc> {
            let tx = kv::read(&ctx.engine.db).ok()?;
            tx.get(CHUNKS, h)
                .ok()
                .flatten()
                .and_then(|b| decode_chunk(&b))
                .map(|(loc, _)| loc)
        };
        ctx.engine
            .blobs
            .ingest(&mut reader, level, name.as_deref(), &lookup, &mut |_| {})
            .map_err(|e| match e {
                crate::blob::BlobError::Io(io) if io.kind() == std::io::ErrorKind::StorageFull => {
                    DbError::new("SRV-DISK-FULL", &[])
                }
                // The client stopped the upload (missing local file, Ctrl-C, closed pipe).
                crate::blob::BlobError::Io(io)
                    if io.kind() == std::io::ErrorKind::ConnectionAborted =>
                {
                    DbError::new("BIN-UPLOAD-CANCELLED", &[("detail", io.to_string())])
                }
                other => DbError::new("SRV-STORAGE", &[("detail", other.to_string())]),
            })?
    };
    let cfg = &ctx.engine.cfg;
    let lim = crate::extract::ExtractLimits {
        max_bytes: cfg.extract_max_bytes,
        timeout: cfg.extract_timeout,
        max_entries: cfg.extract_max_entries,
    };
    let meta = crate::extract::extract(
        &ctx.engine.blobs,
        &ing,
        name.as_deref(),
        level,
        &ctx.now(),
        &lim,
    );
    let model = &ctx.engine.model;
    let passages = meta
        .sentences
        .iter()
        .map(|(lang, s)| Passage {
            source: SOURCE_AUTO,
            lang: lang.tag().into(),
            position: 0,
            text: s.clone(),
            model: model.name().into(),
            version: model.version(),
            vector: model.embed(s),
        })
        .collect();
    Ok(PreparedBinary {
        ing,
        meta,
        passages,
    })
}

pub(crate) fn encode_chunk(loc: &ChunkLoc, refs: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(29);
    v.extend_from_slice(&loc.pack.to_le_bytes());
    v.extend_from_slice(&loc.offset.to_le_bytes());
    v.extend_from_slice(&loc.raw.to_le_bytes());
    v.extend_from_slice(&loc.stored.to_le_bytes());
    v.push(u8::from(loc.compressed));
    v.extend_from_slice(&refs.to_le_bytes());
    // Byte 29 (ADR-0021): backend; absent in older rows means packs.
    if loc.store != crate::blob::Store::Packs {
        v.push(loc.store.code());
    }
    v
}

pub(crate) fn decode_chunk(b: &[u8]) -> Option<(ChunkLoc, u64)> {
    let u32_at = |i: usize| {
        b.get(i..i + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
    };
    let u64_at = |i: usize| {
        b.get(i..i + 8)
            .and_then(|s| s.try_into().ok())
            .map(u64::from_le_bytes)
    };
    Some((
        ChunkLoc {
            pack: u32_at(0)?,
            offset: u64_at(4)?,
            raw: u32_at(12)?,
            stored: u32_at(16)?,
            compressed: *b.get(20)? == 1,
            store: match b.get(29) {
                None => crate::blob::Store::Packs,
                Some(c) => crate::blob::Store::from_code(*c)?,
            },
        },
        u64_at(21)?,
    ))
}

fn add_chunk_refs(
    tx: &redb::WriteTransaction,
    chunks: &[([u8; 32], ChunkLoc)],
    delta: i64,
) -> Result<(), DbError> {
    for (h, loc) in chunks {
        let (loc, refs) = tx
            .get(CHUNKS, h)?
            .and_then(|b| decode_chunk(&b))
            .unwrap_or((*loc, 0));
        let refs = (refs as i64 + delta).max(0) as u64;
        kv::put(tx, CHUNKS, h, &encode_chunk(&loc, refs))?;
    }
    Ok(())
}

/// Chunk list of a stored binary.
/// Stored binary metadata and its chunk list.
pub(crate) type BinaryEntry = (Map<String, Value>, Vec<([u8; 32], ChunkLoc)>);

pub(crate) fn binary_chunks(kv: &dyn Kv, hash_hex: &str) -> Result<Option<BinaryEntry>, DbError> {
    let Some(b) = kv::json_get::<Map<String, Value>>(kv, BINARIES, hash_hex.as_bytes())? else {
        return Ok(None);
    };
    let mut list = Vec::new();
    for h in b
        .get("chunks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(hex) = h.as_str() else { continue };
        let hash = unhex(hex).ok_or_else(|| kv::storage("bad chunk hash"))?;
        let (loc, _) = kv
            .get(CHUNKS, &hash)?
            .and_then(|b| decode_chunk(&b))
            .ok_or_else(|| kv::storage("missing chunk"))?;
        list.push((hash, loc));
    }
    Ok(Some((b, list)))
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// True when the condition reads `BINARY.<field>` paths (FR-75).
fn cond_binary_ref(c: &crate::fql::ast::Cond) -> bool {
    use crate::fql::ast::Cond;
    match c {
        Cond::Or(v) | Cond::And(v) => v.iter().any(cond_binary_ref),
        Cond::Not(x) => cond_binary_ref(x),
        Cond::Cmp(p, ..) | Cond::In(p, _) | Cond::Contains(p, _) | Cond::Exists(p) => {
            p.0.first().map(String::as_str) == Some("binary")
        }
        _ => false,
    }
}
/// Values at a condition path; `BINARY.*` reads the attachment metadata (FR-75).
fn cond_vals(
    kv: &dyn Kv,
    id: Uuid,
    d: &Map<String, Value>,
    p: &DocPath,
) -> Result<Vec<Value>, DbError> {
    if p.0.first().map(String::as_str) == Some("binary") && p.0.len() > 1 {
        let rest = DocPath(p.0[1..].to_vec());
        return Ok(binary_meta(kv, id)?
            .map(|b| doc::get_path(&b, &rest).into_iter().cloned().collect())
            .unwrap_or_default());
    }
    Ok(doc::get_path(d, p).into_iter().cloned().collect())
}

/// Attachment metadata of one record, for `BINARY.*` conditions and ordering (FR-75).
fn binary_meta(kv: &dyn Kv, id: Uuid) -> Result<Option<Map<String, Value>>, DbError> {
    let Some(hash) = kv::json_get::<Value>(kv, ATTACHMENTS, &id.into_bytes())?
        .and_then(|v| v["hash"].as_str().map(str::to_owned))
    else {
        return Ok(None);
    };
    kv::json_get::<Map<String, Value>>(kv, BINARIES, hash.as_bytes())
}

/// Keeps the per-collection `records` counter (FR-74: no O(N) record_ids scan).
fn bump_records(tx: &redb::WriteTransaction, coll: &str, delta: i64) -> Result<(), DbError> {
    if let Some(mut c) = kv::json_get::<Map<String, Value>>(tx, COLLECTIONS, coll.as_bytes())? {
        let cur = c.get("records").and_then(Value::as_u64).unwrap_or(0);
        let next = (cur as i64 + delta).max(0) as u64;
        c.insert("records".into(), json!(next));
        kv::json_put(tx, COLLECTIONS, coll.as_bytes(), &c)?;
    }
    Ok(())
}

/// Attaches a prepared binary to a record inside the transaction (FR-27, FR-37).
fn attach_binary(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    anchor: u64,
    pb: &PreparedBinary,
) -> Result<(), DbError> {
    let hash_hex = crate::blob::hex(&pb.ing.hash);
    for c in &pb.ing.chunks {
        if tx.get(CHUNKS, &c.hash)?.is_none() {
            kv::put(tx, CHUNKS, &c.hash, &encode_chunk(&c.loc, 0))?;
        }
    }
    let mut bin = kv::json_get::<Map<String, Value>>(tx, BINARIES, hash_hex.as_bytes())?
        .unwrap_or_else(|| {
            let mut m = Map::new();
            m.insert("size".into(), json!(pb.ing.size));
            m.insert("media_type".into(), json!(pb.ing.media_type));
            m.insert("stored_size".into(), json!(pb.ing.stored_size()));
            m.insert(
                "chunks".into(),
                Value::Array(
                    pb.ing
                        .chunks
                        .iter()
                        .map(|c| json!(crate::blob::hex(&c.hash)))
                        .collect(),
                ),
            );
            m.insert("refs".into(), json!(0));
            for k in ["name", "uploaded", "compression"] {
                if let Some(v) = pb.meta.doc.get(k) {
                    m.insert(k.to_owned(), v.clone());
                }
            }
            m
        });
    let refs = bin.get("refs").and_then(Value::as_u64).unwrap_or(0) + 1;
    bin.insert("refs".into(), json!(refs));
    kv::json_put(tx, BINARIES, hash_hex.as_bytes(), &bin)?;
    let list: Vec<_> = pb.ing.chunks.iter().map(|c| (c.hash, c.loc)).collect();
    add_chunk_refs(tx, &list, 1)?;
    kv::json_put(
        tx,
        ATTACHMENTS,
        &rec.into_bytes(),
        &json!({"hash": hash_hex}),
    )?;
    for p in &pb.passages {
        kv::put(
            tx,
            PASSAGES,
            &vector::passage_key(rec, p.source, &p.lang, p.position),
            &vector::encode(p),
        )?;
    }
    // G: (self)-[:HAS_BINARY]->(:Binary)-[:OF_TYPE]->(:MediaType), Binary merged by hash, MediaType by name.
    let g = KvGraph { kv: tx };
    let name = pb.meta.doc.get("name").cloned().unwrap_or(Value::Null);
    let bnode = match g
        .nodes_with_prop("Binary", "hash", &json!(hash_hex))
        .and_then(|v| v.first().copied())
    {
        Some(id) => id,
        None => {
            let id = g.next_ids().0;
            let mut props = Map::new();
            props.insert("hash".into(), json!(hash_hex));
            props.insert("size".into(), json!(pb.ing.size));
            props.insert("media_type".into(), json!(pb.ing.media_type));
            if !name.is_null() {
                props.insert("name".into(), name);
            }
            graph::put_node(
                tx,
                id,
                &cypher::NodeData {
                    labels: vec!["Binary".into()],
                    props,
                    owner: None,
                },
            )?;
            let g = KvGraph { kv: tx };
            let mt = match g
                .nodes_with_prop("MediaType", "name", &json!(pb.ing.media_type))
                .and_then(|v| v.first().copied())
            {
                Some(m) => m,
                None => {
                    let m = g.next_ids().0;
                    let mut p = Map::new();
                    p.insert("name".into(), json!(pb.ing.media_type));
                    graph::put_node(
                        tx,
                        m,
                        &cypher::NodeData {
                            labels: vec!["MediaType".into()],
                            props: p,
                            owner: None,
                        },
                    )?;
                    m
                }
            };
            let rid = KvGraph { kv: tx }.next_ids().1;
            graph::put_rel(
                tx,
                rid,
                &cypher::RelData {
                    rel_type: "OF_TYPE".into(),
                    from: id,
                    to: mt,
                    props: Map::new(),
                    owner: None,
                },
            )?;
            id
        }
    };
    let rid = KvGraph { kv: tx }.next_ids().1;
    graph::put_rel(
        tx,
        rid,
        &cypher::RelData {
            rel_type: "HAS_BINARY".into(),
            from: anchor,
            to: bnode,
            props: Map::new(),
            owner: Some(rec),
        },
    )?;
    Ok(())
}

/// Removes a record's binary and its automatic D/V/G parts (FR-40). Returns whether one existed.
fn detach_binary(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    doc: Option<&mut Map<String, Value>>,
) -> Result<bool, DbError> {
    let Some(att) = kv::json_get::<Value>(tx, ATTACHMENTS, &rec.into_bytes())? else {
        return Ok(false);
    };
    kv::del(tx, ATTACHMENTS, &rec.into_bytes())?;
    let hash_hex = att["hash"].as_str().unwrap_or_default().to_owned();
    for (k, v) in tx.scan(PASSAGES, &key(&[&rec.into_bytes()]))? {
        if vector::decode(&k, &v).is_some_and(|p| p.source == SOURCE_AUTO) {
            kv::del(tx, PASSAGES, &k)?;
        }
    }
    let (_, rels) = graph::owned(tx, rec)?;
    let g = KvGraph { kv: tx };
    let mut bnode = None;
    for rid in rels {
        if let Some(r) = g.rel(rid)
            && r.rel_type == "HAS_BINARY"
        {
            bnode = Some(r.to);
            graph::delete_rel(tx, rid)?;
        }
    }
    if let Some((mut bin, list)) = binary_chunks(tx, &hash_hex)? {
        add_chunk_refs(tx, &list, -1)?;
        let refs = bin
            .get("refs")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .saturating_sub(1);
        if refs == 0 {
            kv::del(tx, BINARIES, hash_hex.as_bytes())?;
            if let Some(b) = bnode {
                graph::collect_garbage(tx, vec![b])?;
            }
        } else {
            bin.insert("refs".into(), json!(refs));
            kv::json_put(tx, BINARIES, hash_hex.as_bytes(), &bin)?;
        }
    }
    if let Some(d) = doc {
        d.remove("_binary");
    }
    Ok(true)
}

fn write_passages(tx: &redb::WriteTransaction, rec: Uuid, ps: &[Passage]) -> Result<(), DbError> {
    for p in ps {
        kv::put(
            tx,
            PASSAGES,
            &vector::passage_key(rec, p.source, &p.lang, p.position),
            &vector::encode(p),
        )?;
    }
    Ok(())
}

fn delete_user_passages(tx: &redb::WriteTransaction, rec: Uuid) -> Result<(), DbError> {
    kv::del_prefix(tx, PASSAGES, &key(&[&rec.into_bytes(), &[SOURCE_USER]]))?;
    Ok(())
}

/// Secondary index entries of one document.
fn index_entries(
    kv: &dyn Kv,
    coll: &str,
    id: Uuid,
    d: &Map<String, Value>,
) -> Result<Vec<(Vec<u8>, String, bool)>, DbError> {
    let mut out = Vec::new();
    for (k, v) in kv.scan(INDEXES, &key(&[coll.as_bytes()]))? {
        let Some(name) = split(&k)
            .get(1)
            .map(|n| String::from_utf8_lossy(n).into_owned())
        else {
            continue;
        };
        let meta: Value = serde_json::from_slice(&v).map_err(kv::storage)?;
        let Ok(path) = DocPath::parse(meta["path"].as_str().unwrap_or_default()) else {
            continue;
        };
        let unique = meta["unique"].as_bool().unwrap_or(false);
        for val in doc::get_path(d, &path) {
            let vals: Vec<&Value> = match val {
                Value::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            for x in vals {
                if let Some(enc) = kv::sortable(x) {
                    out.push((
                        key(&[coll.as_bytes(), name.as_bytes(), &enc, &id.into_bytes()]),
                        name.clone(),
                        unique,
                    ));
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn index_put(
    tx: &redb::WriteTransaction,
    coll: &str,
    id: Uuid,
    d: &Map<String, Value>,
) -> Result<(), DbError> {
    for (k, name, unique) in index_entries(tx, coll, id, d)? {
        if unique {
            let parts = split(&k);
            let prefix = key(&parts[..3]);
            if let Some((other, _)) = tx
                .scan(IX_ENTRIES, &prefix)?
                .into_iter()
                .find(|(o, _)| *o != k)
            {
                let other_id = split(&other)
                    .get(3)
                    .and_then(|b| <[u8; 16]>::try_from(*b).ok())
                    .map(|b| Uuid::from_bytes(b).to_string())
                    .unwrap_or_default();
                return Err(DbError::new(
                    "4QL-INDEX-UNIQUE",
                    &[("name", name), ("id", other_id)],
                ));
            }
        }
        kv::put(tx, IX_ENTRIES, &k, &[])?;
    }
    Ok(())
}

fn index_del(
    tx: &redb::WriteTransaction,
    coll: &str,
    id: Uuid,
    d: &Map<String, Value>,
) -> Result<(), DbError> {
    for (k, _, _) in index_entries(tx, coll, id, d)? {
        kv::del(tx, IX_ENTRIES, &k)?;
    }
    Ok(())
}

fn write_lock<'a>(ctx: &'a Ctx<'_>) -> super::WriteHold<'a> {
    ctx.engine.write_guard()
}

fn begin(ctx: &Ctx<'_>) -> Result<redb::WriteTransaction, DbError> {
    kv::begin_write(&ctx.engine.db)
}

fn coll_level(c: &Map<String, Value>, default: Level) -> Level {
    c.get("compression")
        .and_then(Value::as_str)
        .and_then(Level::parse)
        .unwrap_or(default)
}

pub(crate) fn insert(
    ctx: &Ctx<'_>,
    coll: &str,
    records: &[RecordParts],
    mut io: Option<&mut dyn BinaryIo>,
) -> Result<Outcome, DbError> {
    let c = collection(&kv::read(&ctx.engine.db)?, coll)?;
    let level = coll_level(&c, ctx.engine.cfg.default_compression);
    struct Prepared {
        doc: Map<String, Value>,
        note: PreparedNote,
        graph: Option<(cypher::Statement, usize)>,
        no_auto: bool,
        binary: Option<PreparedBinary>,
        origin: Option<Value>,
        require: crate::fql::RequireMatch,
    }
    // Validate everything that needs no transaction first (cheap failures first, FR-03).
    let mut checked = Vec::with_capacity(records.len());
    for r in records {
        let d =
            doc::validate_user(ctx.bind(&r.doc)?, &ctx.engine.cfg.doc_limits).map_err(doc_err)?;
        let graph = r
            .graph
            .as_ref()
            .map(|g| prepare_graph(ctx, g))
            .transpose()?;
        let note = prepare_note(ctx, &r.note, r.origin.is_some())?;
        checked.push((d, note, graph));
    }
    let mut prepared = Vec::with_capacity(records.len());
    let mut upload_index = 0;
    for ((d, note, graph), r) in checked.into_iter().zip(records) {
        let binary = match &r.binary {
            Some(spec) => {
                let b = prepare_binary(ctx, &mut io, upload_index, spec, level)?;
                upload_index += 1;
                Some(b)
            }
            None => None,
        };
        prepared.push(Prepared {
            doc: d,
            note,
            graph,
            no_auto: r.no_auto,
            binary,
            origin: r.origin.clone(),
            require: r.require,
        });
    }
    let _guard = write_lock(ctx);
    let tx = begin(ctx)?;
    let note_graph = ctx.engine.cfg.note_graph && ctx.engine.cfg.derive != super::DeriveMode::Off;
    let kg_state = if note_graph {
        Some(super::kg::load_state(&tx, coll)?)
    } else {
        None
    };
    let now = ctx.now();
    let mut ids = Vec::new();
    // `title`, else `name`, of each stored document: names the rows of the insert result.
    let mut labels: Vec<Option<String>> = Vec::new();
    let mut vectors = Vec::new();
    let mut unmatched_records = 0usize;
    let mut generated_records = 0usize;
    let mut changes = Vec::new();
    for p in prepared {
        let id = crate::id::new_id();
        let anchor = graph::create_anchor(&tx, id, coll)?;
        if let Some((st, base)) = &p.graph {
            let delta = st
                .run_write(
                    &KvGraph { kv: &tx },
                    anchor,
                    id,
                    ctx.params,
                    &ctx.graph_limits(),
                )
                .map_err(|e| cypher_err(e, *base))?;
            graph::apply(&tx, &delta)?;
            if p.require.is_on() && delta.unmatched_matches > 0 {
                return Err(DbError::new("4QL-GRAPH-REQUIRED", &[]));
            }
            unmatched_records += usize::from(delta.unmatched_matches > 0);
        } else {
            generated_records += 1;
        }
        let mut d = p.doc;
        d.insert("_id".into(), json!(id.to_string()));
        d.insert("_created".into(), json!(now));
        d.insert("_updated".into(), json!(now));
        d.insert("_version".into(), json!(1));
        if let Some(o) = p.origin {
            // Never set by 4QL (ADR-0022): the record's ID in the database it came from.
            if let Some(old) = o["id"].as_str() {
                kv::json_put(
                    &tx,
                    META,
                    format!("origin:{old}").as_bytes(),
                    &id.to_string(),
                )?;
            }
            d.insert("_origin".into(), o);
        }
        let mut vecs: Vec<(Vec<f32>, String)> = p.note.passages.iter().map(indexed).collect();
        if let Some(b) = &p.binary {
            attach_binary(&tx, id, anchor, b)?;
            d.insert("_binary".into(), Value::Object(b.meta.doc.clone()));
            vecs.extend(b.passages.iter().map(indexed));
        }
        let mode = match (&p.graph, p.no_auto) {
            (None, _) => autograph::Mode::Auto,
            (Some(_), false) => autograph::Mode::Complement,
            (Some(_), true) => autograph::Mode::Off,
        };
        let promoted = super::discover::promoted_paths(&tx, ctx.engine, coll);
        super::derive_admin::observe(&tx, coll, &d)?;
        let secret = super::derive_admin::quarantined(&tx, coll)?;
        let opts = autograph::Opts {
            mode,
            promoted: &promoted,
            secret: &secret,
            kg: kg_state.as_ref(),
            note_graph,
        };
        autograph::run(&tx, id, anchor, coll, &d, &p.note.text, &opts)?;
        index_put(&tx, coll, id, &d)?;
        kv::json_put(&tx, RECORDS, &rec_key(coll, id), &d)?;
        if ctx.engine.cfg.guard.is_some() {
            changes.push(Change {
                collection: coll.to_owned(),
                id,
                before: None,
                after: Some(d.clone()),
            });
        }
        bump_records(&tx, coll, 1)?;
        super::derive::enqueue(&tx, ctx.engine.cfg.derive, coll, id, "insert")?;
        kv::put(&tx, RECORD_COLL, &id.into_bytes(), coll.as_bytes())?;
        kv::put(&tx, NOTES, &id.into_bytes(), p.note.text.as_bytes())?;
        write_passages(&tx, id, &p.note.passages)?;
        super::evidence::record_written(&tx, ctx.engine, coll, id, &d)?;
        labels.push(label_of(&d));
        ids.push(id);
        vectors.push((id, vecs));
    }
    ctx.engine.guard(&tx, &changes)?;
    let epoch = vector::bump_epoch(&tx, coll)?;
    ctx.engine.commit_deferred(tx)?;
    for (id, v) in &vectors {
        ctx.engine.vectors.add(coll, *id, v, epoch);
    }
    let n = ids.len() as u64;
    let mut out = Outcome::new(ctx.verbosity).count("inserted", n).summary(
        "summary.inserted",
        &[("count", n.to_string()), ("collection", coll.into())],
    );
    if unmatched_records > 0 {
        out.warn(
            "4QL-GRAPH-NO-MATCH",
            &[("count", unmatched_records.to_string())],
        );
    }
    if generated_records > 0 {
        out.warn(
            "4QL-GRAPH-GENERATED",
            &[("count", generated_records.to_string())],
        );
    }
    out.ids = ids.iter().map(Uuid::to_string).collect();
    let labeled = labels.iter().any(Option::is_some);
    out.columns = if labeled {
        vec!["id".into(), "label".into()]
    } else {
        vec!["id".into()]
    };
    out.rows = out
        .ids
        .iter()
        .zip(&labels)
        .map(|(i, l)| match (labeled, l) {
            (true, l) => obj(json!({"id": i, "label": l})),
            (false, _) => obj(json!({"id": i})),
        })
        .collect();
    Ok(out)
}

/// Recomputes the generated part of a record's graph after its document, note or graph changed
/// (FR-105). A record stored without the marker (`_graph`) is left as it is.
#[allow(
    clippy::too_many_arguments,
    reason = "the transaction, the record and the per-statement state the generator reads"
)]
pub(crate) fn refresh_generated(
    tx: &redb::WriteTransaction,
    id: Uuid,
    coll: &str,
    d: &Map<String, Value>,
    note: Option<&PreparedNote>,
    // `Some(no_auto)` when the GRAPH part was replaced by this statement.
    graph_part: Option<bool>,
    e: &super::Engine,
    kg_state: Option<&super::kg::KgState>,
) -> Result<(), DbError> {
    let Some(anchor) = graph::anchor_of(tx, id)? else {
        return Ok(());
    };
    let how = KvGraph { kv: tx }.node(anchor).and_then(|n| {
        n.props
            .get("_graph")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let mode = if let Some(no_auto) = graph_part {
        if no_auto {
            autograph::Mode::Off
        } else {
            autograph::Mode::Complement
        }
    } else {
        match how.as_deref() {
            Some("auto") => autograph::Mode::Auto,
            Some("user+auto") => autograph::Mode::Complement,
            _ => return Ok(()),
        }
    };
    let text = match note {
        Some(n) => n.text.clone(),
        None => tx
            .get(NOTES, &id.into_bytes())?
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default(),
    };
    let promoted = super::discover::promoted_paths(tx, e, coll);
    let secret = super::derive_admin::quarantined(tx, coll)?;
    let opts = autograph::Opts {
        mode,
        promoted: &promoted,
        secret: &secret,
        kg: kg_state,
        note_graph: kg_state.is_some(),
    };
    autograph::run(tx, id, anchor, coll, d, &text, &opts)
}

/// The string under `title`, else under `name`, in a document.
pub(crate) fn label_of(d: &Map<String, Value>) -> Option<String> {
    ["title", "name"]
        .iter()
        .find_map(|k| d.get(*k).and_then(Value::as_str))
        .map(str::to_owned)
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// A condition with parameters bound, NOTE NEAR scores computed and GRAPH patterns parsed.
enum Compiled {
    Or(Vec<Compiled>),
    And(Vec<Compiled>),
    Not(Box<Compiled>),
    Cmp(DocPath, CmpOp, Value),
    In(DocPath, Vec<Value>),
    Contains(DocPath, Value),
    Exists(DocPath),
    Near(usize),
    Graph(cypher::Statement, Option<super::layered::Layer>),
    Id(Uuid),
}

pub(super) struct Query {
    cond: Option<Compiled>,
    near: Vec<HashMap<Uuid, f32>>,
    plan: Vec<Value>,
    candidates: Option<Vec<Uuid>>,
}

fn compile(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    c: &Cond,
    outer: &[&Cond],
    near: &mut Vec<HashMap<Uuid, f32>>,
    plan: &mut Vec<Value>,
) -> Result<Compiled, DbError> {
    Ok(match c {
        Cond::Or(v) => Compiled::Or(
            v.iter()
                .map(|x| compile(ctx, kv, coll, x, outer, near, plan))
                .collect::<Result<_, _>>()?,
        ),
        Cond::And(v) => {
            // What every record of this conjunction satisfies, for the `NOTE NEAR` inside it.
            let outer: Vec<&Cond> = outer
                .iter()
                .copied()
                .chain(v.iter().filter(|x| !has_near(x)))
                .collect();
            Compiled::And(
                v.iter()
                    .map(|x| compile(ctx, kv, coll, x, &outer, near, plan))
                    .collect::<Result<_, _>>()?,
            )
        }
        Cond::Not(x) => Compiled::Not(Box::new(compile(ctx, kv, coll, x, outer, near, plan)?)),
        Cond::Cmp(p, op, a) => Compiled::Cmp(p.clone(), *op, ctx.bind(a)?),
        Cond::In(p, v) => Compiled::In(
            p.clone(),
            v.iter().map(|a| ctx.bind(a)).collect::<Result<_, _>>()?,
        ),
        Cond::Contains(p, a) => Compiled::Contains(p.clone(), ctx.bind(a)?),
        Cond::Exists(p) => Compiled::Exists(p.clone()),
        Cond::IdEq(a) => Compiled::Id(parse_id(&ctx.bind_str(a)?)?),
        // Only a JOIN reads them, after splitting WHERE by alias (FR-135).
        Cond::Joined { alias, .. } => {
            return Err(DbError::new("4QL-JOIN-WHERE", &[("name", alias.clone())]));
        }
        Cond::Near {
            text,
            mode,
            min_score,
            top,
        } => {
            let q = ctx.bind_str(text)?;
            let min = match min_score {
                Some(a) => ctx.bind(a)?.as_f64().ok_or_else(|| {
                    DbError::new(
                        "4QL-VALUE",
                        &[("detail", "MIN SCORE must be a number".into())],
                    )
                })? as f32,
                None => f32::MIN,
            };
            let k = match top {
                Some(a) => ctx.bind_u64(a)? as usize,
                None => 100,
            };
            let started = std::time::Instant::now();
            let qv = ctx.engine.model.embed(&q);
            let allow = if outer.is_empty() {
                None
            } else {
                Some(satisfying(ctx, kv, coll, outer, plan)?)
            };
            let hits = ctx.engine.vectors.search(
                coll,
                kv,
                *mode,
                &q,
                &qv,
                k,
                min,
                allow.as_ref(),
                &|| ctx.cancelled(),
            )?;
            let method = ctx
                .engine
                .index_status(coll)
                .unwrap_or_else(|| "exact".into());
            if *mode != NearMode::Lexical {
                plan.push(json!({"step": "vector_search", "mode": mode.name(), "method": method, "query": q, "top": k, "min_score": if min == f32::MIN { Value::Null } else { json!(min) }, "hits": hits.len(), "ms": started.elapsed().as_secs_f64() * 1e3}));
            }
            if *mode != NearMode::Vector {
                plan.push(json!({"step": "lexical_search", "mode": mode.name()}));
            }
            near.push(hits.into_iter().collect());
            Compiled::Near(near.len() - 1)
        }
        Cond::GraphMatch {
            pattern,
            offset,
            derived,
        } => {
            let src = format!("MATCH {pattern} RETURN 1 LIMIT 1");
            let st = cypher::parse(&src, cypher::Mode::Read)
                .map_err(|e| cypher_err(e, offset.saturating_sub(6)))?;
            let layer = if *derived {
                if ctx.engine.cfg.derive == super::DeriveMode::Off {
                    return Err(DbError::new("DRV-DISABLED", &[]));
                }
                Some(super::layered::build(kv)?)
            } else {
                None
            };
            Compiled::Graph(st, layer)
        }
    })
}

/// Whether a condition holds a `NOTE NEAR`.
fn has_near(c: &Cond) -> bool {
    match c {
        Cond::Near { .. } => true,
        Cond::And(v) | Cond::Or(v) => v.iter().any(has_near),
        Cond::Not(x) => has_near(x),
        _ => false,
    }
}

/// Records satisfying every condition (none of them a `NOTE NEAR`), by index when one serves.
fn satisfying(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    conds: &[&Cond],
    plan: &mut Vec<Value>,
) -> Result<HashSet<Uuid>, DbError> {
    let all = Cond::And(conds.iter().map(|c| (*c).clone()).collect());
    let q = build_query(ctx, kv, coll, Some(&all))?;
    let ids: HashSet<Uuid> = matching(ctx, kv, coll, &q)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    plan.push(json!({"step": "prefilter", "est_rows": ids.len(), "est_cost": ids.len()}));
    Ok(ids)
}

/// Picks the candidate set from a top-level conjunct: ID, then NOTE NEAR, then an index, else a scan.
fn access_path(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    c: &Compiled,
    near: &[HashMap<Uuid, f32>],
    plan: &mut Vec<Value>,
) -> Result<Option<Vec<Uuid>>, DbError> {
    let conj: Vec<&Compiled> = match c {
        Compiled::And(v) => v.iter().collect(),
        other => vec![other],
    };
    if let Some(Compiled::Id(id)) = conj.iter().find(|x| matches!(x, Compiled::Id(_))) {
        plan.push(json!({"step": "id_lookup", "id": id.to_string(), "est_rows": 1, "est_cost": 1}));
        return Ok(Some(vec![*id]));
    }
    if let Some(Compiled::Near(i)) = conj.iter().find(|x| matches!(x, Compiled::Near(_))) {
        let ids: Vec<Uuid> = near[*i].keys().copied().collect();
        plan.push(json!({"step": "candidates_from_vector_search", "est_rows": ids.len(), "est_cost": ids.len()}));
        return Ok(Some(ids));
    }
    for x in conj {
        if let Compiled::Cmp(path, op, v) = x
            && *op != CmpOp::Ne
            && let Some(name) = index_on(kv, coll, path)?
            && let Some(enc) = kv::sortable(v)
        {
            // Equality reads only the entries of that value (the key holds the whole value
            // segment). A range still walks the index: the length prefix of each segment does
            // not keep values in order.
            let prefix = match op {
                CmpOp::Eq => key(&[coll.as_bytes(), name.as_bytes(), &enc]),
                _ => key(&[coll.as_bytes(), name.as_bytes()]),
            };
            let mut ids = Vec::new();
            for k in kv.scan_keys(IX_ENTRIES, &prefix)? {
                let parts = split(&k);
                let (Some(val), Some(idb)) = (parts.get(2), parts.get(3)) else {
                    continue;
                };
                let ok = match op {
                    CmpOp::Eq => *val == enc.as_slice(),
                    CmpOp::Lt => *val < enc.as_slice() && val.first() == enc.first(),
                    CmpOp::Le => *val <= enc.as_slice() && val.first() == enc.first(),
                    CmpOp::Gt => *val > enc.as_slice() && val.first() == enc.first(),
                    CmpOp::Ge => *val >= enc.as_slice() && val.first() == enc.first(),
                    CmpOp::Ne => false,
                };
                if ok && let Ok(b) = <[u8; 16]>::try_from(*idb) {
                    ids.push(Uuid::from_bytes(b));
                }
            }
            ids.sort();
            ids.dedup();
            plan.push(json!({"step": "index_lookup", "index": name, "path": path.as_string(), "est_rows": ids.len(), "est_cost": ids.len()}));
            return Ok(Some(ids));
        }
    }
    let _ = ctx;
    Ok(None)
}

fn index_on(kv: &dyn Kv, coll: &str, path: &DocPath) -> Result<Option<String>, DbError> {
    for (k, v) in kv.scan(INDEXES, &key(&[coll.as_bytes()]))? {
        let meta: Value = serde_json::from_slice(&v).map_err(kv::storage)?;
        if meta["path"].as_str() == Some(path.as_string().as_str()) {
            return Ok(split(&k)
                .get(1)
                .map(|n| String::from_utf8_lossy(n).into_owned()));
        }
    }
    Ok(None)
}

/// Orders two JSON values the way `ORDER BY` does (`None` when not comparable).
pub fn cmp_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64()?.partial_cmp(&y.as_f64()?),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Null, Value::Null) => Some(std::cmp::Ordering::Equal),
        _ => None,
    }
}

pub(crate) fn eq_values(a: &Value, b: &Value) -> bool {
    cmp_values(a, b) == Some(std::cmp::Ordering::Equal) || a == b
}

fn eval(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    c: &Compiled,
    id: Uuid,
    d: &Map<String, Value>,
    near: &[HashMap<Uuid, f32>],
) -> Result<bool, DbError> {
    use std::cmp::Ordering::*;
    Ok(match c {
        Compiled::Or(v) => {
            for x in v {
                if eval(ctx, kv, x, id, d, near)? {
                    return Ok(true);
                }
            }
            false
        }
        Compiled::And(v) => {
            for x in v {
                if !eval(ctx, kv, x, id, d, near)? {
                    return Ok(false);
                }
            }
            true
        }
        Compiled::Not(x) => !eval(ctx, kv, x, id, d, near)?,
        Compiled::Cmp(p, op, want) => {
            let vals = cond_vals(kv, id, d, p)?;
            let hit = |v: &Value| match op {
                CmpOp::Eq => eq_values(v, want),
                CmpOp::Ne => !eq_values(v, want),
                CmpOp::Lt => cmp_values(v, want) == Some(Less),
                CmpOp::Le => matches!(cmp_values(v, want), Some(Less | Equal)),
                CmpOp::Gt => cmp_values(v, want) == Some(Greater),
                CmpOp::Ge => matches!(cmp_values(v, want), Some(Greater | Equal)),
            };
            match op {
                CmpOp::Ne => vals.iter().all(&hit),
                CmpOp::Eq if want.is_null() => vals.is_empty() || vals.iter().any(&hit),
                _ => vals
                    .iter()
                    .any(|v| hit(v) || matches!(v, Value::Array(a) if a.iter().any(&hit))),
            }
        }
        Compiled::In(p, list) => cond_vals(kv, id, d, p)?.iter().any(|v| {
            let items: Vec<&Value> = match v {
                Value::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            items.iter().any(|x| list.iter().any(|w| eq_values(x, w)))
        }),
        Compiled::Contains(p, want) => cond_vals(kv, id, d, p)?.iter().any(|v| match (v, want) {
            (Value::Array(a), w) => a.iter().any(|x| eq_values(x, w)),
            (Value::String(s), Value::String(w)) => s.contains(w.as_str()),
            _ => false,
        }),
        Compiled::Exists(p) => !cond_vals(kv, id, d, p)?.is_empty(),
        Compiled::Near(i) => near[*i].contains_key(&id),
        Compiled::Id(x) => *x == id,
        Compiled::Graph(st, layer) => {
            let Some(anchor) = graph::anchor_of(kv, id)? else {
                return Ok(false);
            };
            let stored = KvGraph { kv };
            let (anchor_id, limits) = (Some(anchor), ctx.graph_limits());
            let t = match layer {
                Some(layer) => st.run_read(
                    &super::layered::Layered {
                        base: stored,
                        layer,
                    },
                    anchor_id,
                    ctx.params,
                    &limits,
                ),
                None => st.run_read(&stored, anchor_id, ctx.params, &limits),
            }
            .map_err(|e| cypher_err(e, 0))?;
            !t.rows.is_empty()
        }
    })
}

pub(super) fn build_query(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    filter: Option<&Cond>,
) -> Result<Query, DbError> {
    let mut near = Vec::new();
    let mut plan = Vec::new();
    let cond = filter
        .map(|c| compile(ctx, kv, coll, c, &[], &mut near, &mut plan))
        .transpose()?;
    let candidates = match &cond {
        Some(c) => access_path(ctx, kv, coll, c, &near, &mut plan)?,
        None => None,
    };
    if candidates.is_none() {
        let rows = collection(kv, coll)?
            .get("records")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        plan.push(json!({"step": "collection_scan", "collection": coll, "est_rows": rows, "est_cost": rows}));
    }
    if cond.is_some() {
        plan.push(json!({"step": "filter"}));
    }
    Ok(Query {
        cond,
        near,
        plan,
        candidates,
    })
}

/// Records a full scan may read before it is worth suggesting an index (F3.6).
const HINT_MIN_SCAN: u64 = 1000;

/// The first field of the filter that an index could serve, when the query scans a big
/// collection instead (`4QL-HINT-INDEX`).
fn scan_hint(
    kv: &dyn Kv,
    coll: &str,
    filter: Option<&Cond>,
    q: &Query,
) -> Result<Option<(String, u64)>, DbError> {
    fn first_path(c: &Cond) -> Option<String> {
        match c {
            Cond::Cmp(p, _, _) | Cond::In(p, _) => Some(p.as_string()),
            Cond::And(v) | Cond::Or(v) => v.iter().find_map(first_path),
            _ => None,
        }
    }
    if q.candidates.is_some() || !q.near.is_empty() {
        return Ok(None);
    }
    let rows = collection(kv, coll)?
        .get("records")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(filter
        .and_then(first_path)
        .filter(|p| !p.starts_with('_') && rows >= HINT_MIN_SCAN)
        .map(|p| (p, rows)))
}

/// Records matching a query, with their documents.
pub(super) type Hits = Vec<(Uuid, Map<String, Value>)>;

/// Records among `ids` that satisfy `cond`, with their documents: the condition is read only
/// on these records (a JOIN side, FR-135).
pub(super) fn filter_ids(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    cond: Option<&Cond>,
    ids: Vec<Uuid>,
) -> Result<Hits, DbError> {
    let mut q = build_query(ctx, kv, coll, cond)?;
    q.candidates = Some(match q.candidates.take() {
        Some(c) => {
            let keep: HashSet<Uuid> = ids.into_iter().collect();
            c.into_iter().filter(|i| keep.contains(i)).collect()
        }
        None => ids,
    });
    matching(ctx, kv, coll, &q)
}

pub(super) fn matching(ctx: &Ctx<'_>, kv: &dyn Kv, coll: &str, q: &Query) -> Result<Hits, DbError> {
    let ids = match &q.candidates {
        Some(c) => c.clone(),
        None => record_ids(kv, coll)?,
    };
    let mut out = Vec::new();
    for id in ids {
        if ctx.cancelled() {
            return Err(DbError::new(
                "SRV-TIMEOUT",
                &[("limit", "cancelled".into())],
            ));
        }
        let Some(d) = load_doc(kv, coll, id)? else {
            continue;
        };
        let ok = match &q.cond {
            Some(c) => eval(ctx, kv, c, id, &d, &q.near)?,
            None => true,
        };
        if ok {
            out.push((id, d));
        }
    }
    Ok(out)
}

fn score_of(q: &Query, id: Uuid) -> Option<f32> {
    q.near
        .iter()
        .filter_map(|m| m.get(&id).copied())
        .reduce(f32::max)
}

fn proj_name(p: &Projection) -> String {
    match p {
        Projection::Path(path) => format!("DOC.{}", path.as_string()),
        Projection::Doc => "DOC".into(),
        Projection::Note => "NOTE".into(),
        Projection::NotePassages => "NOTE.passages".into(),
        Projection::Graph => "GRAPH".into(),
        Projection::Score => "SCORE".into(),
        Projection::Collection => "collection".into(),
        Projection::Owner => "owner".into(),
        Projection::Id => "id".into(),
        Projection::Binary(None) => "BINARY".into(),
        Projection::Binary(Some(f)) => format!("BINARY.{f}"),
        Projection::Joined(a, p) => format!("{a}.{}", proj_name(p)),
    }
}

fn note_value(kv: &dyn Kv, id: Uuid) -> Result<Value, DbError> {
    let text = kv
        .get(NOTES, &id.into_bytes())?
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let passages: Vec<Value> = vector::passages_of(kv, id)?
        .into_iter()
        .map(|p| {
            json!({"position": p.position, "source": if p.source == SOURCE_USER { "user" } else { "auto" }, "language": if p.lang.is_empty() { Value::Null } else { json!(p.lang) }, "text": p.text, "model": p.model, "model_version": p.version})
        })
        .collect();
    Ok(json!({"text": text, "passages": passages}))
}

/// D as shown in a row: the row already carries the record ID (ADR-0030).
fn shown_doc(d: &Map<String, Value>) -> Value {
    let rest = d.iter().filter(|(k, _)| *k != "_id");
    Value::Object(rest.map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Value of one `RETURN` projection (FR-49).
fn projection_value(
    kv: &dyn Kv,
    id: Uuid,
    d: &Map<String, Value>,
    p: &Projection,
    score_json: &Value,
    coll: &str,
) -> Result<Value, DbError> {
    Ok(match p {
        Projection::Path(path) => match doc::get_path(d, path).as_slice() {
            [] => Value::Null,
            [one] => (*one).clone(),
            many => Value::Array(many.iter().map(|v| (*v).clone()).collect()),
        },
        Projection::Doc => shown_doc(d),
        Projection::Note => note_value(kv, id)?["text"].take(),
        Projection::NotePassages => note_value(kv, id)?["passages"].take(),
        Projection::Graph => graph::describe_owned(kv, id)?,
        Projection::Score => score_json.clone(),
        Projection::Id => json!(id.to_string()),
        Projection::Collection => json!(coll),
        Projection::Owner | Projection::Joined(..) => Value::Null,
        Projection::Binary(None) => d.get("_binary").cloned().unwrap_or(Value::Null),
        Projection::Binary(Some(f)) => d
            .get("_binary")
            .and_then(|b| b.get(f))
            .cloned()
            .unwrap_or(Value::Null),
    })
}

/// Builds the output row of a record for the verbosity and projections (FR-49).
/// `RETURN` always projects the requested columns; only without `RETURN` do `full` and
/// `debug` return every part of the record.
pub(super) fn row(
    kv: &dyn Kv,
    id: Uuid,
    d: &Map<String, Value>,
    ret: &[Projection],
    score: Option<f32>,
    verbosity: Verbosity,
    coll: &str,
) -> Result<Map<String, Value>, DbError> {
    let mut r = Map::new();
    let score_json = score.map_or(Value::Null, |s| {
        json!((s as f64 * 10_000.0).round() / 10_000.0)
    });
    match verbosity {
        _ if !ret.is_empty() => {
            for p in ret {
                let v = projection_value(kv, id, d, p, &score_json, coll)?;
                r.insert(proj_name(p), v);
            }
        }
        Verbosity::Quiet => {
            r.insert("id".into(), json!(id.to_string()));
        }
        Verbosity::Brief => {
            r.insert("id".into(), json!(id.to_string()));
            r.insert("doc".into(), shown_doc(d));
            if score.is_some() {
                r.insert("score".into(), score_json);
            }
        }
        Verbosity::Full | Verbosity::Debug => {
            r.insert("id".into(), json!(id.to_string()));
            r.insert("doc".into(), shown_doc(d));
            r.insert("note".into(), note_value(kv, id)?);
            r.insert("graph".into(), graph::describe_owned(kv, id)?);
            r.insert(
                "binary".into(),
                d.get("_binary").cloned().unwrap_or(Value::Null),
            );
            r.insert("score".into(), score_json);
        }
    }
    Ok(r)
}

fn columns(ret: &[Projection], verbosity: Verbosity, scored: Scored) -> Vec<String> {
    match verbosity {
        _ if !ret.is_empty() => ret.iter().map(proj_name).collect(),
        Verbosity::Quiet => vec!["id".into()],
        Verbosity::Brief if scored.is_on() => vec!["id".into(), "doc".into(), "score".into()],
        Verbosity::Brief => vec!["id".into(), "doc".into()],
        _ => ["id", "doc", "note", "graph", "binary", "score"]
            .map(String::from)
            .to_vec(),
    }
}

pub(crate) fn find(ctx: &Ctx<'_>, f: &Find) -> Result<Outcome, DbError> {
    find_matched(ctx, f).map(|(o, _)| o)
}

/// FIND, and the records the JOINs matched for the returned rows (for `PROVE FIND`, FR-139).
pub(crate) fn find_matched(
    ctx: &Ctx<'_>,
    f: &Find,
) -> Result<(Outcome, Vec<(String, Uuid)>), DbError> {
    let before = ctx.engine.write_gen();
    let kv = kv::read(&ctx.engine.db)?;
    // The snapshot is the state at `before` when no writer started meanwhile (ADR-0050).
    let generation =
        (before.is_multiple_of(2) && ctx.engine.write_gen() == before).then_some(before);
    let colls = resolve_scope(ctx, &kv, &f.scope)?;
    if f.scope.is_multi() {
        return Ok((find_multi(ctx, &kv, f, &colls)?, Vec::new()));
    }
    let coll: &str = colls.first().map(String::as_str).unwrap_or_default();
    collection(&kv, coll)?;
    let started = std::time::Instant::now();
    let split = f
        .join
        .as_ref()
        .map(|_| super::join::split(f.filter.as_ref()));
    let filter = match &split {
        Some(s) => s.root.as_ref(),
        None => f.filter.as_ref(),
    };
    let q = build_query(ctx, &kv, coll, filter)?;
    let scan_hint = scan_hint(&kv, coll, filter, &q)?;
    let mut hits = matching(ctx, &kv, coll, &q)?;
    let joined = match (&f.join, &split) {
        (Some(j), Some(s)) => Some(super::join::run(
            ctx, &kv, coll, j, &s.sides, &mut hits, false, generation,
        )?),
        _ => None,
    };
    // The root's own projections; with only joined ones the root shows its ID.
    let mut ret: Vec<Projection> = f
        .ret
        .iter()
        .filter(|p| !matches!(p, Projection::Joined(..)))
        .cloned()
        .collect();
    if ret.is_empty() && !f.ret.is_empty() {
        ret.push(Projection::Id);
    }
    let binary_ref = matches!(&f.filter, Some(c) if cond_binary_ref(c))
        || f.order.iter().any(|(k, _)| {
            matches!(k, OrderKey::Path(p) if p.0.first().map(String::as_str) == Some("binary"))
        });
    if binary_ref {
        for h in &mut hits {
            if let Some(b) = binary_meta(&kv, h.0)? {
                h.1.insert("binary".into(), Value::Object(b));
            }
        }
    }
    let has_near = !q.near.is_empty();
    if f.order.is_empty() {
        if has_near {
            hits.sort_by(|a, b| {
                score_of(&q, b.0)
                    .unwrap_or(f32::MIN)
                    .total_cmp(&score_of(&q, a.0).unwrap_or(f32::MIN))
                    .then(a.0.cmp(&b.0))
            });
        } else {
            hits.sort_by_key(|h| h.0);
        }
    } else {
        hits.sort_by(|a, b| {
            for (k, desc) in &f.order {
                let o = match k {
                    OrderKey::Score => score_of(&q, a.0)
                        .unwrap_or(f32::MIN)
                        .total_cmp(&score_of(&q, b.0).unwrap_or(f32::MIN)),
                    OrderKey::Id => a.0.cmp(&b.0),
                    OrderKey::Path(p) => {
                        let (x, y) = (
                            doc::get_path(&a.1, p).first().copied().cloned(),
                            doc::get_path(&b.1, p).first().copied().cloned(),
                        );
                        match (x, y) {
                            (Some(x), Some(y)) => {
                                cmp_values(&x, &y).unwrap_or(std::cmp::Ordering::Equal)
                            }
                            (Some(_), None) => std::cmp::Ordering::Less,
                            (None, Some(_)) => std::cmp::Ordering::Greater,
                            (None, None) => std::cmp::Ordering::Equal,
                        }
                    }
                };
                let o = if *desc { o.reverse() } else { o };
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            a.0.cmp(&b.0)
        });
    }
    let matched = hits.len() as u64;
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
    let page: Vec<_> = hits.into_iter().skip(skip).take(limit).collect();
    if page.len() > ctx.engine.cfg.max_result_rows {
        return Err(DbError::new(
            "SRV-RESULT-LIMIT",
            &[("limit", ctx.engine.cfg.max_result_rows.to_string())],
        ));
    }
    let mut out = Outcome::new(ctx.verbosity)
        .count("matched", matched)
        .count("returned", page.len() as u64);
    out.record_rows = true;
    if let Some((path, rows)) = scan_hint {
        out.warn(
            "4QL-HINT-INDEX",
            &[
                ("collection", coll.to_owned()),
                ("path", path),
                ("count", rows.to_string()),
            ],
        );
    }
    out.columns = columns(&ret, ctx.verbosity, has_near.into());
    if let Some(j) = &joined {
        out.columns.extend(j.columns(&f.ret));
        for (code, args) in &j.warnings {
            out.warn(code, args);
        }
    }
    let mut matched_records = Vec::new();
    for (id, d) in &page {
        let mut r = row(&kv, *id, d, &ret, score_of(&q, *id), ctx.verbosity, coll)?;
        if let Some(j) = &joined {
            j.extend_row(&kv, *id, &mut r, &f.ret, ctx.verbosity)?;
            matched_records.extend(j.matched(*id));
        }
        out.rows.push(r);
        out.ids.push(id.to_string());
    }
    let mut summary = vec![
        ("count", matched.to_string()),
        ("collection", coll.to_owned()),
    ];
    if let (true, Some((id, d))) = (has_near, page.first()) {
        let name = d
            .get("title")
            .or_else(|| d.get("name"))
            .and_then(Value::as_str)
            .map_or_else(|| id.to_string(), str::to_owned);
        summary.push(("best_name", name));
        summary.push((
            "best_score",
            format!("{:.2}", score_of(&q, *id).unwrap_or(0.0)),
        ));
    }
    out.summary = Some(super::MsgRef::new("summary.found", &summary));
    if ctx.verbosity == Verbosity::Debug {
        let mut steps = q.plan;
        steps.extend(joined.map(|j| j.plan).unwrap_or_default());
        out.plan = Some(json!({"steps": steps, "total_ms": started.elapsed().as_secs_f64() * 1e3}));
    }
    Ok((out, matched_records))
}

pub(crate) fn plan_find(ctx: &Ctx<'_>, f: &Find) -> Result<Value, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let colls = resolve_scope(ctx, &kv, &f.scope)?;
    if f.scope.is_multi() {
        let mut collections = Vec::new();
        for c in &colls {
            let q = build_query(ctx, &kv, c, f.filter.as_ref())?;
            collections.push(json!({
                "collection": c,
                "method": ctx.engine.index_status(c).unwrap_or_else(|| "exact".into()),
                "steps": q.plan
            }));
        }
        return Ok(json!({"scope": scope_desc(&f.scope), "collections": collections}));
    }
    let coll: &str = colls.first().map(String::as_str).unwrap_or_default();
    collection(&kv, coll)?;
    let Some(spec) = &f.join else {
        let q = build_query(ctx, &kv, coll, f.filter.as_ref())?;
        return Ok(json!({"collection": coll, "steps": q.plan}));
    };
    let split = super::join::split(f.filter.as_ref());
    let mut steps = build_query(ctx, &kv, coll, split.root.as_ref())?.plan;
    for j in &spec.joins {
        collection(&kv, &j.collection)?;
        let side = build_query(ctx, &kv, &j.collection, split.sides.get(&j.alias))?;
        steps.extend(side.plan);
        let mode = match j.using {
            crate::fql::JoinUsing::Exact => "normalized",
            crate::fql::JoinUsing::Fuzzy => "fuzzy",
            crate::fql::JoinUsing::Near => "near",
        };
        steps.push(json!({"step": "join", "alias": j.alias, "collection": j.collection, "left": j.left,
            "on": if j.on.is_empty() { "masks" } else { "explicit" }, "mode": mode, "strategy": "hash_join"}));
    }
    Ok(json!({"collection": coll, "steps": steps}))
}

pub(crate) fn get(
    ctx: &Ctx<'_>,
    coll: &str,
    id: &Arg,
    ret: &[Projection],
) -> Result<Outcome, DbError> {
    let id = parse_id(&ctx.bind_str(id)?)?;
    let kv = kv::read(&ctx.engine.db)?;
    collection(&kv, coll)?;
    let mut out = Outcome::new(ctx.verbosity);
    out.record_rows = true;
    out.columns = columns(ret, ctx.verbosity, Scored::No);
    match load_doc(&kv, coll, id)? {
        Some(d) => {
            out.rows
                .push(row(&kv, id, &d, ret, None, ctx.verbosity, coll)?);
            out.ids.push(id.to_string());
            Ok(out.count("returned", 1).summary(
                "summary.got",
                &[("count", "1".into()), ("collection", coll.into())],
            ))
        }
        None => {
            out.warn(
                "REC-NOT-FOUND",
                &[("id", id.to_string()), ("collection", coll.into())],
            );
            Ok(out.count("returned", 0).summary(
                "summary.got",
                &[("count", "0".into()), ("collection", coll.into())],
            ))
        }
    }
}

/// Selects the target records of UPDATE/DELETE.
fn select(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    target: &Target,
    join: Option<&JoinSpec>,
    out: &mut Outcome,
) -> Result<Vec<Uuid>, DbError> {
    if let Some(spec) = join {
        // FR-138: the roots the joins keep; only they change.
        let split = super::join::split(match target {
            Target::Where(c) => Some(c),
            _ => None,
        });
        let id_cond = match target {
            Target::Id(a) => Some(Cond::IdEq(a.clone())),
            _ => None,
        };
        let q = build_query(ctx, kv, coll, id_cond.as_ref().or(split.root.as_ref()))?;
        let mut hits = matching(ctx, kv, coll, &q)?;
        // A write reads its own snapshot, never a cached index.
        let j = super::join::run(ctx, kv, coll, spec, &split.sides, &mut hits, true, None)?;
        for (code, args) in &j.warnings {
            if !out.warnings.iter().any(|w| w.code == *code) {
                out.warn(code, args);
            }
        }
        return Ok(hits.into_iter().map(|(id, _)| id).collect());
    }
    Ok(match target {
        Target::All => record_ids(kv, coll)?,
        Target::Id(a) => {
            let id = parse_id(&ctx.bind_str(a)?)?;
            if load_doc(kv, coll, id)?.is_some() {
                vec![id]
            } else {
                out.warn(
                    "REC-NOT-FOUND",
                    &[("id", id.to_string()), ("collection", coll.into())],
                );
                Vec::new()
            }
        }
        Target::Where(c) => {
            let q = build_query(ctx, kv, coll, Some(c))?;
            matching(ctx, kv, coll, &q)?
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        }
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "one function per statement: scope, guard, actions, bounds and io are distinct inputs"
)] // one fn = one statement: scope, guard, actions, bounds, io
pub(crate) fn update(
    ctx: &Ctx<'_>,
    scope: &Scope,
    target: &Target,
    if_version: Option<&Arg>,
    expect: Option<&Arg>,
    max: Option<&Arg>,
    actions: &[UpdateAction],
    join: Option<&JoinSpec>,
    mut io: Option<&mut dyn BinaryIo>,
) -> Result<Outcome, DbError> {
    let mut out = Outcome::new(ctx.verbosity);
    let rkv = kv::read(&ctx.engine.db)?;
    let colls = resolve_scope(ctx, &rkv, scope)?;
    let multi = scope.is_multi();
    // A join also selects many records by others: it is bounded and needs EXPECT (FR-138).
    let gated = multi || join.is_some();
    if multi {
        if !matches!(target, Target::Where(_)) {
            return Err(DbError::new(
                "4QL-UNSAFE-UPDATE",
                &[("scope", scope_desc(scope))],
            ));
        }
        for a in actions {
            match a {
                UpdateAction::Binary(_) => {
                    return Err(DbError::new(
                        "4QL-SCOPE-STREAM",
                        &[("statement", "UPDATE".into())],
                    ));
                }
                UpdateAction::Set(p, _) | UpdateAction::Unset(p) if p.0[0].starts_with('_') => {
                    return Err(DbError::new(
                        "4QL-DOC-RESERVED-KEY",
                        &[("name", p.0[0].clone())],
                    ));
                }
                _ => {}
            }
        }
    }
    let level = if multi {
        ctx.engine.cfg.default_compression
    } else {
        let name = colls.first().map(String::as_str).unwrap_or_default();
        let c = collection(&rkv, name)?;
        coll_level(&c, ctx.engine.cfg.default_compression)
    };
    let mut sel: Vec<(String, Vec<Uuid>)> = Vec::new();
    let mut matched_total = 0usize;
    for c in &colls {
        let t = select(ctx, &rkv, c, target, join, &mut out)?;
        matched_total += t.len();
        sel.push((c.clone(), t));
    }
    drop(rkv);
    let bound = if gated || max.is_some() {
        max.map(|a| ctx.bind_u64(a))
            .transpose()?
            .unwrap_or(ctx.engine.cfg.max_affected as u64)
            .min(ctx.engine.cfg.max_affected as u64) as usize
    } else {
        usize::MAX
    };
    if matched_total > bound {
        return Err(DbError::new(
            "4QL-MAX-AFFECTED",
            &[
                ("matched", matched_total.to_string()),
                ("limit", bound.to_string()),
            ],
        ));
    }
    if gated && expect.is_none() {
        // FR-67: mass write without EXPECT is a dry run — counts per collection, nothing changes.
        let mut dry = Map::new();
        for (c, t) in &sel {
            dry.insert(c.clone(), json!(t.len()));
        }
        out.extra.insert("dry_run".into(), Value::Object(dry));
        return Ok(out
            .count("matched", matched_total as u64)
            .summary("summary.dry_run", &[("count", matched_total.to_string())]));
    }
    let want_version = if_version.map(|a| ctx.bind_u64(a)).transpose()?;
    // Prepare everything outside the transaction (FR-03: any failure leaves the records untouched).
    let mut note = None;
    let mut graph_st = None;
    let mut binary = None;
    let mut replace = None;
    let mut require_graph = crate::fql::RequireMatch::No;
    let mut graph_no_auto = false;
    for a in actions {
        match a {
            UpdateAction::Note(t) => note = Some(prepare_note(ctx, t, false)?),
            UpdateAction::Graph(t, req, no_auto) => {
                graph_st = Some(prepare_graph(ctx, t)?);
                require_graph = *req;
                graph_no_auto = *no_auto;
            }
            UpdateAction::Binary(spec) if matched_total > 0 => {
                binary = Some(prepare_binary(ctx, &mut io, 0, spec, level)?)
            }
            UpdateAction::ReplaceDoc(d) => {
                replace = Some(
                    doc::validate_user(ctx.bind(d)?, &ctx.engine.cfg.doc_limits)
                        .map_err(doc_err)?,
                )
            }
            UpdateAction::Set(p, _) | UpdateAction::Unset(p) if p.0[0].starts_with('_') => {
                return Err(DbError::new(
                    "4QL-DOC-RESERVED-KEY",
                    &[("name", p.0[0].clone())],
                ));
            }
            _ => {}
        }
    }
    let _guard = write_lock(ctx);
    if let Some(a) = expect {
        // FR-67/INV-15: the count EXPECT n is verified against is recomputed inside the lock.
        let n = ctx.bind_u64(a)?;
        let rkv = kv::read(&ctx.engine.db)?;
        let mut total2 = 0usize;
        sel.clear();
        for c in &colls {
            let t = select(ctx, &rkv, c, target, join, &mut out)?;
            total2 += t.len();
            sel.push((c.clone(), t));
        }
        drop(rkv);
        if total2 as u64 != n {
            return Err(DbError::new(
                "4QL-EXPECT-MISMATCH",
                &[("expected", n.to_string()), ("matched", total2.to_string())],
            ));
        }
    }
    let tx = begin(ctx)?;
    let note_graph = ctx.engine.cfg.note_graph && ctx.engine.cfg.derive != super::DeriveMode::Off;
    let mut kg_states: std::collections::HashMap<String, super::kg::KgState> =
        std::collections::HashMap::new();
    if note_graph {
        for (coll, _) in &sel {
            kg_states.insert(coll.clone(), super::kg::load_state(&tx, coll)?);
        }
    }
    let now = ctx.now();
    let mut new_vectors: Vec<(String, Uuid)> = Vec::new();
    let mut changes = Vec::new();
    for (coll, targets) in &sel {
        for id in targets {
            if ctx.cancelled() {
                // FR-70: abort before commit; dropping the tx rolls everything back.
                return Err(DbError::new(
                    "SRV-TIMEOUT",
                    &[("limit", "cancelled".into())],
                ));
            }
            let Some(mut d) = load_doc(&tx, coll, *id)? else {
                continue;
            };
            let version = d.get("_version").and_then(Value::as_u64).unwrap_or(1);
            if let Some(w) = want_version
                && w != version
            {
                return Err(DbError::new(
                    "REC-VERSION-CONFLICT",
                    &[("id", id.to_string()), ("version", version.to_string())],
                ));
            }
            let old = d.clone();
            index_del(&tx, coll, *id, &old)?;
            let mut binary_changed = false;
            let (mut doc_changed, mut graph_changed) = (false, false);
            for a in actions {
                match a {
                    UpdateAction::Set(p, v) => {
                        doc_changed = true;
                        doc::set_path(&mut d, p, ctx.bind(v)?).map_err(doc_err)?
                    }
                    UpdateAction::Unset(p) => {
                        doc_changed = true;
                        doc::unset_path(&mut d, p);
                    }
                    UpdateAction::ReplaceDoc(_) => {
                        doc_changed = true;
                        let system: Vec<(String, Value)> = d
                            .iter()
                            .filter(|(k, _)| k.starts_with('_'))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        d = replace.clone().unwrap_or_default();
                        d.extend(system);
                    }
                    UpdateAction::Note(_) => {
                        if let Some(n) = &note {
                            delete_user_passages(&tx, *id)?;
                            write_passages(&tx, *id, &n.passages)?;
                            kv::put(&tx, NOTES, &id.into_bytes(), n.text.as_bytes())?;
                        }
                    }
                    UpdateAction::Graph(..) => {
                        if let Some((st, base)) = &graph_st {
                            graph_changed = true;
                            let kept = graph::remove_owned(&tx, *id, graph::AnchorMode::Keep)?;
                            for _ in 0..kept {
                                out.warn("GRAPH-ORPHAN-KEPT", &[]);
                            }
                            let anchor = graph::anchor_of(&tx, *id)?
                                .ok_or_else(|| kv::storage("record without anchor"))?;
                            let delta = st
                                .run_write(
                                    &KvGraph { kv: &tx },
                                    anchor,
                                    *id,
                                    ctx.params,
                                    &ctx.graph_limits(),
                                )
                                .map_err(|e| cypher_err(e, *base))?;
                            graph::apply(&tx, &delta)?;
                            if delta.unmatched_matches > 0 && require_graph.is_on() {
                                return Err(DbError::new("4QL-GRAPH-REQUIRED", &[]));
                            }
                            if delta.unmatched_matches > 0 {
                                out.warn("4QL-GRAPH-NO-MATCH", &[("count", "1".to_owned())]);
                            }
                        }
                    }
                    UpdateAction::Binary(_) => {
                        if let Some(b) = &binary {
                            detach_binary(&tx, *id, Some(&mut d))?;
                            let anchor = graph::anchor_of(&tx, *id)?
                                .ok_or_else(|| kv::storage("record without anchor"))?;
                            attach_binary(&tx, *id, anchor, b)?;
                            d.insert("_binary".into(), Value::Object(b.meta.doc.clone()));
                            binary_changed = true;
                        }
                    }
                    UpdateAction::RemoveBinary => {
                        if !detach_binary(&tx, *id, Some(&mut d))? {
                            out.warn("BIN-NONE", &[("id", id.to_string())]);
                        }
                        binary_changed = true;
                    }
                }
            }
            let user_part: Map<String, Value> = d
                .iter()
                .filter(|(k, _)| !k.starts_with('_'))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            doc::validate_user(Value::Object(user_part), &ctx.engine.cfg.doc_limits)
                .map_err(doc_err)?;
            if doc_changed {
                super::derive_admin::observe(&tx, coll, &d)?;
            }
            if doc_changed || graph_changed || note.is_some() {
                refresh_generated(
                    &tx,
                    *id,
                    coll,
                    &d,
                    note.as_ref(),
                    graph_changed.then_some(graph_no_auto),
                    ctx.engine,
                    kg_states.get(coll),
                )?;
            }
            d.insert("_version".into(), json!(version + 1));
            d.insert("_updated".into(), json!(now));
            super::evidence::record_written(&tx, ctx.engine, coll, *id, &d)?;
            index_put(&tx, coll, *id, &d)?;
            kv::json_put(&tx, RECORDS, &rec_key(coll, *id), &d)?;
            super::derive::enqueue(&tx, ctx.engine.cfg.derive, coll, *id, "update")?;
            if ctx.engine.cfg.guard.is_some() {
                changes.push(Change {
                    collection: coll.clone(),
                    id: *id,
                    before: Some(old),
                    after: Some(d.clone()),
                });
            }
            if note.is_some() || binary_changed {
                new_vectors.push((coll.clone(), *id));
            }
        }
    }
    ctx.engine.guard(&tx, &changes)?;
    let mut touched: Vec<String> = new_vectors.iter().map(|(c, _)| c.clone()).collect();
    touched.sort();
    touched.dedup();
    let mut epochs: Vec<(String, u64)> = Vec::new();
    for c in &touched {
        epochs.push((c.clone(), vector::bump_epoch(&tx, c)?));
    }
    ctx.engine.commit_deferred(tx)?;
    if !new_vectors.is_empty() {
        let kv = kv::read(&ctx.engine.db)?;
        for (c, epoch) in &epochs {
            let ids: Vec<Uuid> = new_vectors
                .iter()
                .filter(|(cc, _)| cc == c)
                .map(|(_, i)| *i)
                .collect();
            ctx.engine.vectors.remove(c, &ids, *epoch);
            for id in &ids {
                let vecs: Vec<(Vec<f32>, String)> =
                    vector::passages_of(&kv, *id)?.iter().map(indexed).collect();
                ctx.engine.vectors.add(c, *id, &vecs, *epoch);
            }
        }
    }
    let n: u64 = sel.iter().map(|(_, t)| t.len() as u64).sum();
    out.ids = sel
        .iter()
        .flat_map(|(_, t)| t.iter().map(Uuid::to_string))
        .collect();
    Ok(out.count("updated", n).summary(
        "summary.updated",
        &[("count", n.to_string()), ("collection", scope_desc(scope))],
    ))
}

/// The guard's view of a deleted document.
pub(super) fn removed(coll: &str, id: Uuid, before: Map<String, Value>) -> Change {
    Change {
        collection: coll.to_owned(),
        id,
        before: Some(before),
        after: None,
    }
}

/// Deletes one record's parts inside a transaction (also used by DROP COLLECTION).
pub(crate) fn delete_one(
    tx: &redb::WriteTransaction,
    coll: &str,
    id: Uuid,
    out: &mut Outcome,
    engine: &super::Engine,
) -> Result<(), DbError> {
    let Some(d) = load_doc(tx, coll, id)? else {
        return Ok(());
    };
    super::derive::enqueue(tx, engine.cfg.derive, coll, id, "delete")?;
    super::evidence::record_deleted(tx, engine, coll, id)?;
    index_del(tx, coll, id, &d)?;
    detach_binary(tx, id, None)?;
    let dangling = graph::foreign_links(tx, id)?;
    if dangling > 0 {
        out.warn("GRF-DANGLING", &[("count", dangling.to_string())]);
    }
    let kept = graph::remove_owned(tx, id, graph::AnchorMode::Remove)?;
    for _ in 0..kept {
        out.warn("GRAPH-ORPHAN-KEPT", &[]);
    }
    kv::del_prefix(tx, PASSAGES, &key(&[&id.into_bytes()]))?;
    kv::del(tx, NOTES, &id.into_bytes())?;
    kv::del(tx, RECORD_COLL, &id.into_bytes())?;
    bump_records(tx, coll, -1)?;
    kv::del(tx, RECORDS, &rec_key(coll, id))
}

pub(crate) fn delete(
    ctx: &Ctx<'_>,
    scope: &Scope,
    target: &Target,
    expect: Option<&Arg>,
    max: Option<&Arg>,
    join: Option<&JoinSpec>,
) -> Result<Outcome, DbError> {
    let mut out = Outcome::new(ctx.verbosity);
    let rkv = kv::read(&ctx.engine.db)?;
    let colls = resolve_scope(ctx, &rkv, scope)?;
    let multi = scope.is_multi();
    // A join also selects many records by others: it is bounded and needs EXPECT (FR-138).
    let gated = multi || join.is_some();
    if multi && !matches!(target, Target::Where(_)) {
        return Err(DbError::new(
            "4QL-UNSAFE-DELETE",
            &[("scope", scope_desc(scope))],
        ));
    }
    let mut sel: Vec<(String, Vec<Uuid>)> = Vec::new();
    let mut matched_total = 0usize;
    for c in &colls {
        let t = select(ctx, &rkv, c, target, join, &mut out)?;
        matched_total += t.len();
        sel.push((c.clone(), t));
    }
    drop(rkv);
    let bound = if gated || max.is_some() {
        max.map(|a| ctx.bind_u64(a))
            .transpose()?
            .unwrap_or(ctx.engine.cfg.max_affected as u64)
            .min(ctx.engine.cfg.max_affected as u64) as usize
    } else {
        usize::MAX
    };
    if matched_total > bound {
        return Err(DbError::new(
            "4QL-MAX-AFFECTED",
            &[
                ("matched", matched_total.to_string()),
                ("limit", bound.to_string()),
            ],
        ));
    }
    if gated && expect.is_none() {
        // FR-67: mass write without EXPECT is a dry run.
        let mut dry = Map::new();
        for (c, t) in &sel {
            dry.insert(c.clone(), json!(t.len()));
        }
        out.extra.insert("dry_run".into(), Value::Object(dry));
        return Ok(out
            .count("matched", matched_total as u64)
            .summary("summary.dry_run", &[("count", matched_total.to_string())]));
    }
    let _guard = write_lock(ctx);
    if let Some(a) = expect {
        // FR-67/INV-15: recompute the count inside the lock before writing.
        let n = ctx.bind_u64(a)?;
        let rkv = kv::read(&ctx.engine.db)?;
        let mut total2 = 0usize;
        sel.clear();
        for c in &colls {
            let t = select(ctx, &rkv, c, target, join, &mut out)?;
            total2 += t.len();
            sel.push((c.clone(), t));
        }
        drop(rkv);
        if total2 as u64 != n {
            return Err(DbError::new(
                "4QL-EXPECT-MISMATCH",
                &[("expected", n.to_string()), ("matched", total2.to_string())],
            ));
        }
    }
    let tx = begin(ctx)?;
    let mut epochs: Vec<(String, u64)> = Vec::new();
    let mut changes = Vec::new();
    for (c, targets) in &sel {
        for id in targets {
            if ctx.cancelled() {
                // FR-70: abort before commit; dropping the tx rolls everything back.
                return Err(DbError::new(
                    "SRV-TIMEOUT",
                    &[("limit", "cancelled".into())],
                ));
            }
            if ctx.engine.cfg.guard.is_some()
                && let Some(d) = load_doc(&tx, c, *id)?
            {
                changes.push(removed(c, *id, d));
            }
            delete_one(&tx, c, *id, &mut out, ctx.engine)?;
        }
        if !targets.is_empty() || !multi {
            epochs.push((c.clone(), vector::bump_epoch(&tx, c)?));
        }
    }
    ctx.engine.guard(&tx, &changes)?;
    ctx.engine.commit_deferred(tx)?;
    for (c, epoch) in &epochs {
        let ids: Vec<Uuid> = sel
            .iter()
            .filter(|(cc, _)| cc == c)
            .flat_map(|(_, t)| t.iter().copied())
            .collect();
        ctx.engine.vectors.remove(c, &ids, *epoch);
    }
    let n: u64 = sel.iter().map(|(_, t)| t.len() as u64).sum();
    out.ids = sel
        .iter()
        .flat_map(|(_, t)| t.iter().map(Uuid::to_string))
        .collect();
    Ok(out.count("deleted", n).summary(
        "summary.deleted",
        &[("count", n.to_string()), ("collection", scope_desc(scope))],
    ))
}

pub(crate) fn fetch(
    ctx: &Ctx<'_>,
    coll: &str,
    id: &Arg,
    range: Option<&(Arg, Arg)>,
    io: Option<&mut dyn BinaryIo>,
) -> Result<Outcome, DbError> {
    let id = parse_id(&ctx.bind_str(id)?)?;
    let kv = kv::read(&ctx.engine.db)?;
    collection(&kv, coll)?;
    let d = load_doc(&kv, coll, id)?.ok_or_else(|| {
        DbError::new(
            "REC-NOT-FOUND",
            &[("id", id.to_string()), ("collection", coll.into())],
        )
    })?;
    let att = kv::json_get::<Value>(&kv, ATTACHMENTS, &id.into_bytes())?
        .ok_or_else(|| DbError::new("BIN-NONE", &[("id", id.to_string())]))?;
    let hash = att["hash"].as_str().unwrap_or_default().to_owned();
    let (bin, list) =
        binary_chunks(&kv, &hash)?.ok_or_else(|| kv::storage("binary metadata missing"))?;
    let size = bin.get("size").and_then(Value::as_u64).unwrap_or(0);
    let mut out = Outcome::new(ctx.verbosity);
    let (start, mut end) = match range {
        Some((a, b)) => (ctx.bind_u64(a)?, ctx.bind_u64(b)?),
        None => (0, size),
    };
    if start > end || (start >= size && size > 0) {
        return Err(DbError::new("BIN-RANGE", &[("size", size.to_string())]));
    }
    if end > size {
        end = size;
        out.warn("BIN-RANGE-TRUNCATED", &[("size", size.to_string())]);
    }
    let meta = DownloadMeta {
        warnings: out.warnings.iter().map(|w| w.code.clone()).collect(),
        size: end - start,
        hash,
        media_type: bin
            .get("media_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        name: d
            .get("_binary")
            .and_then(|b| b.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    let Some(io) = io else {
        return Err(DbError::new("BIN-NONE", &[("id", id.to_string())]));
    };
    let mut w = io.download(&meta)?;
    let stats = ctx
        .engine
        .blobs
        .read_range(&list, start, end, &mut w)
        .map_err(|e| match e {
            crate::blob::BlobError::Corrupt { hash } => {
                tracing_corrupt(&hash);
                DbError::new("BIN-CORRUPT", &[("name", crate::blob::hex(&hash))])
            }
            crate::blob::BlobError::Range { size } => {
                DbError::new("BIN-RANGE", &[("size", size.to_string())])
            }
            other => DbError::new("SRV-STORAGE", &[("detail", other.to_string())]),
        })?;
    out.ids.push(id.to_string());
    out.extra
        .insert("chunks_read".into(), json!(stats.chunks_read));
    Ok(out.count("bytes", stats.bytes).summary(
        "summary.fetched",
        &[("size", stats.bytes.to_string()), ("id", id.to_string())],
    ))
}

fn tracing_corrupt(hash: &[u8; 32]) {
    // The server installs a tracing subscriber; the core only reports through the error code.
    let _ = hash;
}

/// Used by DESCRIBE/STATS.
pub(crate) fn counts_by_collection(
    kv: &dyn Kv,
    coll: &str,
) -> Result<BTreeMap<&'static str, u64>, DbError> {
    let ids = record_ids(kv, coll)?;
    let mut vectors = 0;
    let mut binaries = 0;
    for id in &ids {
        vectors += kv.scan(PASSAGES, &key(&[&id.into_bytes()]))?.len() as u64;
        binaries += u64::from(kv.get(ATTACHMENTS, &id.into_bytes())?.is_some());
    }
    Ok(BTreeMap::from([
        ("records", ids.len() as u64),
        ("vectors", vectors),
        ("binaries", binaries),
    ]))
}
/// Resolves a scope (FR-66) to concrete collection names, sorted.
pub(crate) fn resolve_scope(ctx: &Ctx<'_>, kv: &dyn Kv, s: &Scope) -> Result<Vec<String>, DbError> {
    Ok(match s {
        Scope::One(n) => vec![n.clone()],
        Scope::List(l) => l.clone(),
        Scope::Pattern(p) => list_collections(kv)?
            .into_iter()
            .filter(|c| glob_match(p, c))
            .collect(),
        Scope::PatternArg(n) => {
            let p = ctx.bind_str(&Arg::Param(n.clone(), 0))?;
            list_collections(kv)?
                .into_iter()
                .filter(|c| glob_match(&p, c))
                .collect()
        }
        Scope::All => list_collections(kv)?,
    })
}

/// All collection names (from the catalog table), sorted.
pub(crate) fn list_collections(kv: &dyn Kv) -> Result<Vec<String>, DbError> {
    let mut names = Vec::new();
    for (k, _) in kv.scan(kv::COLLECTIONS, &[])? {
        if let Ok(n) = std::str::from_utf8(&k) {
            names.push(n.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Minimal glob: `*` matches any run of characters (FR-66 pattern scope).
pub(crate) fn glob_match(pat: &str, s: &str) -> bool {
    let segs: Vec<&str> = pat.split('*').collect();
    if segs.len() == 1 {
        return pat == s;
    }
    let Some(mut r) = s.strip_prefix(segs[0]) else {
        return false;
    };
    let last = segs[segs.len() - 1];
    for m in &segs[1..segs.len() - 1] {
        let Some(p) = r.find(m) else {
            return false;
        };
        r = &r[p + m.len()..];
    }
    r.ends_with(last)
}

/// Human-readable scope description for errors/summaries (never i18n-keyed).
pub(crate) fn scope_desc(s: &Scope) -> String {
    match s {
        Scope::One(n) => n.clone(),
        Scope::List(l) => l.join(", "),
        Scope::Pattern(p) => p.clone(),
        Scope::PatternArg(n) => format!("${n}"),
        Scope::All => "*".into(),
    }
}

/// One multi-collection search hit: collection index, id, document, best-passage score.
type MultiHit = (usize, Uuid, Map<String, Value>, Option<f32>);

/// One collection's NEAR search outcome: has NEAR, stale passages skipped, hits.
type CollNear = (bool, usize, Vec<(Uuid, Map<String, Value>, Option<f32>)>);

/// FIND over several collections (FR-66; ADR-0013 D1): merged rows, explicit
/// `collection` column, globally comparable SCORE, ULID tie-break.
fn find_multi(ctx: &Ctx<'_>, kv: &dyn Kv, f: &Find, colls: &[String]) -> Result<Outcome, DbError> {
    let started = std::time::Instant::now();
    let existing: std::collections::HashSet<String> = list_collections(kv)?.into_iter().collect();
    // D8/FR-77: one scoped thread per collection; the read snapshot is not
    // held across collections.
    let existing_ref = &existing;
    let per_coll: Vec<CollNear> = std::thread::scope(|s| {
        let handles: Vec<_> = colls
            .iter()
            .map(|c| {
                s.spawn(move || -> Result<CollNear, DbError> {
                    // A name without a match is zero rows, not an error (FR-66).
                    if !existing_ref.contains(c) {
                        return Ok((false, 0, Vec::new()));
                    }
                    let kv = kv::read(&ctx.engine.db)?;
                    let q = build_query(ctx, &kv, c, f.filter.as_ref())?;
                    let stale = ctx.engine.vectors.stale_count(c);
                    let hits: Vec<(Uuid, Map<String, Value>, Option<f32>)> =
                        matching(ctx, &kv, c, &q)?
                            .into_iter()
                            .map(|(id, d)| (id, d, score_of(&q, id)))
                            .collect();
                    Ok((!q.near.is_empty(), stale, hits))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .map_err(|_| kv::storage("search thread panicked"))?
            })
            .collect::<Result<Vec<_>, DbError>>()
    })?;
    let mut has_near = false;
    let mut stale_colls: Vec<(String, usize)> = Vec::new();
    let mut hits: Vec<MultiHit> = Vec::new();
    for (i, (has, stale, coll_hits)) in per_coll.into_iter().enumerate() {
        has_near |= has;
        if stale > 0 {
            stale_colls.push((colls[i].clone(), stale));
        }
        hits.extend(coll_hits.into_iter().map(|(id, d, sc)| (i, id, d, sc)));
        if hits.len() > ctx.engine.cfg.max_result_rows {
            return Err(DbError::new(
                "SRV-RESULT-LIMIT",
                &[("limit", ctx.engine.cfg.max_result_rows.to_string())],
            ));
        }
    }
    hits.sort_by(|a, b| {
        for (k, desc) in &f.order {
            let o = match k {
                OrderKey::Score => a.3.unwrap_or(f32::MIN).total_cmp(&b.3.unwrap_or(f32::MIN)),
                OrderKey::Id => a.1.cmp(&b.1),
                OrderKey::Path(p) => {
                    let (x, y) = (
                        doc::get_path(&a.2, p).first().copied().cloned(),
                        doc::get_path(&b.2, p).first().copied().cloned(),
                    );
                    match (x, y) {
                        (Some(x), Some(y)) => {
                            cmp_values(&x, &y).unwrap_or(std::cmp::Ordering::Equal)
                        }
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    }
                }
            };
            let o = if *desc { o.reverse() } else { o };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        if has_near {
            b.3.unwrap_or(f32::MIN)
                .total_cmp(&a.3.unwrap_or(f32::MIN))
                .then(a.1.cmp(&b.1))
        } else {
            a.1.cmp(&b.1)
        }
    });
    let matched = hits.len() as u64;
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
    let page: Vec<_> = hits.into_iter().skip(skip).take(limit).collect();
    if page.len() > ctx.engine.cfg.max_result_rows {
        return Err(DbError::new(
            "SRV-RESULT-LIMIT",
            &[("limit", ctx.engine.cfg.max_result_rows.to_string())],
        ));
    }
    let mut out = Outcome::new(ctx.verbosity)
        .count("matched", matched)
        .count("returned", page.len() as u64);
    out.record_rows = true;
    for (c, n) in &stale_colls {
        // FR-77: say why a collection may be missing from NOTE NEAR results.
        out.warn(
            "VEC-STALE-MODEL",
            &[("collection", c.clone()), ("count", n.to_string())],
        );
    }
    let mut cols = vec!["collection".to_owned()];
    // The leading `collection` column is always present: a projected COLLECTION must not repeat it.
    cols.extend(
        columns(&f.ret, ctx.verbosity, has_near.into())
            .into_iter()
            .filter(|c| c != "collection"),
    );
    out.columns = cols;
    for (i, id, d, sc) in &page {
        let mut r = row(kv, *id, d, &f.ret, *sc, ctx.verbosity, &colls[*i])?;
        r.insert("collection".into(), Value::String(colls[*i].clone()));
        out.rows.push(r);
        out.ids.push(id.to_string());
    }
    let mut summary = vec![
        ("count", matched.to_string()),
        ("collection", scope_desc(&f.scope)),
    ];
    if has_near && let Some((_, id, d, sc)) = page.first() {
        let name = d
            .get("title")
            .or_else(|| d.get("name"))
            .and_then(Value::as_str)
            .map_or_else(|| id.to_string(), str::to_owned);
        summary.push(("best_name", name));
        summary.push(("best_score", format!("{:.2}", sc.unwrap_or(0.0))));
    }
    // One summary key for every multi-collection read: it pluralizes on `count` and the
    // renderer appends the best-match sentence only when those args are present.
    out.summary = Some(super::MsgRef::new("summary.found_multi", &summary));
    if ctx.verbosity == Verbosity::Debug {
        let steps: Vec<Value> = colls
            .iter()
            .map(|c| {
                json!({
                    "collection": c,
                    "method": ctx.engine.index_status(c).unwrap_or_else(|| "exact".into()),
                })
            })
            .collect();
        out.plan = Some(json!({
            "scope": scope_desc(&f.scope),
            "collections": steps,
            "total_ms": started.elapsed().as_secs_f64() * 1e3,
        }));
    }
    Ok(out)
}

/// GRAPH WRITE (FR-72): standalone graph statement over free elements.
/// Guards and application happen inside the same transaction (FR-03); without
/// EXPECT the statement is a dry run (INV-15).
pub(crate) fn graph_write(
    ctx: &Ctx<'_>,
    text: &crate::fql::Text,
    expect: Option<&Arg>,
    max: Option<&Arg>,
    force: graph::Force,
) -> Result<Outcome, DbError> {
    let mut out = Outcome::new(ctx.verbosity);
    let src = ctx.bind_str(&text.arg)?;
    let base = if matches!(text.arg, Arg::Lit(_)) {
        text.offset
    } else {
        0
    };
    let st = cypher::parse(&src, cypher::Mode::Graph).map_err(|e| cypher_err(e, base))?;
    let _guard = write_lock(ctx);
    let tx = begin(ctx)?;
    let g = graph::KvGraph { kv: &tx };
    let delta = st
        .run_graph(&g, ctx.params, &ctx.graph_limits())
        .map_err(|e| cypher_err(e, base))?;
    let affected = (delta.created_nodes.len()
        + delta.created_rels.len()
        + delta.updated_nodes.len()
        + delta.updated_rels.len()
        + delta.deleted_nodes.len()
        + delta.deleted_rels.len()) as u64;
    let bound = max
        .map(|a| ctx.bind_u64(a))
        .transpose()?
        .unwrap_or(ctx.engine.cfg.max_affected as u64)
        .min(ctx.engine.cfg.max_affected as u64);
    if affected > bound {
        return Err(DbError::new(
            "4QL-MAX-AFFECTED",
            &[
                ("matched", affected.to_string()),
                ("limit", bound.to_string()),
            ],
        ));
    }
    let expect_n = match expect {
        Some(a) => Some(ctx.bind_u64(a)?),
        None => None,
    };
    if let Some(n) = expect_n
        && affected != n
    {
        return Err(DbError::new(
            "4QL-EXPECT-MISMATCH",
            &[
                ("expected", n.to_string()),
                ("matched", affected.to_string()),
            ],
        ));
    }
    if expect_n.is_some() {
        let applied = graph::apply_graph_write(&tx, &delta, force)? as u64;
        ctx.engine.commit_deferred(tx)?;
        out = out
            .count("affected", applied)
            .summary("summary.graph_written", &[("count", affected.to_string())]);
    } else {
        // INV-15: dry run — guards are validated, nothing is applied.
        graph::check_graph_write_guards(&tx, &delta, force)?;
        let mut dry = Map::new();
        dry.insert("elements".into(), json!(affected));
        out.extra.insert("dry_run".into(), Value::Object(dry));
        out = out
            .count("affected", 0)
            .summary("summary.dry_run", &[("count", affected.to_string())]);
    }
    Ok(out)
}
