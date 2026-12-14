// SPDX-License-Identifier: AGPL-3.0-only
//! Restore primitives (FR-90, FR-91): records found by their former ID, and graph elements
//! re-created from JSON exactly once, with no Cypher built from values.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::TestDb;
use fouralldb_core::fql::{Arg, Stmt};
use serde_json::{Value, json};

fn insert_from(db: &mut TestDb, old: &str) -> String {
    let mut stmt =
        fouralldb_core::fql::parse("INSERT INTO books DOC {} NOTE 'x' GRAPH $$SET self:B$$")
            .unwrap();
    let Stmt::Insert { records, .. } = &mut stmt.kind else {
        unreachable!()
    };
    records[0].doc = Arg::Lit(json!({"title": old}));
    records[0].origin = Some(json!({"id": old}));
    db.engine
        .execute(&stmt, &mut db.session, &Default::default(), None)
        .unwrap()
        .ids
        .remove(0)
}

fn count(db: &mut TestDb, cypher: &str) -> Value {
    db.run(&format!("CYPHER $${cypher}$$")).rows[0]["c"].clone()
}

// @fr FR-91 @id TEST-INT-restore-001 @type INT
#[test]
fn a_record_is_found_by_its_former_id_until_it_is_deleted() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION books");
    let new = insert_from(&mut db, "old-1");
    let (coll, id) = db.engine.record_by_origin("old-1").unwrap().unwrap();
    assert_eq!((coll.as_str(), id.to_string()), ("books", new.clone()));
    db.run(&format!("DELETE FROM books WHERE ID = '{new}'"));
    assert!(db.engine.record_by_origin("old-1").unwrap().is_none());
}

// @fr FR-91 @id TEST-INT-restore-002 @type INT
#[test]
fn restoring_the_graph_twice_creates_each_element_once() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION books");
    insert_from(&mut db, "a");
    insert_from(&mut db, "b");
    let tag = json!({"name": "it's `$$` ação"});
    let graph = json!({
        "labels": ["Good"],
        "props": {"rank": 1},
        "nodes": [{"key": "n1", "labels": ["Person"], "props": {"name": "O'Neil"}}],
        "rels": [
            {"type": "BY", "from": "self", "to": "n1", "props": {}},
            {"type": "CITES", "from": "self", "to": "rec:b", "props": {"page": 3}},
            {"type": "HAS", "from": "self", "to": "node:9", "props": {}}
        ]
    });
    for _ in 0..2 {
        let e = &db.engine;
        let node = json!({"key": "node:9", "labels": ["Tag"], "props": tag, "free": true});
        e.restore_nodes("d1", &[node]).unwrap();
        e.restore_graphs("d1", &[json!({"record": "a", "graph": graph})])
            .unwrap();
        let rel = json!({"n": 0, "type": "NEAR", "from": "node:9", "to": "rec:a", "props": {}});
        e.restore_relationships("d1", &[rel]).unwrap();
    }
    assert_eq!(count(&mut db, "MATCH (t:Tag) RETURN count(t) AS c"), 1);
    assert_eq!(count(&mut db, "MATCH (p:Person) RETURN count(p) AS c"), 1);
    assert_eq!(
        count(
            &mut db,
            "MATCH (:Good)-[r:CITES]->(:B) RETURN count(r) AS c"
        ),
        1
    );
    assert_eq!(
        count(
            &mut db,
            "MATCH (:Tag)-[r:NEAR]->(:Good) RETURN count(r) AS c"
        ),
        1
    );
    let name = db.run("CYPHER $$MATCH (:Good)-[:HAS]->(t:Tag) RETURN t.name AS c$$");
    assert_eq!(name.rows[0]["c"], tag["name"]);
}

// @fr FR-91 @id TEST-INT-restore-003 @type INT
#[test]
fn a_graph_pointing_to_a_missing_element_is_refused_and_changes_nothing() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION books");
    insert_from(&mut db, "a");
    let graph = json!({"labels": ["Good"], "props": {}, "nodes": [],
        "rels": [{"type": "CITES", "from": "self", "to": "rec:ghost", "props": {}}]});
    let one = json!({"record": "a", "graph": graph});
    let err = db.engine.restore_graphs("d1", &[one]).unwrap_err();
    assert_eq!(err.code, "IMP-GRAPH");
    assert_eq!(count(&mut db, "MATCH (g:Good) RETURN count(g) AS c"), 0);
}

// @fr FR-91 @id TEST-INT-restore-004 @type INT
// Why: notes stored before today's rule (only punctuation or emoji) must survive a restore.
#[test]
fn a_restored_record_keeps_a_note_that_a_new_insert_refuses() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION books");
    let mut stmt =
        fouralldb_core::fql::parse("INSERT INTO books DOC {} NOTE '...' GRAPH $$SET self:B$$")
            .unwrap();
    let err = db
        .engine
        .execute(&stmt, &mut db.session, &Default::default(), None)
        .unwrap_err();
    assert_eq!(err.code, "4QL-NOTE-EMPTY");
    let Stmt::Insert { records, .. } = &mut stmt.kind else {
        unreachable!()
    };
    records[0].origin = Some(json!({"id": "old"}));
    let id = db
        .engine
        .execute(&stmt, &mut db.session, &Default::default(), None)
        .unwrap()
        .ids
        .remove(0);
    let note = db.run(&format!("GET FROM books ID '{id}' RETURN NOTE"));
    assert_eq!(note.rows[0]["NOTE"], json!("..."));
}
