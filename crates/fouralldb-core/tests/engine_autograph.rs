// SPDX-License-Identifier: AGPL-3.0-only
//! Generated and complementary graph (ADR-0041, FR-103..FR-105).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde_json::{Value, json};

fn graph_of(db: &mut TestDb, id: &str) -> Value {
    db.run(&format!("GET FROM books ID '{id}' VERBOSITY full"))
        .rows[0]["graph"]
        .clone()
}

fn rels(g: &Value, kind: &str) -> usize {
    g["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["type"] == json!(kind))
        .count()
}

fn labels(g: &Value) -> Vec<String> {
    g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|n| n["labels"].as_array().unwrap().iter())
        .map(|l| l.as_str().unwrap().to_owned())
        .collect()
}

// @id TEST-INT-autog-001 @fr FR-103 @type INTEGRATION
#[test]
fn the_first_record_of_an_empty_collection_gets_a_graph_without_a_graph_part() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run(
        r#"INSERT INTO books DOC {"title": "Dune", "tags": ["ecologia", "politica"]}
           NOTE "Politica e ecologia no planeta Arrakis, um romance de ficcao cientifica." "#,
    );
    assert!(
        o.warnings.iter().any(|w| w.code == "4QL-GRAPH-GENERATED"),
        "{:?}",
        o.warnings
    );
    let g = graph_of(&mut db, &o.ids[0]);
    assert!(labels(&g).contains(&"books".to_owned()), "{g}");
    assert_eq!(rels(&g, "HAS_TAGS"), 2, "{g}");
    // Por quê: ADR-0050 (plano F3) gera MENTIONS a partir da NOTA; "Arrakis" (capitalizado no
    // meio da sentença) passa a ser um Concept. As asserções de comportamento de FR-103 seguem.
    assert_eq!(rels(&g, "MENTIONS"), 1, "{g}");
    assert_eq!(
        g["relationships"].as_array().unwrap().len(),
        3,
        "HAS_TAGS x2 + MENTIONS: {g}"
    );
    let anchor = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "Record")
        })
        .unwrap();
    assert_eq!(anchor["properties"]["_graph_rules"], 2);
}

// @id TEST-INT-autog-002 @fr FR-103 @type INTEGRATION
#[test]
fn a_field_holding_the_id_of_an_existing_record_becomes_a_refers_to_relation() {
    let mut db = TestDb::new();
    db.books();
    let dune = db
        .run(r#"INSERT INTO books DOC {"title": "Dune"} NOTE "Romance." "#)
        .ids[0]
        .clone();
    let film = db
        .run(&format!(
            r#"INSERT INTO books DOC {{"title": "Dune (1984)", "based_on": "{dune}", "ghost": "018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a6b"}} NOTE "Filme." "#
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut db, &film);
    assert_eq!(rels(&g, "REFERS_TO"), 1, "only the existing record: {g}");
    let r = g["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == json!("REFERS_TO"))
        .unwrap();
    assert_eq!(r["properties"]["field"], json!("based_on"));
}

// @id TEST-INT-autog-003 @fr FR-104 @type INTEGRATION
#[test]
fn with_a_graph_part_the_generated_part_only_adds_what_the_user_did_not_declare() {
    let mut db = TestDb::new();
    db.books();
    let a = db
        .run(
            r#"INSERT INTO books DOC {"title": "A", "tags": ["ecologia", "politica"]} NOTE "A."
               GRAPH $$ SET self:Livro MERGE (t:Entity {key: 'ecologia', path: 'tags'}) CREATE (self)-[:HAS_TAGS]->(t) $$"#,
        )
        .ids[0]
        .clone();
    let g = graph_of(&mut db, &a);
    assert_eq!(
        rels(&g, "HAS_TAGS"),
        2,
        "ecologia once (user) + politica (generated): {g}"
    );
    assert!(
        !labels(&g).contains(&"books".to_owned()),
        "the user already labelled self: {g}"
    );
}

// @id TEST-INT-autog-004 @fr FR-104 @type INTEGRATION
#[test]
fn no_auto_turns_the_generated_part_off_for_that_record() {
    let mut db = TestDb::new();
    db.books();
    let a = db
        .run(
            r#"INSERT INTO books DOC {"tags": ["ecologia"]} NOTE "A." GRAPH $$ SET self:Livro $$ NO AUTO"#,
        )
        .ids[0]
        .clone();
    let g = graph_of(&mut db, &a);
    assert_eq!(g["relationships"].as_array().unwrap().len(), 0, "{g}");
}

// @id TEST-INT-autog-005 @fr FR-105 @type INTEGRATION
#[test]
fn a_doc_update_recomputes_the_generated_relations_and_drops_unused_entities() {
    let mut db = TestDb::new();
    db.books();
    let a = db
        .run(r#"INSERT INTO books DOC {"tags": ["ecologia", "politica"]} NOTE "A." "#)
        .ids[0]
        .clone();
    let nodes_before = db.stat("nodes");
    db.run(&format!(
        r#"UPDATE books ID '{a}' SET DOC.tags = ["ecologia"]"#
    ));
    let g = graph_of(&mut db, &a);
    assert_eq!(rels(&g, "HAS_TAGS"), 1, "{g}");
    assert_eq!(
        db.stat("nodes"),
        nodes_before - 1,
        "politica had no other user"
    );
}

// @id TEST-INT-autog-006 @fr FR-105 @type INTEGRATION
#[test]
fn an_update_of_the_graph_part_keeps_the_complement() {
    let mut db = TestDb::new();
    db.books();
    let a = db
        .run(r#"INSERT INTO books DOC {"tags": ["ecologia"]} NOTE "A." GRAPH $$ SET self:Livro $$"#)
        .ids[0]
        .clone();
    db.run(&format!("UPDATE books ID '{a}' GRAPH $$ SET self:Obra $$"));
    let g = graph_of(&mut db, &a);
    assert!(labels(&g).contains(&"Obra".to_owned()) && !labels(&g).contains(&"Livro".to_owned()));
    assert_eq!(rels(&g, "HAS_TAGS"), 1, "{g}");
}

// @id TEST-INT-autog-007 @fr FR-106 @type INTEGRATION
#[test]
fn credential_fields_and_values_never_become_nodes() {
    let mut db = TestDb::new();
    db.books();
    let key = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
    let a = db
        .run(&format!(
            r#"INSERT INTO books DOC {{"senha": ["hunter2"], "tags": ["{key}", "ok"], "token": "abc"}} NOTE "A." "#
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut db, &a);
    assert_eq!(rels(&g, "HAS_TAGS"), 1, "only `ok`: {g}");
    assert!(
        !g.to_string().contains(&key) && !g.to_string().contains("hunter2"),
        "{g}"
    );
}

// @id TEST-INT-autog-008 @fr FR-103 @type INTEGRATION
#[test]
fn generated_elements_are_protected_from_a_graph_write() {
    let mut db = TestDb::new();
    db.books();
    db.run(r#"INSERT INTO books DOC {"tags": ["ecologia"]} NOTE "A." "#);
    // The relation is generated: not even FORCE may delete it.
    let q = "GRAPH WRITE $$MATCH (t:Entity) DETACH DELETE t$$";
    assert_eq!(db.code(q), "4QL-GRAPH-OWNERSHIP");
    // The node and its relation: 2 elements.
    assert_eq!(db.code(&format!("{q} EXPECT 2 FORCE")), "GRF-FORBIDDEN");
    let e =
        db.code("INSERT INTO books DOC {} NOTE 'n' GRAPH $$ CREATE (self)-[:REFERS_TO]->(:X) $$");
    assert_eq!(e, "4QL-VALUE", "{e}");
}

// @id TEST-INT-autog-009 @fr FR-103 @type INTEGRATION
#[test]
fn urls_and_the_note_language_become_domain_and_language_nodes() {
    let mut db = TestDb::new();
    db.books();
    let a = db
        .run(
            r#"INSERT INTO books DOC {"site": "https://example.org/livros/duna?x=1"}
               NOTE "O livro conta a historia de um planeta deserto e de uma familia que luta pelo poder." "#,
        )
        .ids[0]
        .clone();
    let g = graph_of(&mut db, &a);
    assert_eq!(rels(&g, "LINKS_TO"), 1, "{g}");
    assert_eq!(rels(&g, "IN_LANGUAGE"), 1, "{g}");
    assert!(
        g.to_string().contains("example.org") && !g.to_string().contains("livros/duna"),
        "{g}"
    );
}
