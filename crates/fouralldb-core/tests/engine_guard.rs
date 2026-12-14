// SPDX-License-Identifier: AGPL-3.0-only
//! `WriteGuard`: an edition sees every document change inside its transaction and can refuse it
//! (ADR-0026).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::TestDb;
use fouralldb_core::engine::{Change, DbError, EngineConfig, ExtTx, WriteGuard};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Records what it saw; refuses any change that leaves or removes `{"keep": true}`.
#[derive(Debug, Default)]
struct Keeper(Mutex<Vec<String>>);

impl WriteGuard for Keeper {
    fn check(&self, _: &ExtTx<'_>, changes: &[Change]) -> Result<(), DbError> {
        for c in changes {
            let side = |d: &Option<serde_json::Map<String, serde_json::Value>>| {
                d.as_ref().and_then(|d| d.get("n").cloned())
            };
            self.0.lock().unwrap().push(format!(
                "{} {:?}>{:?}",
                c.collection,
                side(&c.before),
                side(&c.after)
            ));
            let kept = |d: &Option<serde_json::Map<String, serde_json::Value>>| {
                d.as_ref()
                    .is_some_and(|d| d.get("keep") == Some(&json!(true)))
            };
            if kept(&c.before) || kept(&c.after) && c.after.as_ref().unwrap()["n"] == json!(0) {
                return Err(DbError::new("MASK-VIOLATION", &[]));
            }
        }
        Ok(())
    }

    fn drop_collection(&self, _: &ExtTx<'_>, name: &str) -> Result<(), DbError> {
        self.0.lock().unwrap().push(format!("drop {name}"));
        Ok(())
    }
}

fn db(keeper: &Arc<Keeper>) -> TestDb {
    let guard: Arc<dyn WriteGuard> = keeper.clone();
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        guard: Some(guard),
        ..EngineConfig::default()
    });
    db.run("CREATE COLLECTION a");
    db
}

const INSERT: &str = "INSERT INTO a DOC";
const REST: &str = "NOTE 'x' GRAPH $$SET self:A$$";

// @fr FR-03 @id TEST-INT-guard-001 @type INT
#[test]
fn a_refused_insert_update_delete_or_drop_leaves_everything_as_it_was() {
    let keeper = Arc::new(Keeper::default());
    let mut db = db(&keeper);
    let batch = format!("{INSERT} {{\"n\": 1}} {REST}, DOC {{\"n\": 0, \"keep\": true}} {REST}");
    assert_eq!(db.code(&batch), "MASK-VIOLATION");
    assert_eq!(db.run("FIND IN a").rows.len(), 0);
    db.run(&format!("{INSERT} {{\"n\": 2, \"keep\": true}} {REST}"));
    for q in [
        "UPDATE a WHERE DOC.n = 2 SET DOC.n = 3",
        "DELETE FROM a WHERE DOC.n = 2",
        "DROP COLLECTION a",
    ] {
        assert_eq!(db.code(q), "MASK-VIOLATION", "{q}");
    }
    assert_eq!(db.run("FIND IN a RETURN DOC.n").rows[0]["DOC.n"], json!(2));
}

// @fr FR-03 @id TEST-INT-guard-002 @type INT
#[test]
fn the_guard_sees_both_sides_of_every_change() {
    let keeper = Arc::new(Keeper::default());
    let mut db = db(&keeper);
    db.run(&format!("{INSERT} {{\"n\": 1}} {REST}"));
    db.run("UPDATE a WHERE DOC.n = 1 SET DOC.n = 2");
    db.run("DELETE FROM a WHERE DOC.n = 2");
    db.run("DROP COLLECTION a");
    let seen = keeper.0.lock().unwrap().join("; ");
    assert_eq!(
        seen,
        "a None>Some(Number(1)); a Some(Number(1))>Some(Number(2)); a Some(Number(2))>None; drop a"
    );
}

// @fr FR-03 @id TEST-SEC-guard-003 @type SEC
#[test]
fn data_that_needs_masks_is_refused_by_an_engine_without_them() {
    let db = TestDb::new();
    db.engine
        .ext_update(|tx| tx.require_feature(fouralldb_core::engine::MASKS))
        .unwrap();
    let TestDb { dir, engine, .. } = db;
    drop(engine);
    let err =
        fouralldb_core::engine::Engine::open(dir.path(), EngineConfig::default()).unwrap_err();
    assert_eq!(err.code, "SRV-EDITION-REQUIRED");
}

// @fr FR-91 @id TEST-SEC-guard-004 @type SEC
#[test]
fn a_bundle_that_requires_masks_is_not_imported() {
    let mut src = TestDb::new();
    src.run("CREATE COLLECTION a");
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().join("b").display().to_string();
    src.run(&format!("EXPORT TO '{dir}'"));
    let path = format!("{dir}/manifest.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    m["requires"] = json!(["masks"]);
    std::fs::write(&path, m.to_string()).unwrap();
    let mut dst = TestDb::new();
    assert_eq!(
        dst.code(&format!("IMPORT FROM '{dir}'")),
        "SRV-EDITION-REQUIRED"
    );
    assert_eq!(dst.run("SHOW COLLECTIONS").rows.len(), 0);
}
