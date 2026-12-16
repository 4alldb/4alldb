// SPDX-License-Identifier: AGPL-3.0-only
//! Foundation of evidence and discovery (ADR-0040, ADR-0044): data format 3 and the change queue.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{DeriveMode, Engine, EngineConfig};

const INS: &str = r#"INSERT INTO books DOC {"title": "A"} NOTE "Nota." "#;

/// The queue exists only in `auto` mode.
/// Por quê (2026-12-16): these tests ran with the default `suggest`, where nothing consumes the
/// queue; the requester asked for the lightest possible INSERT, so it is no longer written there.
fn queued() -> TestDb {
    TestDb::with_config(EngineConfig {
        workers: 2,
        derive: DeriveMode::Auto,
        ..EngineConfig::default()
    })
}

// @id TEST-INT-found-001 @fr FR-115 @type INTEGRATION
#[test]
fn a_format_2_directory_is_refused_untouched_with_a_hint_to_export_and_import() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("FORMAT"), "4alldb-format 2\n").unwrap();
    let e = Engine::open(dir.path(), EngineConfig::default()).unwrap_err();
    assert_eq!(e.code, "SRV-FORMAT-OLDER");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("FORMAT")).unwrap(),
        "4alldb-format 2\n"
    );
    assert!(!dir.path().join("db.redb").exists(), "nothing was created");
    for catalog in [
        include_str!("../i18n/en-US.toml"),
        include_str!("../i18n/pt-BR.toml"),
    ] {
        let hint = catalog
            .lines()
            .find(|l| l.starts_with("\"hint.SRV-FORMAT-OLDER\""))
            .unwrap();
        assert!(hint.contains("EXPORT") && hint.contains("IMPORT"), "{hint}");
    }
}

// @id TEST-INT-found-002 @fr FR-115 @type INTEGRATION
#[test]
fn a_new_directory_is_written_in_format_3() {
    let db = TestDb::new();
    assert_eq!(
        std::fs::read_to_string(db.dir.path().join("FORMAT")).unwrap(),
        "4alldb-format 3\n"
    );
}

// @id TEST-INT-found-003 @fr FR-107 @type INTEGRATION
#[test]
fn every_record_write_queues_one_change_and_a_step_drains_them_in_order() {
    let mut db = queued();
    db.books();
    let a = db.run(INS).ids[0].clone();
    let b = db.run(INS).ids[0].clone();
    db.run(&format!("UPDATE books ID '{a}' SET DOC.title = 'B'"));
    db.run(&format!("DELETE FROM books ID '{b}'"));
    assert_eq!(db.stat("derive_pending"), 4);
    assert_eq!(db.stat("derive_done"), 0);
    let first = db.engine.derive_step(3).unwrap();
    assert_eq!(first, 3);
    assert_eq!(db.stat("derive_pending"), 1);
    assert_eq!(db.engine.derive_step(100).unwrap(), 1);
    assert_eq!((db.stat("derive_pending"), db.stat("derive_done")), (0, 4));
    assert_eq!(
        db.engine.derive_step(100).unwrap(),
        0,
        "an empty queue is a no-op"
    );
}

// @id TEST-INT-found-004 @fr FR-107 @fr FR-03 @type INTEGRATION
#[test]
fn a_write_that_fails_queues_nothing() {
    let mut db = queued();
    db.books();
    db.run(INS);
    let before = db.stat("derive_pending");
    let e = db.code(r#"INSERT INTO books DOC {"t": 1} NOTE 'n' GRAPH $$CREATE (self)-[:X->(n)$$"#);
    assert_eq!(e, "4QL-CYPHER-SYNTAX");
    assert_eq!(db.stat("derive_pending"), before);
}

// @id TEST-INT-found-005 @fr FR-107 @type INTEGRATION
#[test]
fn with_derive_off_or_suggest_nothing_is_queued() {
    let mut suggest = TestDb::new();
    suggest.books();
    suggest.run(INS);
    assert_eq!(suggest.stat("derive_pending"), 0);
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        derive: DeriveMode::Off,
        ..EngineConfig::default()
    });
    db.books();
    db.run(INS);
    assert_eq!(db.stat("derive_pending"), 0);
}

// @id TEST-INT-found-006 @fr FR-107 @fr NFR-03 @type INTEGRATION
#[test]
fn queued_changes_survive_a_restart_and_keep_their_order() {
    let mut db = queued();
    db.books();
    db.run(INS);
    db.run(INS);
    let mut db = db.reopen();
    assert_eq!(db.stat("derive_pending"), 2);
    db.run(INS); // reopened in `suggest`: adds nothing
    assert_eq!(db.stat("derive_pending"), 2);
    assert_eq!(db.engine.derive_step(100).unwrap(), 2);
}

// @id TEST-INT-found-007 @fr FR-107 @type INTEGRATION
#[test]
fn dropping_a_collection_queues_a_change_per_record() {
    let mut db = queued();
    db.books();
    db.run(INS);
    db.run(INS);
    db.engine.derive_step(100).unwrap();
    db.run("DROP COLLECTION books");
    assert_eq!(db.stat("derive_pending"), 2);
}

// @id TEST-INT-found-008 @fr FR-107 @type INTEGRATION
// Inventory of write paths: every statement that changes a record queues exactly one change.
#[test]
fn every_kind_of_update_queues_a_change() {
    let mut db = queued();
    db.books();
    let a = db.run(INS).ids[0].clone();
    db.engine.derive_step(100).unwrap();
    for (n, q) in [
        format!("UPDATE books ID '{a}' SET DOC.x = 1"),
        format!("UPDATE books ID '{a}' UNSET DOC.x"),
        format!("UPDATE books ID '{a}' REPLACE DOC {{\"y\": 2}}"),
        format!("UPDATE books ID '{a}' NOTE 'outra nota'"),
        format!("UPDATE books ID '{a}' GRAPH $$ SET self:Livro $$"),
    ]
    .iter()
    .enumerate()
    {
        db.run(q);
        assert_eq!(db.stat("derive_pending"), n as u64 + 1, "{q}");
    }
}

// @id TEST-INT-found-009 @fr FR-107 @type INTEGRATION
#[test]
fn a_statement_that_matches_nothing_queues_nothing() {
    let mut db = queued();
    db.books();
    db.run(INS);
    db.engine.derive_step(100).unwrap();
    db.run("UPDATE books WHERE DOC.title = 'nope' SET DOC.x = 1");
    db.run("DELETE FROM books WHERE DOC.title = 'nope'");
    assert_eq!(db.stat("derive_pending"), 0);
}
