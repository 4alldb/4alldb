// SPDX-License-Identifier: AGPL-3.0-only
//! Evidence in the engine (ADR-0034, ADR-0035, FR-113, FR-114): one leaf per record write, in
//! the writer's transaction, and bundles a client verifies offline.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{EngineConfig, EvidenceMode};
use fouralldb_evidence::bundle::{self, BundleError};
use fouralldb_evidence::{b64, checkpoint::VerifyError};

const INS: &str =
    r#"INSERT INTO books DOC {"title": "Duna", "tags": ["ecologia"]} NOTE "Política e ecologia." "#;

fn public_key(db: &mut TestDb) -> Vec<u8> {
    let o = db.run("EVIDENCE STATUS");
    b64::decode(o.extra["evidence"]["public_key"].as_str().unwrap()).unwrap()
}

fn bundle_of(db: &mut TestDb, q: &str) -> String {
    let o = db.run(q);
    serde_json::to_string(&o.extra["evidence"]).unwrap()
}

fn verified(db: &mut TestDb, q: &str) -> bundle::Report {
    let pk = public_key(db);
    let text = bundle_of(db, q);
    bundle::verify(&bundle::parse(&text, 1 << 22).unwrap(), &pk)
        .unwrap_or_else(|e| panic!("{q}: {e:?}\n{text}"))
}

// @id TEST-INT-evid-001 @fr FR-113 @type INTEGRATION
#[test]
fn an_inserted_record_is_provable_and_the_bundle_verifies_offline_with_the_published_key() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    let r = verified(&mut db, &format!("PROVE RECORD FROM books ID '{id}'"));
    assert_eq!((r.records, r.payloads, r.scope.as_str()), (1, 0, "hash"));
    let r = verified(
        &mut db,
        &format!("PROVE RECORD FROM books ID '{id}' WITH PAYLOAD"),
    );
    assert_eq!((r.records, r.payloads, r.scope.as_str()), (1, 1, "payload"));
}

// @id TEST-INT-evid-002 @fr FR-113 @type INTEGRATION
#[test]
fn a_bundle_does_not_verify_with_another_key_or_after_one_byte_changes() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    let text = bundle_of(
        &mut db,
        &format!("PROVE RECORD FROM books ID '{id}' WITH PAYLOAD"),
    );
    let pk = public_key(&mut db);
    let other = fouralldb_evidence::checkpoint::Signer::from_seed(&[3; 32]).public_key();
    let b = bundle::parse(&text, 1 << 22).unwrap();
    assert_eq!(
        bundle::verify(&b, &other),
        Err(BundleError::Checkpoint(VerifyError::Key))
    );
    let tampered = text.replacen("Duna", "Dune", 1);
    assert_eq!(
        bundle::verify(&bundle::parse(&tampered, 1 << 22).unwrap(), &pk),
        Err(BundleError::Witness(0))
    );
}

// @id TEST-INT-evid-003 @fr FR-113 @type INTEGRATION
#[test]
fn every_update_adds_a_leaf_and_the_proof_follows_the_current_version() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    let before = db.run("EVIDENCE STATUS").counts["leaves"];
    db.run(&format!("UPDATE books ID '{id}' SET DOC.year = 1965"));
    db.run(&format!("UPDATE books ID '{id}' NOTE 'Outra nota.'"));
    db.run(&format!(
        "UPDATE books ID '{id}' GRAPH $$ SET self:Livro $$"
    ));
    assert_eq!(db.run("EVIDENCE STATUS").counts["leaves"], before + 3);
    let o = db.run(&format!("PROVE RECORD FROM books ID '{id}'"));
    assert_eq!(
        o.extra["evidence"]["proofs"][0]["version"],
        serde_json::json!(4)
    );
    verified(
        &mut db,
        &format!("PROVE RECORD FROM books ID '{id}' WITH PAYLOAD"),
    );
}

// @id TEST-INT-evid-004 @fr FR-113 @type INTEGRATION
#[test]
fn a_deleted_record_has_a_tombstone_and_cannot_be_proved_as_present() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    db.run(&format!("DELETE FROM books ID '{id}'"));
    assert_eq!(
        db.code(&format!("PROVE RECORD FROM books ID '{id}'")),
        "EVD-TOMBSTONED"
    );
    let r = verified(
        &mut db,
        &format!("PROVE ABSENCE RECORD FROM books ID '{id}'"),
    );
    assert_eq!(r.scope, "tombstone");
    let live = db.run(INS).ids[0].clone();
    assert_eq!(
        db.code(&format!("PROVE ABSENCE RECORD FROM books ID '{live}'")),
        "EVD-NOT-TOMBSTONED"
    );
    assert_eq!(
        db.code("PROVE RECORD FROM books ID '018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a6b'"),
        "EVD-NOT-FOUND"
    );
}

// @id TEST-INT-evid-005 @fr FR-113 @type INTEGRATION
#[test]
fn evidence_check_finds_no_divergence_after_every_kind_of_write() {
    let mut db = TestDb::new();
    db.books();
    let a = db.run(INS).ids[0].clone();
    let b = db.run(INS).ids[0].clone();
    db.run(&format!("UPDATE books ID '{a}' SET DOC.x = 1"));
    db.run(&format!("UPDATE books ID '{a}' GRAPH $$ SET self:Livro MERGE (t:Tag {{name: 'x'}}) CREATE (self)-[:T]->(t) $$"));
    db.run(&format!("DELETE FROM books ID '{b}'"));
    db.run("CREATE COLLECTION films");
    db.run(
        r#"INSERT INTO films DOC {"title": "Dune (1984)"} NOTE "Filme." GRAPH $$ SET self:Film $$"#,
    );
    let o = db.run("EVIDENCE CHECK");
    assert_eq!(o.counts["divergences"], 0, "{:?}", o.rows);
    assert_eq!(o.counts["checked"], 2);
    db.run("DROP COLLECTION films");
    assert_eq!(db.run("EVIDENCE CHECK").counts["divergences"], 0);
}

// @id TEST-INT-evid-006 @fr FR-113 @fr NFR-03 @type INTEGRATION
#[test]
fn the_log_the_key_and_old_bundles_survive_a_restart() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    let old = bundle_of(&mut db, &format!("PROVE RECORD FROM books ID '{id}'"));
    let pk = public_key(&mut db);
    let size = db.run("EVIDENCE STATUS").counts["tree_size"];
    let mut db = db.reopen();
    assert_eq!(
        public_key(&mut db),
        pk,
        "the key is on disk, not regenerated"
    );
    assert_eq!(db.run("EVIDENCE STATUS").counts["tree_size"], size);
    assert!(bundle::verify(&bundle::parse(&old, 1 << 22).unwrap(), &pk).is_ok());
    db.run(INS);
    let o = db.run("EVIDENCE CHECKPOINT");
    assert_eq!(
        o.extra["evidence"]["checkpoint"]["tree_size"],
        serde_json::json!(size + 1)
    );
}

// @id TEST-INT-evid-007 @fr FR-113 @type INTEGRATION
#[test]
fn a_write_that_fails_adds_no_leaf() {
    let mut db = TestDb::new();
    db.books();
    db.run(INS);
    let before = db.run("EVIDENCE STATUS").counts["leaves"];
    let e = db.code(r#"INSERT INTO books DOC {"t": 1} NOTE 'n' GRAPH $$CREATE (self)-[:X->(n)$$"#);
    assert_eq!(e, "4QL-CYPHER-SYNTAX");
    assert_eq!(db.run("EVIDENCE STATUS").counts["leaves"], before);
}

// @id TEST-INT-evid-008 @fr FR-113 @type INTEGRATION
#[test]
fn with_evidence_off_nothing_is_recorded_and_prove_says_so() {
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        evidence: EvidenceMode::Off,
        ..EngineConfig::default()
    });
    db.books();
    let id = db.run(INS).ids[0].clone();
    assert_eq!(
        db.code(&format!("PROVE RECORD FROM books ID '{id}'")),
        "EVD-DISABLED"
    );
    assert_eq!(db.run("EVIDENCE STATUS").counts["leaves"], 0);
}

// @id TEST-INT-evid-009 @fr FR-113 @type INTEGRATION
#[test]
fn the_proof_of_an_old_record_stays_valid_as_the_log_grows() {
    let mut db = TestDb::new();
    db.books();
    let first = db.run(INS).ids[0].clone();
    for _ in 0..20 {
        db.run(INS);
    }
    let r = verified(
        &mut db,
        &format!("PROVE RECORD FROM books ID '{first}' WITH PAYLOAD"),
    );
    assert_eq!(r.records, 1);
    let status = db.run("EVIDENCE STATUS");
    assert_eq!(status.counts["tree_size"], 21);
}

// @id TEST-INT-evid-010 @fr FR-113 @type INTEGRATION
#[test]
fn the_generated_graph_is_part_of_the_proof_but_the_derived_layer_is_not() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    let h1 = db.run(&format!("PROVE RECORD FROM books ID '{id}'")).extra["evidence"]["proofs"][0]["record_hash"].clone();
    db.engine.derive_step(100).unwrap();
    let h2 = db.run(&format!("PROVE RECORD FROM books ID '{id}'")).extra["evidence"]["proofs"][0]["record_hash"].clone();
    assert_eq!(
        h1, h2,
        "processing the derived queue changes no record hash"
    );
    let g = db
        .run(&format!("GET FROM books ID '{id}' VERBOSITY full"))
        .rows[0]["graph"]
        .to_string();
    assert!(g.contains("HAS_TAGS"), "{g}");
    let w = db
        .run(&format!("PROVE RECORD FROM books ID '{id}' WITH PAYLOAD"))
        .extra["evidence"]["proofs"][0]["witness"]["graph"]
        .to_string();
    assert!(
        w.contains("HAS_TAGS"),
        "the generated relation is committed: {w}"
    );
}

// @id TEST-INT-evid-011 @fr FR-113 @type INTEGRATION
#[test]
fn prove_find_proves_each_row_returned_and_only_for_one_collection() {
    let mut db = TestDb::new();
    db.books();
    for y in [1965, 1984, 2001] {
        db.run(&format!(
            r#"INSERT INTO books DOC {{"title": "L{y}", "year": {y}}} NOTE "Livro de {y}." "#
        ));
    }
    let o = db.run("PROVE FIND IN books WHERE DOC.year >= 1984 ORDER BY DOC.year LIMIT 5");
    assert_eq!(o.rows.len(), 2);
    assert_eq!(o.counts["proved"], 2);
    let pk = public_key(&mut db);
    let text = serde_json::to_string(&o.extra["evidence"]).unwrap();
    let r = bundle::verify(&bundle::parse(&text, 1 << 22).unwrap(), &pk).unwrap();
    assert_eq!(r.records, 2);
    let none = db.run("PROVE FIND IN books WHERE DOC.year > 3000");
    assert_eq!((none.rows.len(), none.counts["proved"]), (0, 0));
    assert_eq!(db.code("PROVE FIND IN * WHERE DOC.year > 1"), "EVD-SCOPE");
}

// @id TEST-INT-evid-012 @fr FR-113 @type INTEGRATION
#[test]
fn a_read_only_user_may_prove_but_not_checkpoint_or_check() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(INS).ids[0].clone();
    db.session.role = fouralldb_core::fql::Role::Read;
    db.run("EVIDENCE STATUS");
    db.run(&format!("PROVE RECORD FROM books ID '{id}'"));
    assert_eq!(db.code("EVIDENCE CHECKPOINT"), "AUTH-FORBIDDEN");
    assert_eq!(db.code("EVIDENCE CHECK"), "AUTH-FORBIDDEN");
}

// @id TEST-INT-evid-join @fr FR-139 @fr FR-113 @type INTEGRATION
#[test]
fn prove_find_with_a_join_proves_the_roots_and_their_matches_in_one_bundle() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION authors");
    db.run("CREATE COLLECTION books");
    db.run(r#"INSERT INTO authors DOC {"name": "Ursula Le Guin"} NOTE 'a', DOC {"name": "Ninguém"} NOTE 'b'"#);
    db.run(
        r#"INSERT INTO books DOC {"t": "A", "by": "ursula le guin"} NOTE 'c',
           DOC {"t": "B", "by": "Ursula Le Guin"} NOTE 'd', DOC {"t": "C", "by": "x"} NOTE 'e'"#,
    );
    let q = "PROVE FIND IN books AS bk JOIN authors AS a ON bk.DOC.by = a.DOC.name RETURN bk.DOC.t";
    let o = db.run(q);
    assert_eq!(o.rows.len(), 2);
    // Two books and their one author: the shared match is proved once.
    assert_eq!(o.counts["proved"], 3);
    let pk = public_key(&mut db);
    let text = serde_json::to_string(&o.extra["evidence"]).unwrap();
    let r = bundle::verify(&bundle::parse(&text, 1 << 22).unwrap(), &pk).unwrap();
    assert_eq!(r.records, 3);
    let collections: Vec<String> = o.extra["evidence"]["proofs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["collection"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        collections.iter().filter(|c| *c == "authors").count(),
        1,
        "{collections:?}"
    );
    let tampered = text.replacen("\"authors\"", "\"author5\"", 1);
    assert!(bundle::verify(&bundle::parse(&tampered, 1 << 22).unwrap(), &pk).is_err());
}
