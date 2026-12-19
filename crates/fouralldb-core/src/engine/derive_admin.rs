// SPDX-License-Identifier: AGPL-3.0-only
//! Admin control of the derived layer (ADR-0040, FR-108), `REGENERATE GRAPH` (FR-105) and the
//! secret quarantine (ADR-0042, FR-106).

use super::graph::{self, KvGraph};
use super::kv::{self, DV_RULES, Kv, META, RECORDS};
use super::records::{collection, index_put, load_doc, rec_key, record_ids, refresh_generated};
use super::{Change, Ctx, DbError, DeriveMode, Outcome, discover, evidence};
use crate::cypher::GraphSource;
use crate::fql::DeriveCmd;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// Credential-looking values of one path, over different writes, that close the whole path.
const QUARANTINE_HITS: u64 = 2;
/// Records one `REGENERATE GRAPH` transaction rewrites.
const BATCH: usize = 500;

fn secret_key(coll: &str, path: &str) -> Vec<u8> {
    format!("secret:{coll}\0{path}").into_bytes()
}

fn secret_rows(kv: &dyn Kv, coll: &str) -> Result<Vec<(String, Value)>, DbError> {
    let prefix = secret_key(coll, "");
    Ok(kv
        .scan(META, &prefix)?
        .into_iter()
        .filter_map(|(k, v)| {
            Some((
                String::from_utf8(k.get(prefix.len()..)?.to_vec()).ok()?,
                serde_json::from_slice(&v).ok()?,
            ))
        })
        .collect())
}

/// Top-level fields of `coll` that never reach the generated graph or an insight.
pub(crate) fn quarantined(kv: &dyn Kv, coll: &str) -> Result<HashSet<String>, DbError> {
    Ok(secret_rows(kv, coll)?
        .into_iter()
        .filter(|(_, v)| v["secret"] == true)
        .map(|(p, _)| p)
        .collect())
}

/// Counts the fields of a written document that hold a credential. An oversized value is left
/// unread but is not evidence that the field holds credentials.
pub(crate) fn observe(
    tx: &redb::WriteTransaction,
    coll: &str,
    d: &Map<String, Value>,
) -> Result<(), DbError> {
    let flagged = |v: &Value| {
        v.as_str().is_some_and(|s| {
            crate::secrets::value_signal(s).is_some_and(|x| x != crate::secrets::Signal::TooLong)
        })
    };
    for (k, v) in d.iter().filter(|(k, _)| !k.starts_with('_')) {
        if !(flagged(v) || v.as_array().is_some_and(|a| a.iter().any(flagged))) {
            continue;
        }
        let key = secret_key(coll, k);
        let old = kv::json_get::<Value>(tx, META, &key)?.unwrap_or_default();
        if old["secret"] == true {
            continue;
        }
        let hits = old["hits"].as_u64().unwrap_or(0) + 1;
        kv::json_put(
            tx,
            META,
            &key,
            &json!({"hits": hits, "secret": hits >= QUARANTINE_HITS, "by": "auto"}),
        )?;
    }
    Ok(())
}

/// Removes what is remembered about a collection that is being dropped.
pub(crate) fn forget(tx: &redb::WriteTransaction, coll: &str) -> Result<(), DbError> {
    for (path, _) in secret_rows(tx, coll)? {
        kv::del(tx, META, &secret_key(coll, &path))?;
    }
    for (k, _) in tx.scan(DV_RULES, &kv::key(&[coll.as_bytes()]))? {
        kv::del(tx, DV_RULES, &k)?;
    }
    super::kg::forget(tx, coll)?;
    kv::del(tx, META, format!("discover:last:{coll}").as_bytes())
}

/// The named collection, which must exist, or every collection.
fn names(kv: &dyn Kv, only: Option<&str>) -> Result<Vec<String>, DbError> {
    Ok(match only {
        Some(c) => {
            collection(kv, c)?;
            vec![c.to_owned()]
        }
        None => kv
            .scan(kv::COLLECTIONS, &[])?
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .collect(),
    })
}

fn enabled(ctx: &Ctx<'_>) -> Result<(), DbError> {
    if ctx.engine.cfg.derive == DeriveMode::Off {
        return Err(DbError::new("DRV-DISABLED", &[]));
    }
    Ok(())
}

fn begin(ctx: &Ctx<'_>) -> Result<redb::WriteTransaction, DbError> {
    ctx.engine.db.begin_write().map_err(kv::storage)
}

/// A one-line answer: how many, under `counter`.
fn counted(ctx: &Ctx<'_>, counter: &str, n: u64) -> Outcome {
    Outcome::new(ctx.verbosity)
        .count(counter, n)
        .summary(&format!("summary.{counter}"), &[("count", n.to_string())])
}

fn table(ctx: &Ctx<'_>, counter: &str, cols: &[&str], data: Vec<Value>) -> Outcome {
    let n = data.len() as u64;
    let mut out = counted(ctx, counter, n);
    super::admin::rows(&mut out, cols, data);
    out
}

pub(crate) fn run(ctx: &Ctx<'_>, cmd: &DeriveCmd) -> Result<Outcome, DbError> {
    match cmd {
        DeriveCmd::Regenerate { collection } => regenerate(ctx, collection.as_deref()),
        DeriveCmd::Secret {
            collection: coll,
            path,
            mark,
        } => {
            let field = path.split('.').next().unwrap_or(path);
            let _g = ctx.engine.write_guard();
            let tx = begin(ctx)?;
            collection(&tx, coll)?;
            if *mark {
                kv::json_put(
                    &tx,
                    META,
                    &secret_key(coll, field),
                    &json!({"hits": 0, "secret": true, "by": "mark"}),
                )?;
            } else {
                kv::del(&tx, META, &secret_key(coll, field))?;
            }
            ctx.engine.commit_deferred(tx)?;
            Ok(counted(ctx, if *mark { "marked" } else { "unmarked" }, 1))
        }
        DeriveCmd::ShowSecrets { collection } => {
            let kv = kv::read(&ctx.engine.db)?;
            let mut data = Vec::new();
            for c in names(&kv, collection.as_deref())? {
                for (path, v) in secret_rows(&kv, &c)? {
                    if v["secret"] == true {
                        data.push(json!({"collection": c, "path": path, "by": v["by"]}));
                    }
                }
            }
            Ok(table(ctx, "secrets", &["collection", "path", "by"], data))
        }
        DeriveCmd::ShowRules { collection } => {
            let kv = kv::read(&ctx.engine.db)?;
            let mut data = Vec::new();
            for c in names(&kv, collection.as_deref())? {
                for (k, v) in kv.scan(DV_RULES, &kv::key(&[c.as_bytes()]))? {
                    let (Some(path), Ok(v)) = (
                        kv::split(&k).get(1).map(|p| String::from_utf8_lossy(p)),
                        serde_json::from_slice::<Value>(&v),
                    ) else {
                        continue;
                    };
                    data.push(json!({
                        "collection": c, "path": path, "kind": v["kind"], "state": v["state"],
                        "pinned": v["pinned"] == true, "evidence": v["evidence"], "as_of": v["as_of"],
                    }));
                }
            }
            Ok(table(
                ctx,
                "rules",
                &[
                    "collection",
                    "path",
                    "kind",
                    "state",
                    "pinned",
                    "evidence",
                    "as_of",
                ],
                data,
            ))
        }
        DeriveCmd::Status => {
            let kv = kv::read(&ctx.engine.db)?;
            let (queued, done) = super::derive::counts(&kv)?;
            let mode = match ctx.engine.cfg.derive {
                DeriveMode::Off => "off",
                DeriveMode::Suggest => "suggest",
                DeriveMode::Auto => "auto",
            };
            let row =
                json!({"mode": mode, "queued": queued, "done": done, "rules": kv.count(DV_RULES)?});
            let mut out = Outcome::new(ctx.verbosity)
                .count("queued", queued)
                .count("done", done)
                .summary(
                    "summary.derive_status",
                    &[("mode", mode.into()), ("count", queued.to_string())],
                );
            super::admin::rows(&mut out, &["mode", "queued", "done", "rules"], vec![row]);
            Ok(out)
        }
        DeriveCmd::Rebuild { collection } => {
            enabled(ctx)?;
            let _g = ctx.engine.write_guard();
            let tx = begin(ctx)?;
            let colls = names(&tx, collection.as_deref())?;
            for c in &colls {
                for (k, v) in tx.scan(DV_RULES, &kv::key(&[c.as_bytes()]))? {
                    if !serde_json::from_slice::<Value>(&v).is_ok_and(|v| discover::held(&v)) {
                        kv::del(&tx, DV_RULES, &k)?;
                    }
                }
                let report = discover::evaluate(&tx, c)?;
                discover::store(&tx, c, &report, ctx.engine)?;
                super::kg::forget(&tx, c)?;
                if ctx.engine.cfg.note_graph {
                    super::kg::mature(&tx, ctx.engine, c)?;
                }
            }
            ctx.engine.commit_deferred(tx)?;
            Ok(counted(ctx, "rebuilt", colls.len() as u64))
        }
        DeriveCmd::Rule {
            path,
            collection: coll,
            pin,
        } => {
            enabled(ctx)?;
            let _g = ctx.engine.write_guard();
            let tx = begin(ctx)?;
            collection(&tx, coll)?;
            let key = kv::key(&[coll.as_bytes(), path.as_bytes()]);
            let Some(mut rule) = kv::json_get::<Value>(&tx, DV_RULES, &key)? else {
                return Err(DbError::new("DRV-RULE-NOT-FOUND", &[("id", path.clone())]));
            };
            let (flag, other) = if *pin {
                ("pinned", "dropped")
            } else {
                ("dropped", "pinned")
            };
            rule[flag] = json!(true);
            rule[other] = json!(false);
            rule["state"] = json!(if *pin { "active" } else { "retired" });
            if *pin {
                rule["kind"] = json!("entity");
            }
            kv::json_put(&tx, DV_RULES, &key, &rule)?;
            ctx.engine.commit_deferred(tx)?;
            Ok(counted(ctx, if *pin { "pinned" } else { "dropped" }, 1))
        }
    }
}

/// Rewrites the generated graph of every record that has one with the rules of today. Only a
/// record whose graph really changes gets a new version and a new leaf.
fn regenerate(ctx: &Ctx<'_>, only: Option<&str>) -> Result<Outcome, DbError> {
    let e = ctx.engine;
    let colls = names(&kv::read(&e.db)?, only)?;
    let mut changed = 0u64;
    for coll in &colls {
        let ids = record_ids(&kv::read(&e.db)?, coll)?;
        let note_graph = e.cfg.note_graph && e.cfg.derive != super::DeriveMode::Off;
        let kg_state = if note_graph {
            Some(super::kg::load_state(&kv::read(&e.db)?, coll)?)
        } else {
            None
        };
        for batch in ids.chunks(BATCH) {
            if ctx.cancelled() {
                return Err(DbError::new("SRV-CANCELLED", &[]));
            }
            let _g = e.write_guard();
            let tx = begin(ctx)?;
            let mut changes = Vec::new();
            let mut dirty = false;
            for &id in batch {
                let Some(mut d) = load_doc(&tx, coll, id)? else {
                    continue;
                };
                let marked = graph::anchor_of(&tx, id)?
                    .and_then(|a| KvGraph { kv: &tx }.node(a))
                    .is_some_and(|n| n.props.contains_key("_graph"));
                if !marked {
                    continue;
                }
                let before = evidence::compute(&tx, coll, id, &d)?.hash;
                refresh_generated(&tx, id, coll, &d, None, None, e, kg_state.as_ref())?;
                if evidence::compute(&tx, coll, id, &d)?.hash == before {
                    continue;
                }
                let old = d.clone();
                let version = d.get("_version").and_then(Value::as_u64).unwrap_or(1);
                d.insert("_version".into(), json!(version + 1));
                d.insert("_updated".into(), json!(ctx.now()));
                evidence::record_written(&tx, e, coll, id, &d)?;
                index_put(&tx, coll, id, &d)?;
                kv::json_put(&tx, RECORDS, &rec_key(coll, id), &d)?;
                super::derive::enqueue(&tx, e.cfg.derive, coll, id, "update")?;
                if e.cfg.guard.is_some() {
                    changes.push(Change {
                        collection: coll.clone(),
                        id,
                        before: Some(old),
                        after: Some(d),
                    });
                }
                changed += 1;
                dirty = true;
            }
            // A batch with nothing new is dropped, so the rewrite it rehearsed leaves no trace.
            if dirty {
                e.guard(&tx, &changes)?;
                e.commit_deferred(tx)?;
            }
        }
    }
    Ok(counted(ctx, "regenerated", changed))
}
