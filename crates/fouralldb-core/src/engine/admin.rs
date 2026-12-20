// SPDX-License-Identifier: AGPL-3.0-only
//! Collections, indexes, users, tokens, session settings and administration statements.

use super::graph::KvGraph;
use super::kv::{
    self, ATTACHMENTS, BINARIES, CHUNKS, COLLECTIONS, INDEXES, IX_ENTRIES, Kv, NODES, PASSAGES,
    RECORDS, RELS, TOKENS, UPLOADS, USERS, key, split,
};
use super::records::{self, collection, load_doc, record_ids};
use super::{Ctx, DbError, MsgRef, Outcome, Session};
use crate::cypher::{self, Uuid};
use crate::doc::{self, DocPath};
use crate::fql::{Role, Setting, Stmt};
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

crate::flag::flag_enum! {
    /// A unique index rejects duplicate values.
    enum Unique { /** Duplicates allowed. */ No, /** Duplicates rejected. */ Yes }
}
crate::flag::flag_enum! {
    /// `restore` into a data directory that already holds files.
    pub enum Overwrite { /** Refuse a non-empty directory. */ No, /** Replace what is there. */ Yes }
}

fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    n.len() <= 64
        && c.next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn lock<'a>(ctx: &'a Ctx<'_>) -> super::WriteHold<'a> {
    ctx.engine.write_guard()
}

fn begin(ctx: &Ctx<'_>) -> Result<redb::WriteTransaction, DbError> {
    kv::begin_write(&ctx.engine.db)
}

pub(crate) fn rows(out: &mut Outcome, cols: &[&str], data: Vec<Value>) {
    out.columns = cols.iter().map(|c| (*c).to_owned()).collect();
    out.rows = data
        .into_iter()
        .filter_map(|v| v.as_object().cloned())
        .collect();
}

pub(crate) fn run(ctx: &Ctx<'_>, s: &Stmt) -> Result<Outcome, DbError> {
    let v = ctx.verbosity;
    match s {
        Stmt::GraphWrite { .. } => Err(DbError::new(
            "4QL-SYNTAX-004",
            &[(
                "detail",
                "graph_write must be dispatched by the record runner".into(),
            )],
        )),
        Stmt::CreateCollection {
            name,
            if_not_exists,
            compression,
        } => {
            if !valid_name(name) {
                return Err(DbError::new("4QL-COLL-NAME", &[("name", name.clone())]));
            }
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let mut out = Outcome::new(v);
            if tx.get(COLLECTIONS, name.as_bytes())?.is_some() {
                if *if_not_exists {
                    out.warn("4QL-COLL-EXISTS", &[("name", name.clone())]);
                    return Ok(out.count("created", 0).summary(
                        "summary.collection_created",
                        &[("collection", name.clone())],
                    ));
                }
                return Err(DbError::new("4QL-COLL-EXISTS", &[("name", name.clone())]));
            }
            let level = compression.unwrap_or(ctx.engine.cfg.default_compression);
            kv::json_put(
                &tx,
                COLLECTIONS,
                name.as_bytes(),
                &json!({"compression": level.as_str(), "created": ctx.now(), "records": 0}),
            )?;
            tx.commit().map_err(kv::storage)?;
            Ok(out.count("created", 1).summary(
                "summary.collection_created",
                &[("collection", name.clone())],
            ))
        }
        Stmt::AlterCollection { name, compression } => {
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let mut c = collection(&tx, name)?;
            c.insert("compression".into(), json!(compression.as_str()));
            kv::json_put(&tx, COLLECTIONS, name.as_bytes(), &c)?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v).summary(
                "summary.collection_altered",
                &[("collection", name.clone())],
            ))
        }
        Stmt::DropCollection { name, if_exists } => {
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let mut out = Outcome::new(v);
            if tx.get(COLLECTIONS, name.as_bytes())?.is_none() {
                if *if_exists {
                    out.warn("4QL-COLL-NOT-FOUND", &[("name", name.clone())]);
                    return Ok(out.count("deleted", 0));
                }
                return Err(DbError::new(
                    "4QL-COLL-NOT-FOUND",
                    &[("name", name.clone())],
                ));
            }
            let ids = record_ids(&tx, name)?;
            let mut changes = Vec::new();
            for id in &ids {
                if ctx.engine.cfg.guard.is_some()
                    && let Some(d) = records::load_doc(&tx, name, *id)?
                {
                    changes.push(records::removed(name, *id, d));
                }
                records::delete_one(&tx, name, *id, &mut out, ctx.engine)?;
            }
            ctx.engine.guard(&tx, &changes)?;
            ctx.engine.guard_drop(&tx, name)?;
            kv::del_prefix(&tx, INDEXES, &key(&[name.as_bytes()]))?;
            kv::del_prefix(&tx, IX_ENTRIES, &key(&[name.as_bytes()]))?;
            kv::del(&tx, COLLECTIONS, name.as_bytes())?;
            super::vector::bump_epoch(&tx, name)?;
            super::derive_admin::forget(&tx, name)?;
            tx.commit().map_err(kv::storage)?;
            ctx.engine.vectors.forget(name);
            Ok(out.count("deleted", ids.len() as u64).summary(
                "summary.collection_dropped",
                &[
                    ("collection", name.clone()),
                    ("count", ids.len().to_string()),
                ],
            ))
        }
        Stmt::ShowCollections => {
            let kv = kv::read(&ctx.engine.db)?;
            let mut data = Vec::new();
            for (k, val) in kv.scan(COLLECTIONS, &[])? {
                let name = String::from_utf8_lossy(&k).into_owned();
                let meta: Value = serde_json::from_slice(&val).map_err(kv::storage)?;
                // FR-74: the counter kept by every insert and delete, not an O(N) scan of the records.
                data.push(json!({"name": name, "records": meta["records"].as_u64().unwrap_or(0), "compression": meta["compression"]}));
            }
            let n = data.len() as u64;
            let mut out = Outcome::new(v)
                .count("collections", n)
                .summary("summary.collections", &[("count", n.to_string())]);
            rows(&mut out, &["name", "records", "compression"], data);
            Ok(out)
        }
        Stmt::Describe { name } => describe(ctx, name),
        Stmt::CreateIndex {
            unique,
            name,
            collection: coll,
            path,
        } => {
            let index_name = name
                .clone()
                .unwrap_or_else(|| format!("ix_{}", path.as_string().replace('.', "_")));
            if path.0[0].starts_with('_')
                && !["_id", "_created", "_updated"].contains(&path.0[0].as_str())
            {
                return Err(DbError::new("4QL-PATH", &[("name", path.as_string())]));
            }
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            collection(&tx, coll)?;
            let k = key(&[coll.as_bytes(), index_name.as_bytes()]);
            let exists = tx.get(INDEXES, &k)?.is_some()
                || tx
                    .scan(INDEXES, &key(&[coll.as_bytes()]))?
                    .iter()
                    .any(|(_, m)| {
                        serde_json::from_slice::<Value>(m)
                            .is_ok_and(|m| m["path"] == json!(path.as_string()))
                    });
            if exists {
                return Err(DbError::new(
                    "4QL-INDEX-EXISTS",
                    &[("name", index_name), ("collection", coll.clone())],
                ));
            }
            kv::json_put(
                &tx,
                INDEXES,
                &k,
                &json!({"path": path.as_string(), "unique": unique}),
            )?;
            let n = build_index(&tx, coll, &index_name, path, (*unique).into())?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v).count("entries", n).summary(
                "summary.index_created",
                &[("name", index_name), ("count", n.to_string())],
            ))
        }
        Stmt::RebuildIndex {
            name,
            collection: coll,
        } => {
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let meta: Value =
                kv::json_get(&tx, INDEXES, &key(&[coll.as_bytes(), name.as_bytes()]))?.ok_or_else(
                    || {
                        DbError::new(
                            "4QL-INDEX-NOT-FOUND",
                            &[("name", name.clone()), ("collection", coll.clone())],
                        )
                    },
                )?;
            kv::del_prefix(&tx, IX_ENTRIES, &key(&[coll.as_bytes(), name.as_bytes()]))?;
            let path = DocPath::parse(meta["path"].as_str().unwrap_or_default())
                .map_err(|_| kv::storage("bad index path"))?;
            let n = build_index(
                &tx,
                coll,
                name,
                &path,
                meta["unique"].as_bool().unwrap_or(false).into(),
            )?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v)
                .count("entries", n)
                .summary("summary.index_rebuilt", &[("name", name.clone())]))
        }
        Stmt::DropIndex {
            name,
            collection: coll,
        } => {
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let k = key(&[coll.as_bytes(), name.as_bytes()]);
            if tx.get(INDEXES, &k)?.is_none() {
                return Err(DbError::new(
                    "4QL-INDEX-NOT-FOUND",
                    &[("name", name.clone()), ("collection", coll.clone())],
                ));
            }
            kv::del(&tx, INDEXES, &k)?;
            kv::del_prefix(&tx, IX_ENTRIES, &k)?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v).summary("summary.index_dropped", &[("name", name.clone())]))
        }
        Stmt::ShowIndexes { collection: coll } => {
            let kv = kv::read(&ctx.engine.db)?;
            collection(&kv, coll)?;
            let data = list_indexes(&kv, coll)?;
            let n = data.len() as u64;
            let mut out = Outcome::new(v).count("indexes", n).summary(
                "summary.indexes",
                &[("count", n.to_string()), ("collection", coll.clone())],
            );
            rows(&mut out, &["name", "path", "unique", "entries"], data);
            Ok(out)
        }
        Stmt::Cypher { text, derived } => {
            let src = ctx.bind_str(&text.arg)?;
            let base = if matches!(text.arg, crate::fql::Arg::Lit(_)) {
                text.offset
            } else {
                0
            };
            let st = cypher::parse(&src, cypher::Mode::Read).map_err(|e| cerr(e, base))?;
            let kv = kv::read(&ctx.engine.db)?;
            let layer = if *derived {
                if ctx.engine.cfg.derive == super::DeriveMode::Off {
                    return Err(DbError::new("DRV-DISABLED", &[]));
                }
                Some(super::layered::build(&kv)?)
            } else {
                None
            };
            let stored = KvGraph { kv: &kv };
            let t = match &layer {
                Some(layer) => st.run_read(
                    &super::layered::Layered {
                        base: stored,
                        layer,
                    },
                    None,
                    ctx.params,
                    &ctx.graph_limits(),
                ),
                None => st.run_read(&stored, None, ctx.params, &ctx.graph_limits()),
            }
            .map_err(|e| cerr(e, base))?;
            if t.rows.len() > ctx.engine.cfg.max_result_rows {
                return Err(DbError::new(
                    "SRV-RESULT-LIMIT",
                    &[("limit", ctx.engine.cfg.max_result_rows.to_string())],
                ));
            }
            let n = t.rows.len() as u64;
            let mut out = Outcome::new(v)
                .count("returned", n)
                .summary("summary.rows", &[("count", n.to_string())]);
            out.columns = t.columns.clone();
            out.rows = t
                .rows
                .into_iter()
                .map(|r| t.columns.iter().cloned().zip(r).collect())
                .collect();
            if *derived {
                out.extra.insert(
                    "derived".into(),
                    json!({"lag": 0, "methods": ["profile-v1"]}),
                );
            }
            Ok(out)
        }
        Stmt::AlterUserPassword { name, password } => {
            let pw = ctx.bind_str(password)?;
            check_password(&pw)?;
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let mut u = user(&tx, name)?;
            u.insert("password_hash".into(), json!(hash_secret(&pw)?));
            kv::json_put(&tx, USERS, name.as_bytes(), &u)?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v).summary("summary.user_altered", &[("name", name.clone())]))
        }
        Stmt::CreateToken {
            user: name,
            expires,
        } => {
            let exp = expires.as_ref().map(|e| ctx.bind_str(e)).transpose()?;
            if let Some(e) = &exp {
                let t = super::time::parse_rfc3339(e).ok_or_else(|| {
                    DbError::new(
                        "4QL-VALUE",
                        &[("detail", "EXPIRES must be an RFC 3339 UTC time".into())],
                    )
                })?;
                if t <= ctx.engine.clock.now() {
                    return Err(DbError::new(
                        "4QL-VALUE",
                        &[("detail", "EXPIRES is in the past".into())],
                    ));
                }
            }
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            user(&tx, name)?;
            let id = crate::id::new_id();
            let secret = new_secret();
            let token = format!("4adb_{id}_{secret}");
            kv::json_put(
                &tx,
                TOKENS,
                id.to_string().as_bytes(),
                &json!({"user": name, "secret_hash": crate::blob::hex(blake3::hash(token.as_bytes()).as_bytes()), "prefix": &token[..13], "expires": exp, "revoked": false, "created": ctx.now()}),
            )?;
            tx.commit().map_err(kv::storage)?;
            let mut out = Outcome::new(v).summary(
                "summary.token_created",
                &[("id", id.to_string()), ("name", name.clone())],
            );
            rows(
                &mut out,
                &["token_id", "token"],
                vec![json!({"token_id": id.to_string(), "token": token})],
            );
            out.ids.push(id.to_string());
            Ok(out)
        }
        Stmt::RevokeToken { id } => {
            let id = ctx.bind_str(id)?;
            let _g = lock(ctx);
            let tx = begin(ctx)?;
            let mut t: Map<String, Value> = kv::json_get(&tx, TOKENS, id.as_bytes())?
                .ok_or_else(|| DbError::new("AUTH-TOKEN-NOT-FOUND", &[("id", id.clone())]))?;
            t.insert("revoked".into(), json!(true));
            kv::json_put(&tx, TOKENS, id.as_bytes(), &t)?;
            tx.commit().map_err(kv::storage)?;
            Ok(Outcome::new(v).summary("summary.token_revoked", &[("id", id)]))
        }
        Stmt::ShowTokens { user: who } => {
            let kv = kv::read(&ctx.engine.db)?;
            let data: Vec<Value> = kv
                .scan(TOKENS, &[])?
                .iter()
                .filter_map(|(k, t)| serde_json::from_slice::<Value>(t).ok().map(|t| (String::from_utf8_lossy(k).into_owned(), t)))
                .filter(|(_, t)| who.as_ref().is_none_or(|w| t["user"] == json!(w)))
                .map(|(id, t)| json!({"token_id": id, "user": t["user"], "prefix": t["prefix"], "expires": t["expires"], "revoked": t["revoked"]}))
                .collect();
            let n = data.len() as u64;
            let mut out = Outcome::new(v)
                .count("tokens", n)
                .summary("summary.tokens", &[("count", n.to_string())]);
            rows(
                &mut out,
                &["token_id", "user", "prefix", "expires", "revoked"],
                data,
            );
            Ok(out)
        }
        Stmt::Help { topic } => help(ctx, topic.as_deref()),
        Stmt::Stats => stats(ctx),
        Stmt::Reindex { collection: coll } => reindex(ctx, coll.as_deref()),
        Stmt::Compact => compact(ctx),
        Stmt::Backup { target, binaries } => {
            if binaries.is_some() {
                return Err(DbError::new(
                    "4QL-EDITION",
                    &[("name", "BACKUP ... BINARIES TO".into())],
                ));
            }
            backup(ctx, &ctx.bind_str(target)?)
        }
        Stmt::Export {
            scope,
            filter,
            target,
        } => super::transfer::export(ctx, scope.as_ref(), filter.as_ref(), &ctx.bind_str(target)?),
        Stmt::Import {
            source,
            renames,
            dry_run,
        } => super::transfer::import(ctx, &ctx.bind_str(source)?, renames, (*dry_run).into()),
        // Provided by editions above this engine (ADR-0026).
        Stmt::Extension { .. }
        | Stmt::CreateDatabase { .. }
        | Stmt::DropDatabase { .. }
        | Stmt::ShowDatabases
        | Stmt::Use { .. }
        | Stmt::Grant { .. }
        | Stmt::Revoke { .. }
        | Stmt::CreateUser { .. }
        | Stmt::AlterUserRole { .. }
        | Stmt::DropUser { .. }
        | Stmt::ShowUsers => Err(DbError::new("4QL-EDITION", &[("name", s.name().into())])),
        Stmt::ShowSlow => {
            let mut out = Outcome::new(v);
            let data: Vec<Value> = ctx
                .engine
                .slow_statements()
                .into_iter()
                .map(|(at, ms, text)| json!({"at": at, "elapsed_ms": ms, "statement": text}))
                .collect();
            rows(&mut out, &["at", "elapsed_ms", "statement"], data);
            let n = out.rows.len() as u64;
            Ok(out.count("slow", n))
        }
        Stmt::Set(_)
        | Stmt::Insert { .. }
        | Stmt::Find(_)
        | Stmt::Get { .. }
        | Stmt::Evidence(_)
        | Stmt::Derive(_)
        | Stmt::ShowOntology { .. }
        | Stmt::CheckGraph { .. }
        | Stmt::Discover { .. }
        | Stmt::Related { .. }
        | Stmt::ProveInsight { .. }
        | Stmt::ProveRecord { .. }
        | Stmt::ProveAbsence { .. }
        | Stmt::ProveFind { .. }
        | Stmt::Update { .. }
        | Stmt::Delete { .. }
        | Stmt::FetchBinary { .. } => Err(DbError::new("4QL-SYNTAX-004", &[])),
    }
}

fn cerr(e: cypher::CypherError, base: usize) -> DbError {
    let mut d = DbError::new(e.code, &[("detail", e.detail.clone())]);
    d.span = Some((base + e.offset, e.len));
    d.detail = e.detail;
    d
}

fn build_index(
    tx: &redb::WriteTransaction,
    coll: &str,
    name: &str,
    path: &DocPath,
    unique: Unique,
) -> Result<u64, DbError> {
    let mut n = 0;
    for id in record_ids(tx, coll)? {
        let Some(d) = load_doc(tx, coll, id)? else {
            continue;
        };
        for val in doc::get_path(&d, path) {
            let vals: Vec<&Value> = match val {
                Value::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            for x in vals {
                let Some(enc) = kv::sortable(x) else { continue };
                if unique.is_on()
                    && !tx
                        .scan(IX_ENTRIES, &key(&[coll.as_bytes(), name.as_bytes(), &enc]))?
                        .is_empty()
                {
                    return Err(DbError::new(
                        "4QL-INDEX-UNIQUE",
                        &[("name", name.to_owned()), ("id", id.to_string())],
                    ));
                }
                kv::put(
                    tx,
                    IX_ENTRIES,
                    &key(&[coll.as_bytes(), name.as_bytes(), &enc, &id.into_bytes()]),
                    &[],
                )?;
                n += 1;
            }
        }
    }
    Ok(n)
}

fn list_indexes(kv: &dyn Kv, coll: &str) -> Result<Vec<Value>, DbError> {
    let mut data = Vec::new();
    for (k, m) in kv.scan(INDEXES, &key(&[coll.as_bytes()]))? {
        let name = split(&k)
            .get(1)
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .unwrap_or_default();
        let meta: Value = serde_json::from_slice(&m).map_err(kv::storage)?;
        let entries = kv
            .scan(IX_ENTRIES, &key(&[coll.as_bytes(), name.as_bytes()]))?
            .len();
        data.push(json!({"name": name, "path": meta["path"], "unique": meta["unique"], "entries": entries}));
    }
    Ok(data)
}

fn describe(ctx: &Ctx<'_>, name: &str) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let meta = collection(&kv, name)?;
    let mut fields: BTreeMap<String, (u64, std::collections::BTreeSet<&'static str>)> =
        BTreeMap::new();
    let mut sample = Value::Null;
    let ids = record_ids(&kv, name)?;
    for id in &ids {
        let Some(d) = load_doc(&kv, name, *id)? else {
            continue;
        };
        if sample.is_null() {
            sample = Value::Object(d.clone());
        }
        walk_fields(&Value::Object(d), String::new(), &mut fields);
    }
    let counts = records::counts_by_collection(&kv, name)?;
    let mut out = Outcome::new(ctx.verbosity);
    for (k, c) in &counts {
        out.counts.insert((*k).to_owned(), *c);
    }
    let data: Vec<Value> = fields
        .into_iter()
        .filter(|(f, _)| !f.starts_with('_'))
        .map(|(f, (c, t))| json!({"field": f, "count": c, "types": t.into_iter().collect::<Vec<_>>().join("|")}))
        .collect();
    out.counts.insert("fields".into(), data.len() as u64);
    rows(&mut out, &["field", "count", "types"], data);
    out.extra.insert(
        "compression".into(),
        meta.get("compression").cloned().unwrap_or(Value::Null),
    );
    out.extra
        .insert("indexes".into(), Value::Array(list_indexes(&kv, name)?));
    out.extra.insert("sample".into(), sample);
    Ok(out.summary(
        "summary.described",
        &[
            ("collection", name.to_owned()),
            ("count", ids.len().to_string()),
        ],
    ))
}

fn walk_fields(
    v: &Value,
    prefix: String,
    out: &mut BTreeMap<String, (u64, std::collections::BTreeSet<&'static str>)>,
) {
    if let Value::Object(m) = v {
        for (k, x) in m {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            let t = match x {
                Value::Null => "null",
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            let e = out.entry(path.clone()).or_default();
            e.0 += 1;
            e.1.insert(t);
            if prefix.split('.').count() < 3 {
                walk_fields(x, path, out);
            }
        }
    }
}

/// Resident set size from `/proc` (Linux); 0 where unavailable.
// shortcut: assumes 4 KiB pages (wrong on some aarch64 kernels), upgrade with a sysconf call if needed.
fn resident_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|t| {
            t.split_whitespace()
                .nth(1)
                .and_then(|p| p.parse::<u64>().ok())
        })
        .map_or(0, |pages| pages * 4096)
}

fn stats(ctx: &Ctx<'_>) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    let mut chunk_refs = 0;
    let mut stored = 0;
    let (mut orphan_chunks, mut orphan_bytes) = (0, 0);
    for (_, v) in kv.scan(CHUNKS, &[])? {
        if let Some((loc, refs)) = records::decode_chunk(&v) {
            chunk_refs += refs;
            if refs > 0 {
                stored += loc.stored as u64;
            } else {
                // Unreferenced: COMPACT frees these.
                orphan_chunks += 1;
                orphan_bytes += loc.stored as u64;
            }
        }
    }
    let mut logical = 0;
    for (_, v) in kv.scan(ATTACHMENTS, &[])? {
        if let Ok(a) = serde_json::from_slice::<Value>(&v)
            && let Some(b) = kv::json_get::<Value>(
                &kv,
                BINARIES,
                a["hash"].as_str().unwrap_or_default().as_bytes(),
            )?
        {
            logical += b["size"].as_u64().unwrap_or(0);
        }
    }
    let mut free_nodes = 0;
    let mut free_relationships = 0;
    let free = Uuid::nil().to_string();
    for (_, v) in kv.scan(NODES, &[])? {
        if let Ok(n) = serde_json::from_slice::<Value>(&v)
            && n.get("owner").and_then(Value::as_str) == Some(free.as_str())
        {
            free_nodes += 1;
        }
    }
    for (_, v) in kv.scan(RELS, &[])? {
        if let Ok(n) = serde_json::from_slice::<Value>(&v)
            && n.get("owner").and_then(Value::as_str) == Some(free.as_str())
        {
            free_relationships += 1;
        }
    }
    let e = ctx.engine;
    let mut out = Outcome::new(ctx.verbosity)
        .count("collections", kv.count(COLLECTIONS)?)
        .count("records", kv.count(RECORDS)?)
        .count("vectors", kv.count(PASSAGES)?)
        .count("nodes", kv.count(NODES)?)
        .count("relationships", kv.count(RELS)?)
        .count("free_nodes", free_nodes)
        .count("free_relationships", free_relationships)
        .count("chunks", kv.count(CHUNKS)?)
        .count("chunk_refs", chunk_refs)
        .count("orphan_chunks", orphan_chunks)
        .count("orphan_bytes", orphan_bytes)
        .count("derive_pending", super::derive::counts(&kv)?.0)
        .count("derive_done", super::derive::counts(&kv)?.1)
        .count("binaries", kv.count(BINARIES)?)
        .count("uploads", kv.count(UPLOADS)?)
        .count("users", kv.count(USERS)?)
        .count("bytes_logical", logical)
        .count("bytes_stored", stored)
        .count(
            "queries",
            e.queries.load(std::sync::atomic::Ordering::Relaxed),
        )
        .count(
            "slow_queries",
            e.slow_queries.load(std::sync::atomic::Ordering::Relaxed),
        )
        .count("uptime_seconds", e.started.elapsed().as_secs())
        .count("db_file_bytes", e.storage_bytes())
        .count("flushes", e.flush_count())
        .count("rss_bytes", resident_bytes());
    out.extra.insert(
        "model".into(),
        json!({"name": e.model.name(), "version": e.model.version(), "dims": e.model.dims()}),
    );
    out.extra
        .insert("format_version".into(), json!(super::FORMAT_VERSION));
    let mut storage = json!({
        "layout": e.storage_layout().name(),
        "tolerance": "local",
    });
    if let Some(p) = e.storage_probe() {
        storage["tolerance"] = json!(p.tolerance.as_str());
        storage["write_fsync_ms"] = json!(p.write_fsync_ms);
        storage["read_ms"] = json!(p.read_ms);
        if let Some(w) = p.warning {
            storage["warning"] = json!(w);
        }
    }
    out.extra.insert("storage".into(), storage);
    let data: Vec<Value> = out
        .counts
        .iter()
        .map(|(k, v)| json!({"counter": k, "value": v}))
        .collect();
    rows(&mut out, &["counter", "value"], data);
    Ok(out.summary("summary.stats", &[]))
}

pub(crate) fn set(ctx: &Ctx<'_>, s: &Setting, session: &mut Session) -> Result<Outcome, DbError> {
    let mut out = Outcome::new(ctx.verbosity);
    match s {
        Setting::Verbosity(v) => session.verbosity = *v,
        Setting::Format(f) => session.format = *f,
        Setting::Language(tag) => match crate::i18n::Lang::parse(tag) {
            Some(l) => session.language = Some(l.tag().to_owned()),
            None => out.warn(
                "I18N-FALLBACK",
                &[
                    ("name", tag.clone()),
                    ("lang", session.lang(None).tag().into()),
                ],
            ),
        },
    }
    Ok(out.summary("summary.session_set", &[]))
}

pub(crate) fn explain(ctx: &Ctx<'_>, s: &Stmt) -> Result<Outcome, DbError> {
    let plan = match s {
        Stmt::Find(f) => records::plan_find(ctx, f)?,
        Stmt::Get { collection: c, .. } => {
            json!({"collection": c, "steps": [{"step": "id_lookup", "est_rows": 1, "est_cost": 1}]})
        }
        Stmt::Update {
            scope: c,
            target,
            join,
            ..
        }
        | Stmt::Delete {
            scope: c,
            target,
            join,
            ..
        } => match target {
            crate::fql::Target::Where(cond) => {
                let f = crate::fql::Find {
                    scope: c.clone(),
                    kind: None,
                    filter: Some(cond.clone()),
                    ret: Vec::new(),
                    order: Vec::new(),
                    skip: None,
                    limit: None,
                    join: join.clone(),
                };
                records::plan_find(ctx, &f)?
            }
            crate::fql::Target::Id(_) => {
                json!({"collection": records::scope_desc(c), "steps": [{"step": "id_lookup", "est_rows": 1, "est_cost": 1}]})
            }
            crate::fql::Target::All => {
                json!({"collection": records::scope_desc(c), "steps": [{"step": "collection_scan"}]})
            }
        },
        Stmt::Cypher { .. } => {
            json!({"steps": [{"step": "graph_pattern_match", "uses": ["label_index", "adjacency_lists", "property_index"]}]})
        }
        _ => return Err(DbError::new("4QL-EXPLAIN-UNSUPPORTED", &[])),
    };
    let n = plan["steps"].as_array().map_or(0, Vec::len);
    let mut out = Outcome::new(ctx.verbosity).summary("summary.plan", &[("count", n.to_string())]);
    let data: Vec<Value> = plan["steps"].as_array().cloned().unwrap_or_default();
    rows(&mut out, &["step", "index", "est_rows", "est_cost"], data);
    out.plan = Some(plan);
    Ok(out)
}

/// A HELP topic: name, syntax and example.
pub type HelpTopic = (&'static str, &'static str, &'static str);

/// HELP topics: syntax and example are 4QL (language-neutral); the description is in the catalog.
pub const HELP_TOPICS: &[HelpTopic] = &[
    (
        "CHECK GRAPH",
        "CHECK GRAPH [ON collection] [KIND metrics|violations|review|all] [TOP n]",
        "CHECK GRAPH ON books KIND violations;",
    ),
    (
        "SHOW ONTOLOGY",
        "SHOW ONTOLOGY [ON collection]",
        "SHOW ONTOLOGY ON books;",
    ),
    (
        "REGENERATE GRAPH",
        "REGENERATE GRAPH [ON collection]",
        "REGENERATE GRAPH ON books;",
    ),
    (
        "SHOW GRAPH RULES",
        "SHOW GRAPH RULES [ON collection]",
        "SHOW GRAPH RULES ON books;",
    ),
    (
        "DERIVE",
        "DERIVE STATUS | DERIVE REBUILD [collection]",
        "DERIVE STATUS;",
    ),
    (
        "PIN GRAPH RULE",
        "PIN GRAPH RULE path ON collection",
        "PIN GRAPH RULE shelf ON books;",
    ),
    (
        "DROP GRAPH RULE",
        "DROP GRAPH RULE path ON collection",
        "DROP GRAPH RULE shelf ON books;",
    ),
    (
        "MARK SECRET",
        "MARK SECRET collection (path)",
        "MARK SECRET books (internal_ref);",
    ),
    (
        "UNMARK SECRET",
        "UNMARK SECRET collection (path)",
        "UNMARK SECRET books (internal_ref);",
    ),
    (
        "SHOW SECRETS",
        "SHOW SECRETS [ON collection]",
        "SHOW SECRETS;",
    ),
    (
        "EXPORT",
        "EXPORT [scope] [WHERE condition] TO 'dir'",
        "EXPORT TO '/var/backups/export1';",
    ),
    (
        "IMPORT",
        "IMPORT FROM 'dir' [RENAME COLLECTION a TO b]... [DRY RUN]",
        "IMPORT FROM '/var/backups/export1' DRY RUN;",
    ),
    (
        "CREATE COLLECTION",
        "CREATE COLLECTION [IF NOT EXISTS] name [COMPRESSION level]",
        "CREATE COLLECTION books COMPRESSION fast;",
    ),
    (
        "ALTER COLLECTION",
        "ALTER COLLECTION name SET COMPRESSION level",
        "ALTER COLLECTION books SET COMPRESSION high;",
    ),
    (
        "DROP COLLECTION",
        "DROP COLLECTION [IF EXISTS] name",
        "DROP COLLECTION books;",
    ),
    ("SHOW COLLECTIONS", "SHOW COLLECTIONS", "SHOW COLLECTIONS;"),
    ("DESCRIBE", "DESCRIBE collection", "DESCRIBE books;"),
    (
        "CREATE INDEX",
        "CREATE [UNIQUE] INDEX [name] ON collection (path)",
        "CREATE INDEX ON books (year);",
    ),
    (
        "REBUILD INDEX",
        "REBUILD INDEX name ON collection",
        "REBUILD INDEX ix_year ON books;",
    ),
    (
        "DROP INDEX",
        "DROP INDEX name ON collection",
        "DROP INDEX ix_year ON books;",
    ),
    (
        "SHOW INDEXES",
        "SHOW INDEXES ON collection",
        "SHOW INDEXES ON books;",
    ),
    (
        "INSERT",
        "INSERT INTO collection DOC {json} NOTE text GRAPH text [BINARY STREAM 'file' [COMPRESSION level]] [, ...]",
        "INSERT INTO books DOC {\"title\": \"Dune\"} NOTE \"A desert planet novel.\" GRAPH $$ SET self:Book $$;",
    ),
    (
        "FIND",
        "FIND IN collection | FIND COLLECTIONS|BINARIES|INDEXES|NODES|RELATIONSHIPS|PASSAGES|CHUNKS [WHERE condition] [RETURN items] [ORDER BY keys] [SKIP n] [LIMIT n]",
        "FIND BINARIES WHERE media_type = 'image/jpeg' RETURN hash, size LIMIT 10;",
    ),
    (
        "JOIN",
        "FIND IN a [AS x] [LEFT] JOIN b [AS y] [ON x.DOC.p = y.DOC.q {AND ...}] [USING FUZZY|NEAR [MIN SCORE n]] [WHERE ...] [RETURN ...]; also UPDATE/DELETE",
        "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name WHERE c.DOC.active = true RETURN o.DOC.number, c.DOC.name;",
    ),
    (
        "GET",
        "GET FROM collection ID 'id' [RETURN items]",
        "GET FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' VERBOSITY full;",
    ),
    (
        "UPDATE",
        "UPDATE collection (ID 'id' | WHERE condition | ALL) [IF VERSION n] action [, action ...]",
        "UPDATE books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' SET DOC.year = 1965;",
    ),
    (
        "DELETE",
        "DELETE FROM collection (ID 'id' | WHERE condition | ALL)",
        "DELETE FROM books WHERE DOC.year < 1900;",
    ),
    (
        "FETCH BINARY",
        "FETCH BINARY FROM collection ID 'id' [RANGE start..end] [TO 'file']",
        "FETCH BINARY FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' TO 'cover.jpg';",
    ),
    (
        "CYPHER",
        "CYPHER $$ MATCH ... RETURN ... $$",
        "CYPHER $$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) $$;",
    ),
    (
        "GRAPH",
        "GRAPH $$ SET self:Label MERGE (n:Label {k: v}) CREATE (self)-[:TYPE]->(n) $$",
        "GRAPH $$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) $$",
    ),
    (
        "EXPLAIN",
        "EXPLAIN statement",
        "EXPLAIN FIND IN books WHERE NOTE NEAR \"desert\";",
    ),
    (
        "ALTER USER",
        "ALTER USER name SET PASSWORD $pw",
        "ALTER USER admin SET PASSWORD $pw;",
    ),
    (
        "CREATE TOKEN",
        "CREATE TOKEN FOR user [EXPIRES 'time']",
        "CREATE TOKEN FOR admin EXPIRES '2027-01-01T00:00:00Z';",
    ),
    (
        "REVOKE TOKEN",
        "REVOKE TOKEN 'id'",
        "REVOKE TOKEN '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27';",
    ),
    (
        "SHOW TOKENS",
        "SHOW TOKENS [FOR user]",
        "SHOW TOKENS FOR admin;",
    ),
    (
        "SET",
        "SET VERBOSITY quiet|brief|full|debug | SET LANGUAGE 'tag' | SET FORMAT text|json",
        "SET LANGUAGE 'pt-BR';",
    ),
    ("HELP", "HELP [statement]", "HELP FIND;"),
    ("STATS", "STATS", "STATS;"),
    ("REINDEX", "REINDEX [collection]", "REINDEX books;"),
    ("COMPACT", "COMPACT", "COMPACT;"),
    (
        "BACKUP",
        "BACKUP TO 'directory'",
        "BACKUP TO '/var/backups/4alldb/2026-12-09';",
    ),
];

fn help(ctx: &Ctx<'_>, topic: Option<&str>) -> Result<Outcome, DbError> {
    let mut out = Outcome::new(ctx.verbosity);
    // What the edition adds comes after, replacing the topics of the same name.
    let extra = ctx.engine.cfg.help;
    let topics: Vec<HelpTopic> = HELP_TOPICS
        .iter()
        .filter(|(n, _, _)| extra.iter().all(|(e, _, _)| e != n))
        .chain(extra)
        .copied()
        .collect();
    match topic {
        None => {
            let data = topics.iter().map(|(t, s, _)| json!({"topic": t, "syntax": s, "description": MsgRef::new(&help_key(t), &[]).key})).collect();
            rows(&mut out, &["topic", "syntax", "description"], data);
            Ok(out
                .count("topics", topics.len() as u64)
                .summary("summary.help", &[("name", "4QL".into())]))
        }
        Some(t) => {
            let t = t.to_ascii_uppercase();
            // The exact name first: `HELP REVOKE` is not `HELP REVOKE TOKEN`.
            let found = topics.iter().find(|(name, _, _)| *name == t).or_else(|| {
                topics.iter().find(|(name, _, _)| {
                    name.starts_with(&format!("{t} ")) || t.starts_with(&format!("{name} "))
                })
            });
            match found {
                Some((name, syntax, example)) => {
                    rows(
                        &mut out,
                        &["topic", "syntax", "example", "description"],
                        vec![
                            json!({"topic": name, "syntax": syntax, "example": example, "description": help_key(name)}),
                        ],
                    );
                    Ok(out
                        .count("topics", 1)
                        .summary("summary.help", &[("name", (*name).to_owned())]))
                }
                None => {
                    let suggestion = topics
                        .iter()
                        .min_by_key(|(n, _, _)| distance(n, &t))
                        .map_or("FIND", |(n, _, _)| n);
                    Err(DbError::new(
                        "4QL-HELP-UNKNOWN",
                        &[("name", t.clone()), ("suggestion", suggestion.to_owned())],
                    ))
                }
            }
        }
    }
}

/// Catalog key of a help description (rendered per language by the output layer).
pub fn help_key(topic: &str) -> String {
    format!("help.{}", topic.to_ascii_lowercase().replace(' ', "_"))
}

fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j] + usize::from(ca != cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Refuses passwords shorter than eight characters.
///
/// # Errors
/// `4QL-PASSWORD-WEAK`.
pub fn check_password(pw: &str) -> Result<(), DbError> {
    if pw.chars().count() < 8 {
        return Err(DbError::new("4QL-PASSWORD-WEAK", &[]));
    }
    Ok(())
}

/// Argon2id hash of a password.
///
/// # Errors
/// Storage error if hashing fails.
pub fn hash_secret(pw: &str) -> Result<String, DbError> {
    argon2::Argon2::default()
        .hash_password(pw.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| kv::storage(e.to_string()))
}

fn new_secret() -> String {
    let mut h = blake3::Hasher::new();
    for _ in 0..4 {
        h.update(&Uuid::new_v4().as_u128().to_le_bytes());
    }
    crate::blob::hex(&h.finalize().as_bytes()[..24])
}

fn user(kv: &dyn Kv, name: &str) -> Result<Map<String, Value>, DbError> {
    kv::json_get(kv, USERS, name.as_bytes())?
        .ok_or_else(|| DbError::new("AUTH-USER-NOT-FOUND", &[("name", name.to_owned())]))
}

pub(crate) fn create_user(
    e: &super::Engine,
    name: &str,
    pw: &str,
    role: Role,
    now: &str,
) -> Result<(), DbError> {
    if !valid_name(name) {
        return Err(DbError::new(
            "AUTH-USER-NOT-FOUND",
            &[("name", name.to_owned())],
        ));
    }
    check_password(pw)?;
    let hash = hash_secret(pw)?;
    let _g = e.write_guard();
    let tx = kv::begin_write(&e.db)?;
    if tx.get(USERS, name.as_bytes())?.is_some() {
        return Err(DbError::new(
            "AUTH-USER-EXISTS",
            &[("name", name.to_owned())],
        ));
    }
    kv::json_put(
        &tx,
        USERS,
        name.as_bytes(),
        &json!({"password_hash": hash, "role": role.as_str(), "created": now}),
    )?;
    tx.commit().map_err(kv::storage)
}

impl super::Engine {
    /// Number of users (0 means the server needs bootstrap credentials, ADR-0009).
    pub fn user_count(&self) -> Result<u64, DbError> {
        kv::read(&self.db)?.count(USERS)
    }

    /// Creates the first administrator (bootstrap).
    pub fn bootstrap_admin(&self, name: &str, password: &str) -> Result<(), DbError> {
        create_user(
            self,
            name,
            password,
            Role::Admin,
            &super::time::rfc3339(self.clock.now()),
        )
    }

    /// Checks a password; returns the user's role. Same error for unknown user and wrong password.
    pub fn authenticate(&self, name: &str, password: &str) -> Result<Role, DbError> {
        let fail = || DbError::new("AUTH-FAILED", &[]);
        let kv = kv::read(&self.db)?;
        let Some(u) = kv::json_get::<Value>(&kv, USERS, name.as_bytes())? else {
            // Burn comparable time so unknown users are not distinguishable by latency.
            let _ = argon2::Argon2::default().verify_password(password.as_bytes(), DUMMY_HASH);
            return Err(fail());
        };
        let hash = u["password_hash"].as_str().unwrap_or_default();
        argon2::Argon2::default()
            .verify_password(password.as_bytes(), hash)
            .map_err(|_| fail())?;
        Role::parse(u["role"].as_str().unwrap_or_default()).ok_or_else(fail)
    }

    /// Checks an API token; returns (user, role).
    pub fn authenticate_token(&self, token: &str) -> Result<(String, Role), DbError> {
        let fail = || DbError::new("AUTH-FAILED", &[]);
        let id = token
            .strip_prefix("4adb_")
            .and_then(|t| t.split('_').next())
            .ok_or_else(fail)?;
        let kv = kv::read(&self.db)?;
        let t = kv::json_get::<Value>(&kv, TOKENS, id.as_bytes())?.ok_or_else(fail)?;
        let digest = crate::blob::hex(blake3::hash(token.as_bytes()).as_bytes());
        if t["secret_hash"].as_str() != Some(digest.as_str()) || t["revoked"] == json!(true) {
            return Err(fail());
        }
        if let Some(exp) = t["expires"].as_str().and_then(super::time::parse_rfc3339)
            && exp <= self.clock.now()
        {
            return Err(fail());
        }
        let user = t["user"].as_str().unwrap_or_default().to_owned();
        let u = kv::json_get::<Value>(&kv, USERS, user.as_bytes())?.ok_or_else(fail)?;
        let role = Role::parse(u["role"].as_str().unwrap_or_default()).ok_or_else(fail)?;
        Ok((user, role))
    }

    /// Current role of a user (sessions re-check it on every statement).
    pub fn role_of(&self, name: &str) -> Result<Option<Role>, DbError> {
        let kv = kv::read(&self.db)?;
        Ok(kv::json_get::<Value>(&kv, USERS, name.as_bytes())?
            .and_then(|u| Role::parse(u["role"].as_str().unwrap_or_default())))
    }
}

const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$5n1ZQSFwFKjvPcEhrm2hwT3Uv9w3D9uWX7b+lVqKj5U";

fn reindex(ctx: &Ctx<'_>, only: Option<&str>) -> Result<Outcome, DbError> {
    let kv0 = kv::read(&ctx.engine.db)?;
    let colls: Vec<String> = match only {
        Some(c) => {
            collection(&kv0, c)?;
            vec![c.to_owned()]
        }
        None => kv0
            .scan(COLLECTIONS, &[])?
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .collect(),
    };
    drop(kv0);
    let model = &ctx.engine.model;
    let (mut recs, mut vecs) = (0u64, 0u64);
    for coll in &colls {
        // New vectors are computed from a snapshot; searches keep using the old ones until the swap (ADR-0010).
        let snap = kv::read(&ctx.engine.db)?;
        let mut fresh = Vec::new();
        for id in record_ids(&snap, coll)? {
            let mut ps = super::vector::passages_of(&snap, id)?;
            for p in &mut ps {
                if p.lang.is_empty() {
                    p.lang = super::lexical::language(&p.text).into();
                }
                p.vector = model.embed(&p.text);
                p.model = model.name().into();
                p.version = model.version();
            }
            fresh.push((id, ps));
        }
        drop(snap);
        let _g = lock(ctx);
        let tx = begin(ctx)?;
        for (id, ps) in &fresh {
            kv::del_prefix(&tx, PASSAGES, &key(&[&id.into_bytes()]))?;
            for p in ps {
                kv::put(
                    &tx,
                    PASSAGES,
                    &super::vector::passage_key(*id, p.source, &p.lang, p.position),
                    &super::vector::encode(p),
                )?;
            }
            recs += 1;
            vecs += ps.len() as u64;
        }
        super::vector::bump_epoch(&tx, coll)?;
        tx.commit().map_err(kv::storage)?;
        ctx.engine.vectors.forget(coll);
    }
    Ok(Outcome::new(ctx.verbosity)
        .count("records", recs)
        .count("vectors", vecs)
        .summary(
            "summary.reindexed",
            &[
                ("count", recs.to_string()),
                ("vectors", vecs.to_string()),
                ("name", format!("{} v{}", model.name(), model.version())),
            ],
        ))
}

fn compact(ctx: &Ctx<'_>) -> Result<Outcome, DbError> {
    let _g = lock(ctx);
    let tx = begin(ctx)?;
    let mut removed = 0u64;
    let mut freed = 0u64;
    // Live chunks by backend: pack compaction must not pull back chunks moved out (FR-89).
    let mut live = std::collections::HashSet::new();
    let mut live_ext = std::collections::HashSet::new();
    for (k, v) in tx.scan(CHUNKS, &[])? {
        match records::decode_chunk(&v) {
            Some((loc, 0)) => {
                kv::del(&tx, CHUNKS, &k)?;
                removed += 1;
                freed += loc.stored as u64;
            }
            Some((loc, _)) => {
                if let Ok(h) = <[u8; 32]>::try_from(k.as_slice()) {
                    if loc.store == crate::blob::Store::Packs {
                        live.insert(h);
                    } else {
                        live_ext.insert(h);
                    }
                }
            }
            None => {}
        }
    }
    let rewritten = ctx
        .engine
        .blobs
        .compact(&live, &mut |hash, loc| {
            kv::put(
                &tx,
                CHUNKS,
                hash,
                &records::encode_chunk(loc, chunk_refs(&tx, hash)),
            )
            .map_err(|e| e.to_string())
        })
        .map_err(|e| kv::storage(e.to_string()))?;
    tx.commit().map_err(kv::storage)?;
    ctx.engine
        .blobs
        .finish_compact(&rewritten)
        .map_err(|e| kv::storage(e.to_string()))?;
    let swept = ctx
        .engine
        .blobs
        .sweep_external(&live_ext)
        .map_err(|e| kv::storage(e.to_string()))?;
    Ok(Outcome::new(ctx.verbosity)
        .count("chunks_removed", removed)
        .count("bytes_freed", freed)
        .count("external_removed", swept)
        .summary(
            "summary.compacted",
            &[("count", removed.to_string()), ("size", freed.to_string())],
        ))
}

fn chunk_refs(kv: &dyn Kv, hash: &[u8; 32]) -> u64 {
    kv.get(CHUNKS, hash)
        .ok()
        .flatten()
        .and_then(|b| records::decode_chunk(&b))
        .map_or(0, |(_, r)| r)
}

fn backup(ctx: &Ctx<'_>, target: &str) -> Result<Outcome, DbError> {
    let dest = std::path::Path::new(target);
    let bad = || DbError::new("ADM-BACKUP-TARGET", &[("name", target.to_owned())]);
    if dest.exists() && std::fs::read_dir(dest).map_err(|_| bad())?.next().is_some() {
        return Err(bad());
    }
    std::fs::create_dir_all(dest.join("packs")).map_err(|_| bad())?;
    let started = std::time::Instant::now();
    let layout = ctx.engine.storage_layout().clone();
    // Consistent snapshot: one read transaction copied into a fresh database, plus pack prefixes.
    let snap = kv::read(&ctx.engine.db)?;
    let counts = snapshot_counts(&snap)?;
    match &layout {
        super::StorageLayout::File => {
            let copy = redb::Database::create(dest.join("db.redb")).map_err(kv::storage)?;
            let tx = kv::begin_write(&copy)?;
            for t in kv::ALL {
                for (k, v) in snap.scan(*t, &[])? {
                    kv::put(&tx, *t, &k, &v)?;
                }
            }
            tx.commit().map_err(kv::storage)?;
            drop(copy);
        }
        super::StorageLayout::Segmented { segment_mib } => {
            let backend =
                super::segmented::SegmentedBackend::open(&dest.join("db.redb.d"), *segment_mib)
                    .map_err(|e| DbError::new(&e.code, &[("detail", e.detail)]))?;
            let copy = redb::Builder::new()
                .create_with_backend(backend.clone())
                .map_err(kv::storage)?;
            let tx = kv::begin_write(&copy)?;
            for t in kv::ALL {
                for (k, v) in snap.scan(*t, &[])? {
                    kv::put(&tx, *t, &k, &v)?;
                }
            }
            tx.commit().map_err(kv::storage)?;
            drop(copy);
            let _ = redb::StorageBackend::close(&backend);
        }
    }
    drop(snap);
    let packs = ctx
        .engine
        .blobs
        .snapshot_sizes()
        .map_err(|e| kv::storage(e.to_string()))?;
    let mut files = Vec::new();
    let mut total = 0u64;
    for (name, size) in packs {
        let src = ctx.engine.blobs.dir().join(&name);
        let dst = dest.join("packs").join(&name);
        let mut r = std::io::Read::take(std::fs::File::open(&src).map_err(kv::storage)?, size);
        let mut w = std::fs::File::create(&dst).map_err(kv::storage)?;
        std::io::copy(&mut r, &mut w).map_err(kv::storage)?;
        w.sync_all().map_err(kv::storage)?;
        files.push(format!("packs/{name}"));
    }
    std::fs::write(
        dest.join("FORMAT"),
        format!("4alldb-format {}\n", super::FORMAT_VERSION),
    )
    .map_err(kv::storage)?;
    std::fs::write(dest.join("STORAGE"), layout.marker()).map_err(kv::storage)?;
    files.push("STORAGE".into());
    match &layout {
        super::StorageLayout::File => files.push("db.redb".into()),
        super::StorageLayout::Segmented { .. } => {
            let mut names: Vec<String> = std::fs::read_dir(dest.join("db.redb.d"))
                .map_err(kv::storage)?
                .filter_map(Result::ok)
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n == "MANIFEST" || n.starts_with("seg-"))
                .collect();
            names.sort();
            for n in names {
                files.push(format!("db.redb.d/{n}"));
            }
        }
    }
    let mut manifest = Vec::new();
    for f in &files {
        let (size, hash) = digest(&dest.join(f)).map_err(kv::storage)?;
        total += size;
        manifest.push(json!({"path": f, "size": size, "blake3": hash}));
    }
    let m = json!({"format": super::FORMAT_VERSION, "created": ctx.now(), "counts": counts, "files": manifest});
    std::fs::write(
        dest.join("MANIFEST.json"),
        serde_json::to_vec_pretty(&m).map_err(kv::storage)?,
    )
    .map_err(kv::storage)?;
    Ok(Outcome::new(ctx.verbosity)
        .count("bytes", total)
        .count("elapsed_ms", started.elapsed().as_millis() as u64)
        .summary(
            "summary.backup",
            &[("name", target.to_owned()), ("size", total.to_string())],
        ))
}

/// Size and BLAKE3 of a file, read as a stream: a pack can be larger than the memory (FR-24).
fn digest(path: &std::path::Path) -> std::io::Result<(u64, String)> {
    let mut hasher = blake3::Hasher::new();
    let size = std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    Ok((size, crate::blob::hex(hasher.finalize().as_bytes())))
}

/// Counts that restore must find again in the restored database (F4.3).
fn snapshot_counts(kv: &dyn Kv) -> Result<Value, DbError> {
    // A backup copies only the tables that hold data: a missing table counts as empty.
    let n = |t| match kv.count(t) {
        Err(e) if e.detail.contains("does not exist") => Ok(0),
        other => other,
    };
    Ok(json!({
        "collections": n(COLLECTIONS)?,
        "records": n(kv::RECORDS)?,
        "vectors": n(PASSAGES)?,
        "nodes": n(NODES)?,
        "relationships": n(kv::RELS)?,
        "chunks": n(CHUNKS)?,
    }))
}

/// What a verified restore found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Bytes copied.
    pub bytes: u64,
    /// Records in the restored database.
    pub records: u64,
}

/// [`restore`] followed by a check of the restored database against the counts in the manifest
/// (`ADM-RESTORE-MISMATCH`); backups made before the counts existed are accepted as before.
pub fn restore_verified(
    from: &std::path::Path,
    data_dir: &std::path::Path,
    force: Overwrite,
) -> Result<RestoreReport, DbError> {
    let bytes = restore(from, data_dir, force)?;
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(from.join("MANIFEST.json")).map_err(kv::storage)?)
            .map_err(kv::storage)?;
    let found = match super::storage::layout_of_dir(data_dir)
        .map_err(kv::storage)?
        .unwrap_or(super::StorageLayout::File)
    {
        super::StorageLayout::File => {
            let db = redb::ReadOnlyDatabase::open(data_dir.join("db.redb")).map_err(kv::storage)?;
            let tx = redb::ReadableDatabase::begin_read(&db).map_err(kv::storage)?;
            snapshot_counts(&tx)?
        }
        super::StorageLayout::Segmented { segment_mib } => {
            let backend =
                super::segmented::SegmentedBackend::open(&data_dir.join("db.redb.d"), segment_mib)
                    .map_err(|e| DbError::new(&e.code, &[("detail", e.detail)]))?;
            let db = redb::Builder::new()
                .open_read_only_with_backend(backend.clone())
                .map_err(kv::storage)?;
            let tx = redb::ReadableDatabase::begin_read(&db).map_err(kv::storage)?;
            let found = snapshot_counts(&tx)?;
            drop(tx);
            drop(db);
            let _ = redb::StorageBackend::close(&backend);
            found
        }
    };
    if let Some(want) = manifest.get("counts").and_then(Value::as_object) {
        for (k, v) in want {
            if found.get(k) != Some(v) {
                return Err(DbError::new(
                    "ADM-RESTORE-MISMATCH",
                    &[
                        ("what", k.clone()),
                        ("expected", v.to_string()),
                        ("found", found.get(k).map_or("-".into(), Value::to_string)),
                    ],
                ));
            }
        }
    }
    Ok(RestoreReport {
        bytes,
        records: found["records"].as_u64().unwrap_or(0),
    })
}

/// Offline compaction of `db.redb`: returns (bytes before, bytes after). Fails while a server holds the file.
pub fn compact_database(data_dir: &std::path::Path) -> Result<(u64, u64), DbError> {
    let layout = super::storage::layout_of_dir(data_dir)
        .map_err(kv::storage)?
        .unwrap_or(super::StorageLayout::File);
    let before = super::store_bytes(data_dir, &layout);
    match &layout {
        super::StorageLayout::File => {
            let mut db = redb::Database::open(data_dir.join("db.redb")).map_err(kv::storage)?;
            db.compact(redb::CompactionMode::Balanced)
                .map_err(kv::storage)?;
        }
        super::StorageLayout::Segmented { segment_mib } => {
            let backend =
                super::segmented::SegmentedBackend::open(&data_dir.join("db.redb.d"), *segment_mib)
                    .map_err(|e| DbError::new(&e.code, &[("detail", e.detail)]))?;
            let mut db = redb::Builder::new()
                .create_with_backend(backend.clone())
                .map_err(kv::storage)?;
            db.compact(redb::CompactionMode::Balanced)
                .map_err(kv::storage)?;
            drop(db);
            let _ = redb::StorageBackend::close(&backend);
        }
    }
    Ok((before, super::store_bytes(data_dir, &layout)))
}

/// Offline restore (UC-19): verifies the manifest and copies a backup into an empty data directory.
pub fn restore(
    from: &std::path::Path,
    data_dir: &std::path::Path,
    force: Overwrite,
) -> Result<u64, DbError> {
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(from.join("MANIFEST.json")).map_err(kv::storage)?)
            .map_err(kv::storage)?;
    if manifest["format"].as_u64().unwrap_or(0) > u64::from(super::FORMAT_VERSION) {
        return Err(DbError::new(
            "SRV-FORMAT-NEWER",
            &[("version", manifest["format"].to_string())],
        ));
    }
    if manifest["format"].as_u64().unwrap_or(0) < u64::from(super::FORMAT_VERSION) {
        return Err(DbError::new(
            "SRV-FORMAT-OLDER",
            &[("version", manifest["format"].to_string())],
        ));
    }
    if data_dir.exists()
        && std::fs::read_dir(data_dir)
            .map_err(kv::storage)?
            .next()
            .is_some()
        && !force.is_on()
    {
        return Err(DbError::new(
            "ADM-BACKUP-TARGET",
            &[("name", data_dir.display().to_string())],
        ));
    }
    for f in manifest["files"].as_array().into_iter().flatten() {
        let path = f["path"].as_str().unwrap_or_default();
        let (_, hash) = digest(&from.join(path)).map_err(kv::storage)?;
        if hash != f["blake3"].as_str().unwrap_or_default() {
            return Err(DbError::new("BIN-CORRUPT", &[("name", path.to_owned())]));
        }
    }
    std::fs::create_dir_all(data_dir.join("packs")).map_err(kv::storage)?;
    let mut total = 0;
    for f in manifest["files"].as_array().into_iter().flatten() {
        let path = f["path"].as_str().unwrap_or_default();
        let dst = data_dir.join(path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(kv::storage)?;
        }
        total += std::fs::copy(from.join(path), dst).map_err(kv::storage)?;
    }
    std::fs::copy(from.join("FORMAT"), data_dir.join("FORMAT")).map_err(kv::storage)?;
    if from.join("STORAGE").is_file() {
        std::fs::copy(from.join("STORAGE"), data_dir.join("STORAGE")).map_err(kv::storage)?;
    }
    Ok(total)
}
