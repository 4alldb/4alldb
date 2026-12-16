// SPDX-License-Identifier: AGPL-3.0-only
//! Admin control of the derived layer and of the secret quarantine (ADR-0040..0043,
//! FR-105..FR-108).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{DeriveMode, EngineConfig};
use serde_json::{Value, json};

fn auto() -> TestDb {
    TestDb::with_config(EngineConfig {
        derive: DeriveMode::Auto,
        ..EngineConfig::default()
    })
}

/// `n` books whose `shelf` repeats (an entity no lexicon names).
fn books(db: &mut TestDb, n: usize) {
    db.run("CREATE COLLECTION books");
    for i in 0..n {
        let doc = json!({"title": format!("Livro {i}"), "shelf": format!("estante {}", i % 7)});
        db.run_with(
            "INSERT INTO books DOC $d NOTE 'um livro'",
            json!({"d": doc}),
            None,
        );
    }
}

fn shelf_links(db: &mut TestDb) -> usize {
    db.run("CYPHER 'MATCH (r:Record)-[:HAS_SHELF]->(e) RETURN e.key'")
        .rows
        .len()
}

fn rule_state(db: &mut TestDb, path: &str) -> Option<String> {
    db.run("SHOW GRAPH RULES ON books")
        .rows
        .iter()
        .find(|r| r["path"] == path)
        .map(|r| r["state"].as_str().unwrap().to_owned())
}

// @id TEST-INT-dadm-001 @fr FR-105 @type INT
#[test]
fn regenerate_graph_applies_matured_rules_to_older_records() {
    let mut db = auto();
    books(&mut db, 40);
    db.run("DERIVE REBUILD books");
    assert_eq!(shelf_links(&mut db), 0, "stored before the rule: untouched");
    let before = db.run("EVIDENCE STATUS").counts["tree_size"];
    let out = db.run("REGENERATE GRAPH ON books");
    assert_eq!(out.counts["regenerated"], 40);
    assert_eq!(shelf_links(&mut db), 40);
    assert_ne!(
        db.run("EVIDENCE STATUS").counts["tree_size"],
        before,
        "a new leaf per changed graph"
    );
    let check = db.run("EVIDENCE CHECK books");
    assert_eq!(check.counts["divergences"], 0, "{:?}", check.rows);
    // Nothing changed since: running it again writes nothing.
    assert_eq!(db.run("REGENERATE GRAPH").counts["regenerated"], 0);
}

// @id TEST-INT-dadm-002 @fr FR-108 @type INT
#[test]
fn a_dropped_rule_stays_off_and_a_pinned_rule_stays_on() {
    let mut db = auto();
    books(&mut db, 40);
    db.run("DERIVE REBUILD books");
    assert_eq!(rule_state(&mut db, "shelf").as_deref(), Some("active"));
    db.run("DROP GRAPH RULE shelf ON books");
    db.run("DERIVE REBUILD books");
    assert_eq!(rule_state(&mut db, "shelf").as_deref(), Some("retired"));
    db.run("INSERT INTO books DOC {\"shelf\": \"estante 1\"} NOTE 'outro'");
    assert_eq!(shelf_links(&mut db), 0);

    db.run("PIN GRAPH RULE title ON books");
    db.run("DISCOVER ON books");
    assert_eq!(rule_state(&mut db, "title").as_deref(), Some("active"));
    let e = db.try_run("DROP GRAPH RULE nothing ON books").unwrap_err();
    assert_eq!(e.code, "DRV-RULE-NOT-FOUND");
}

// @id TEST-INT-dadm-003 @fr FR-107 @type INT
#[test]
fn derive_status_reports_the_queue_and_the_rules() {
    let mut db = auto();
    books(&mut db, 3);
    let row = db.run("DERIVE STATUS").rows[0].clone();
    assert_eq!(row["mode"], "auto");
    assert_eq!(row["queued"], 3);
    db.engine.derive_step(10).unwrap();
    let row = db.run("DERIVE STATUS").rows[0].clone();
    assert_eq!(
        (row["queued"].as_u64(), row["done"].as_u64()),
        (Some(0), Some(3))
    );
}

fn graph_values(db: &mut TestDb, rel: &str) -> Vec<Value> {
    db.run(&format!(
        "CYPHER 'MATCH (r:Record)-[:{rel}]->(e) RETURN e.key AS k'"
    ))
    .rows
    .iter()
    .map(|r| r["k"].clone())
    .collect()
}

// @id TEST-INT-dadm-004 @fr FR-106 @type INT
#[test]
fn a_field_that_twice_holds_a_credential_is_quarantined_until_unmarked() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notes");
    let insert = |db: &mut TestDb, v: String| {
        db.run_with(
            "INSERT INTO notes DOC $d NOTE 'x'",
            json!({"d": {"editora": v}}),
            None,
        );
    };
    // Assembled at run time so no scanner takes the file for a leak.
    let fake = format!("ghp_{}", "a1B2".repeat(9));
    insert(&mut db, fake.clone());
    insert(&mut db, fake);
    insert(&mut db, "Editora Azul".into());
    assert!(
        graph_values(&mut db, "HAS_EDITORA").is_empty(),
        "the whole path is closed, the harmless value too"
    );
    let rows = db.run("SHOW SECRETS ON notes").rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0]["path"].as_str(), rows[0]["by"].as_str()),
        (Some("editora"), Some("auto"))
    );
    assert!(
        !format!("{rows:?}").contains("ghp_"),
        "paths only, never values"
    );
    db.run("UNMARK SECRET notes (editora)");
    insert(&mut db, "Editora Verde".into());
    assert_eq!(
        graph_values(&mut db, "HAS_EDITORA"),
        vec![json!("editora verde")]
    );
}

// @id TEST-INT-dadm-005 @fr FR-106 @type INT
#[test]
fn a_marked_path_reaches_neither_the_graph_nor_the_insights() {
    let mut db = auto();
    db.run("CREATE COLLECTION books");
    db.run("MARK SECRET books (shelf)");
    for i in 0..40 {
        db.run_with(
            "INSERT INTO books DOC $d NOTE 'um livro'",
            json!({"d": {"shelf": format!("estante {}", i % 7), "editora": "Azul"}}),
            None,
        );
    }
    let found = db.run("DISCOVER ON books").rows;
    assert!(!format!("{found:?}").contains("estante"), "{found:?}");
    assert!(found.iter().all(|r| r["subject"] != "shelf"));
    db.run("REGENERATE GRAPH");
    assert_eq!(shelf_links(&mut db), 0);
    assert_eq!(db.run("SHOW SECRETS").rows[0]["by"], "mark");
}

// @id TEST-INT-dadm-006 @fr FR-106 @type INT
#[test]
fn only_an_admin_changes_the_derived_layer_or_the_quarantine() {
    let mut db = auto();
    books(&mut db, 1);
    db.session.role = fouralldb_core::fql::Role::Write;
    for s in [
        "REGENERATE GRAPH",
        "MARK SECRET books (shelf)",
        "UNMARK SECRET books (shelf)",
        "SHOW SECRETS",
        "DERIVE REBUILD",
        "DROP GRAPH RULE shelf ON books",
        "PIN GRAPH RULE shelf ON books",
    ] {
        assert_eq!(db.try_run(s).unwrap_err().code, "AUTH-FORBIDDEN", "{s}");
    }
    db.run("DERIVE STATUS");
    db.run("SHOW GRAPH RULES");
}

fn count(db: &mut TestDb, q: &str) -> usize {
    db.run(q).rows.len()
}

// @id TEST-INT-dadm-007 @fr FR-107 @type INT
#[test]
fn the_derived_layer_is_seen_only_when_asked_for_and_writes_nothing() {
    let mut db = auto();
    books(&mut db, 40);
    db.run("DERIVE REBUILD books");
    let plain = "CYPHER 'MATCH (r:Record)-[:HAS_SHELF]->(e) RETURN e.key'";
    let layered = "CYPHER 'MATCH (r:Record)-[:HAS_SHELF]->(e) RETURN e.key' WITH DERIVED FRESH";
    let size = db.run("EVIDENCE STATUS").counts["tree_size"];
    let out = db.run(layered);
    assert_eq!(out.rows.len(), 40);
    assert_eq!(out.extra["derived"]["lag"], 0);
    assert_eq!(count(&mut db, plain), 0, "the default answer never changes");
    assert_eq!(db.run("EVIDENCE STATUS").counts["tree_size"], size);
    // Records sharing a derived entity are one hop apart.
    let q = "CYPHER 'MATCH (a:Record)-[:HAS_SHELF]->(:Entity {key: \"estante 1\"})<-[:HAS_SHELF]-(b) RETURN b' WITH DERIVED";
    assert_eq!(count(&mut db, q), 30);
    // The same in a FIND condition.
    let find = "FIND IN books WHERE GRAPH MATCH (self)-[:HAS_SHELF]->(:Entity {key: 'estante 1'})";
    assert_eq!(count(&mut db, find), 0);
    assert_eq!(count(&mut db, &format!("{find} WITH DERIVED")), 6);
    assert_eq!(
        db.try_run(&format!("PROVE {find} WITH DERIVED"))
            .unwrap_err()
            .code,
        "EVD-SCOPE"
    );
}

// @id TEST-INT-dadm-008 @fr FR-107 @type INT
#[test]
fn a_record_already_linked_is_not_linked_again_by_the_derived_layer() {
    let mut db = auto();
    books(&mut db, 40);
    db.run("DERIVE REBUILD books");
    db.run("REGENERATE GRAPH");
    let q = "CYPHER 'MATCH (r:Record)-[:HAS_SHELF]->(e) RETURN e.key' WITH DERIVED";
    assert_eq!(count(&mut db, q), 40);
}
