// SPDX-License-Identifier: AGPL-3.0-only
//! ENG-level integration tests for records: insert, atomicity, find, get, update, delete.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde_json::json;

const DUNE: &str = r#"INSERT INTO books
  DOC {"title": "Dune", "year": 1965, "tags": ["science fiction"], "author": {"name": "Frank Herbert"}}
  NOTE "A science fiction novel about politics, religion and ecology on a desert planet."
  GRAPH $$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) $$"#;

// @id TEST-INT-insert-001 @fr FR-01 @fr FR-02 @fr FR-04 @fr FR-14 @fr FR-17 @id UC-03-MAIN @type INTEGRATION
#[test]
fn insert_stores_document_note_vectors_and_graph_with_system_keys() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run(DUNE);
    assert_eq!(o.counts["inserted"], 1);
    let id = o.ids[0].clone();
    // Por quê: ULID (26) -> UUIDv7 (ADR-0016): 36 caracteres, nibble de versão = 7.
    assert_eq!(id.len(), 36);
    assert_eq!(id.as_bytes()[14], b'7');
    let g = db.run(&format!("GET FROM books ID '{id}' VERBOSITY full"));
    let rec = &g.rows[0];
    assert_eq!(rec["id"], json!(id));
    let doc = &rec["doc"];
    assert_eq!(doc["title"], json!("Dune"));
    // Por quê: o solicitante pediu que D não repita o ID (ADR-0030); o `id` da linha o identifica.
    assert!(doc.get("_id").is_none());
    assert_eq!(doc["_version"], json!(1));
    assert_eq!(doc["_created"], doc["_updated"]);
    assert!(doc["_created"].as_str().unwrap().ends_with('Z'));
    assert!(doc.get("_binary").is_none(), "no binary: FR-02");
    let note = &rec["note"];
    assert!(
        note["text"]
            .as_str()
            .unwrap()
            .starts_with("A science fiction novel")
    );
    let p0 = &note["passages"][0];
    assert_eq!(p0["source"], json!("user"));
    assert_eq!(p0["position"], json!(0));
    // Why: ADR-0033 replaced potion-multilingual v2 (WordPiece, pruned) with v3 (Unigram).
    assert_eq!(p0["model"], json!("potion-multilingual-latin-i8"));
    assert_eq!(p0["model_version"], json!(3));
    let graph = &rec["graph"];
    let labels: Vec<_> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|n| n["labels"].as_array().unwrap().clone())
        .collect();
    assert!(
        labels.contains(&json!("Record"))
            && labels.contains(&json!("Book"))
            && labels.contains(&json!("Author"))
    );
    assert_eq!(graph["relationships"][0]["type"], json!("WRITTEN_BY"));
    assert_eq!(db.stat("records"), 1);
    assert_eq!(db.stat("vectors"), 1);
    // Por quê: o grafo gerado (ADR-0041, FR-103) complementa o GRAPH do usuário com a entidade
    // `science fiction` (HAS_TAGS) e o idioma da nota (IN_LANGUAGE): 2 nós e 2 relações a mais.
    assert_eq!(db.stat("nodes"), 4);
    assert_eq!(db.stat("relationships"), 3);
    assert_eq!(graph["relationships"][0]["type"], json!("WRITTEN_BY"));
}

// @id TEST-INT-insert-002 @fr FR-03 @id UC-03-EXCEPTION-5A @id OP-insertRecords @type INTEGRATION
#[test]
fn insert_with_invalid_cypher_stores_no_part_of_the_record() {
    let mut db = TestDb::new();
    db.books();
    let before = footprint(&mut db);
    let e = db
        .try_run("INSERT INTO books DOC {\"t\": 1} NOTE 'n' GRAPH $$CREATE (self)-[:X->(n)$$")
        .unwrap_err();
    assert_eq!(e.code, "4QL-CYPHER-SYNTAX");
    let (off, len) = e.span.unwrap();
    let q = "INSERT INTO books DOC {\"t\": 1} NOTE 'n' GRAPH $$CREATE (self)-[:X->(n)$$";
    assert_eq!(
        &q[off..off + len],
        "->",
        "span is relative to the whole statement"
    );
    assert_eq!(footprint(&mut db), before);
}

// @id TEST-INT-insert-003 @fr FR-03 @fr FR-11 @id UC-03-EXCEPTION-4A @type INTEGRATION
#[test]
fn insert_with_empty_note_or_bad_document_stores_nothing() {
    let mut db = TestDb::new();
    db.books();
    let before = footprint(&mut db);
    assert_eq!(
        db.code("INSERT INTO books DOC {} NOTE '   ' GRAPH 'SET self:X'"),
        "4QL-NOTE-EMPTY"
    );
    assert_eq!(
        db.code("INSERT INTO books DOC {\"_id\": 1} NOTE 'n' GRAPH 'SET self:X'"),
        "4QL-DOC-RESERVED-KEY"
    );
    assert_eq!(
        db.code("INSERT INTO books DOC {} NOTE 'n' GRAPH 'MERGE (a:A)'"),
        "4QL-CYPHER-NO-SELF"
    );
    assert_eq!(
        db.code("INSERT INTO books DOC {} NOTE 'n' GRAPH 'SET self:X DELETE self'"),
        "4QL-CYPHER-UNSUPPORTED"
    );
    assert_eq!(footprint(&mut db), before);
}

// @id TEST-INT-insert-005 @fr FR-03 @id UC-03-VARIANT-1B @type INTEGRATION
#[test]
fn batch_insert_is_all_or_nothing() {
    let mut db = TestDb::new();
    db.books();
    let ok = db.run("INSERT INTO books DOC {\"a\": 1} NOTE 'one' GRAPH 'SET self:A', DOC {\"a\": 2} NOTE 'two' GRAPH 'SET self:A'");
    assert_eq!(ok.counts["inserted"], 2);
    let before = footprint(&mut db);
    let e = db.try_run("INSERT INTO books DOC {\"a\": 3} NOTE 'x' GRAPH 'SET self:A', DOC {\"a\": 4} NOTE 'y' GRAPH 'SET self:A', DOC {\"_x\": 5} NOTE 'z' GRAPH 'SET self:A'");
    assert_eq!(e.unwrap_err().code, "4QL-DOC-RESERVED-KEY");
    assert_eq!(footprint(&mut db), before);
}

// @id TEST-UNIT-fql-036 @fr FR-43 @type UNIT
// @id TEST-SEC-inj-008 @fr FR-43 @type SEC
// @id TEST-INT-insert-009 @fr FR-43 @id UC-03-VARIANT-1A @type INTEGRATION
#[test]
fn parameters_are_stored_as_data_and_never_executed() {
    let mut db = TestDb::new();
    db.books();
    db.run("CREATE COLLECTION other");
    let evil = "\"}; DROP COLLECTION other; --";
    // Por quê: the draft graph text used $t without a value, which is a 4QL-PARAM-MISSING error by design.
    let o = db.run_with(
        "INSERT INTO books DOC $d NOTE $n GRAPH $g",
        json!({"d": {"t": evil}, "n": evil, "g": "SET self:Book SET self.t = $t", "t": evil}),
        None,
    );
    let id = &o.ids[0];
    let g = db.run(&format!("GET FROM books ID '{id}'"));
    assert_eq!(g.rows[0]["doc"]["t"], json!(evil));
    assert_eq!(db.run("SHOW COLLECTIONS").counts["collections"], 2);
    assert_eq!(
        db.try_run_with(
            "INSERT INTO books DOC $d NOTE 'n' GRAPH 'SET self:X'",
            json!({}),
            None
        )
        .unwrap_err()
        .code,
        "4QL-PARAM-MISSING"
    );
}

// @id TEST-INT-insert-011 @id UC-03-EXCEPTION-2C @type INTEGRATION
#[test]
fn insert_into_missing_collection_fails() {
    let mut db = TestDb::new();
    assert_eq!(
        db.code("INSERT INTO nope DOC {} NOTE 'n' GRAPH 'SET self:X'"),
        "4QL-COLL-NOT-FOUND"
    );
}

// @id TEST-INT-insert-010 @fr FR-06 @type INTEGRATION
#[test]
fn documents_of_one_collection_can_have_different_fields() {
    let mut db = TestDb::new();
    db.books();
    db.run("INSERT INTO books DOC {\"title\": \"A\"} NOTE 'a' GRAPH 'SET self:X'");
    db.run("INSERT INTO books DOC {\"isbn\": \"123\", \"pages\": 10} NOTE 'b' GRAPH 'SET self:X'");
    let d = db.run("DESCRIBE books");
    let fields: Vec<String> = d
        .rows
        .iter()
        .filter_map(|r| r.get("field").and_then(|f| f.as_str()).map(str::to_owned))
        .collect();
    for f in ["title", "isbn", "pages"] {
        assert!(fields.contains(&f.to_owned()), "{fields:?}");
    }
}

fn library(db: &mut TestDb) -> Vec<String> {
    db.books();
    vec![
        db.insert_book("Dune", 1965, "A science fiction novel about politics, religion and ecology on a desert planet.", "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)"),
        db.insert_book("Dune Messiah", 1969, "The emperor of a desert planet faces conspiracies and religious fanaticism.", "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)"),
        db.insert_book("Emma", 1815, "A comedy of manners about matchmaking in an English village.", "SET self:Book MERGE (a:Author {name: 'Jane Austen'}) CREATE (self)-[:WRITTEN_BY]->(a)"),
        db.insert_book("Neuromancer", 1984, "A hacker is hired for a final job in cyberspace.", "SET self:Book MERGE (a:Author {name: 'William Gibson'}) CREATE (self)-[:WRITTEN_BY]->(a)"),
        db.insert_book("Cookbook", 2001, "Recipes for chocolate cake, bread and soups.", "SET self:Book"),
    ]
}

// @id TEST-INT-find-040 @fr FR-44 @id UC-06-MAIN @id OP-find @type INTEGRATION
#[test]
fn find_combines_document_note_and_graph_conditions() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    let o = db.run(
        r#"FIND IN books
      WHERE DOC.year < 1970
        AND NOTE NEAR "politics on a desert world" MIN SCORE 0.4
        AND GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'})
      RETURN DOC.title, SCORE
      ORDER BY SCORE DESC LIMIT 10"#,
    );
    assert_eq!(o.columns, vec!["DOC.title", "SCORE"]);
    assert_eq!(o.rows[0]["DOC.title"], json!("Dune"));
    assert!(o.rows[0]["SCORE"].as_f64().unwrap() >= 0.4);
    assert!(o.rows.iter().all(|r| r["DOC.title"] != json!("Emma")));
    assert_eq!(o.ids[0], ids[0]);
    let summary = o.summary.unwrap();
    assert_eq!(summary.key, "summary.found");
}

// @id TEST-INT-find-041 @fr FR-08 @type INTEGRATION
#[test]
fn find_filters_by_nested_paths_arrays_comparisons_and_existence() {
    let mut db = TestDb::new();
    db.books();
    db.run(r#"INSERT INTO books DOC {"t": "a", "author": {"name": "X"}, "tags": ["sf", "classic"], "isbn": "1"} NOTE 'a' GRAPH 'SET self:B',
              DOC {"t": "b", "author": {"name": "Y"}, "tags": ["romance"]} NOTE 'b' GRAPH 'SET self:B',
              DOC {"t": "c", "author": {"name": "X"}, "year": 2000} NOTE 'c' GRAPH 'SET self:B'"#);
    let titles = |db: &mut TestDb, w: &str| {
        let mut v: Vec<String> = db
            .run(&format!("FIND IN books WHERE {w} RETURN DOC.t"))
            .rows
            .iter()
            .map(|r| r["DOC.t"].as_str().unwrap().to_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(titles(&mut db, "DOC.author.name = 'X'"), ["a", "c"]);
    assert_eq!(titles(&mut db, "DOC.tags CONTAINS 'sf'"), ["a"]);
    assert_eq!(titles(&mut db, "DOC.isbn EXISTS"), ["a"]);
    assert_eq!(titles(&mut db, "NOT DOC.isbn EXISTS"), ["b", "c"]);
    assert_eq!(titles(&mut db, "DOC.t IN ['b', 'c']"), ["b", "c"]);
    assert_eq!(
        titles(&mut db, "DOC.year >= 2000 OR DOC.t = 'b'"),
        ["b", "c"]
    );
    assert!(
        titles(&mut db, "DOC.year > 'abc'").is_empty(),
        "type mismatch is false, not an error"
    );
}

// @id TEST-INT-find-042 @fr FR-44 @type INTEGRATION
#[test]
fn score_is_null_without_note_near() {
    let mut db = TestDb::new();
    library(&mut db);
    let o = db.run("FIND IN books WHERE DOC.year > 1900 RETURN DOC.title, SCORE");
    assert!(!o.rows.is_empty());
    assert!(o.rows.iter().all(|r| r["SCORE"].is_null()));
}

// @id TEST-UNIT-emb-017 @fr FR-13 @type UNIT
// @id TEST-INT-find-044 @fr FR-13 @type INTEGRATION
#[test]
fn a_long_note_matches_once_with_its_best_passage() {
    let mut db = TestDb::new();
    db.books();
    let filler = "garden flowers grow in spring rain ".repeat(60);
    let note = format!(
        "{filler} {filler} {filler} submarine voyage under the ocean with captain nemo {filler}"
    );
    db.run_with(
        "INSERT INTO books DOC {\"t\": \"long\"} NOTE $n GRAPH 'SET self:B'",
        json!({"n": note}),
        None,
    );
    db.insert_book("other", 1, "cooking pasta at home", "SET self:B");
    let o = db.run("FIND IN books WHERE NOTE NEAR 'submarine under the ocean' RETURN DOC.t, SCORE");
    assert_eq!(
        o.rows
            .iter()
            .filter(|r| r["DOC.t"] == json!("long"))
            .count(),
        1
    );
    assert_eq!(o.rows[0]["DOC.t"], json!("long"));
    assert!(db.stat("vectors") >= 5, "several passages were stored");
}

// @id TEST-INT-find-046 @id UC-06-EXCEPTION-1A @type INTEGRATION
#[test]
fn find_without_matches_is_ok_with_zero_count() {
    let mut db = TestDb::new();
    library(&mut db);
    let o = db.run("FIND IN books WHERE DOC.year > 3000");
    assert_eq!(o.counts["matched"], 0);
    assert!(o.rows.is_empty());
}

// @id TEST-PERF-objective-022 @fr NFR-05 @type PERF
// @id TEST-INT-get-048 @id UC-07-MAIN @id UC-07-EXCEPTION-2A @id OP-getRecord @type INTEGRATION
#[test]
fn get_returns_the_record_or_a_not_found_warning() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    let o = db.run(&format!("GET FROM books ID '{}' RETURN DOC.title", ids[2]));
    assert_eq!(
        o.rows,
        vec![json!({"DOC.title": "Emma"}).as_object().unwrap().clone()]
    );
    let missing = db.run("GET FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27'");
    assert_eq!(missing.counts["returned"], 0);
    assert_eq!(missing.warnings[0].code, "REC-NOT-FOUND");
    assert_eq!(db.code("GET FROM books ID 'abc'"), "4QL-ID-INVALID");
    let quiet = db.run(&format!("GET FROM books ID '{}' VERBOSITY quiet", ids[0]));
    assert_eq!(quiet.rows[0].keys().collect::<Vec<_>>(), vec!["id"]);
}

// @id TEST-INT-proj-160 @fr FR-49 @fr FR-50 @fr FR-51 @type INTEGRATION
#[test]
fn return_projections_win_over_full_and_debug_but_only_when_return_is_given() {
    let mut db = TestDb::new();
    let ids = library(&mut db);

    let full = db.run(&format!(
        "GET FROM books ID '{}' RETURN DOC.title, NOTE VERBOSITY full",
        ids[0]
    ));
    assert_eq!(full.columns, vec!["DOC.title", "NOTE"]);
    let row = &full.rows[0];
    assert_eq!(row.len(), 2, "only the RETURN columns: {row:?}");
    assert_eq!(row["DOC.title"], json!("Dune"));
    assert!(row["NOTE"].as_str().unwrap().contains("politics"));
    assert!(
        !row.contains_key("doc") && !row.contains_key("note") && !row.contains_key("graph"),
        "RETURN must not leak whole-record parts: {row:?}"
    );
    assert!(full.summary.is_some(), "full keeps the summary with RETURN");

    let o = db
        .run("FIND IN books WHERE DOC.year = 1965 RETURN DOC, NOTE.passages, GRAPH VERBOSITY full");
    assert_eq!(o.columns, vec!["DOC", "NOTE.passages", "GRAPH"]);
    assert_eq!(o.rows[0].len(), 3);
    assert_eq!(o.rows[0]["DOC"]["title"], json!("Dune"));
    assert!(o.rows[0]["NOTE.passages"].is_array());
    assert!(o.rows[0]["GRAPH"]["nodes"].is_array());

    let debug = db.run("FIND IN books WHERE DOC.year = 1965 RETURN DOC.title VERBOSITY debug");
    assert_eq!(debug.columns, vec!["DOC.title"]);
    assert_eq!(debug.rows[0]["DOC.title"], json!("Dune"));
    assert_eq!(debug.rows[0].len(), 1);
    assert!(debug.plan.is_some(), "debug keeps its plan");

    let quiet = db.run("FIND IN books WHERE DOC.year = 1965 RETURN DOC.title VERBOSITY quiet");
    assert_eq!(quiet.columns, vec!["DOC.title"]);
    assert_eq!(quiet.rows[0]["DOC.title"], json!("Dune"));
    assert_eq!(quiet.rows[0].len(), 1);
    assert!(quiet.summary.is_none(), "quiet has no summary");

    let all = db.run("FIND IN books WHERE DOC.year = 1965 VERBOSITY full");
    assert_eq!(
        all.columns,
        vec!["id", "doc", "note", "graph", "binary", "score"]
    );
    for k in ["id", "doc", "note", "graph", "binary", "score"] {
        assert!(all.rows[0].contains_key(k), "{k}: {:?}", all.rows[0]);
    }
    assert!(all.rows[0]["note"]["passages"].is_array());
    let all_debug = db.run("FIND IN books WHERE DOC.year = 1965 VERBOSITY debug");
    assert!(all_debug.plan.is_some());
    assert!(all_debug.rows[0].contains_key("graph"));

    let brief = db.run("FIND IN books WHERE DOC.year = 1965 RETURN DOC.title VERBOSITY brief");
    assert_eq!(brief.columns, vec!["DOC.title"]);
    assert_eq!(brief.rows[0]["DOC.title"], json!("Dune"));
    assert_eq!(brief.rows[0].len(), 1);
}

// @id TEST-INT-proj-161 @fr FR-49 @fr FR-50 @fr NFR-05 @type INTEGRATION
#[test]
fn full_text_of_a_returned_note_is_expanded_and_not_truncated() {
    let mut db = TestDb::new();
    db.books();
    let middle = "palavra ".repeat(40);
    let middle = middle.trim();
    let note = format!("inicio\n{middle}\nfim");
    let id = db.insert_book("Longa", 2026, &note, "SET self:Livro");
    let o = db.run(&format!(
        "GET FROM books ID '{id}' RETURN NOTE VERBOSITY full"
    ));
    assert_eq!(o.columns, vec!["NOTE"]);
    let text =
        fouralldb_core::render::response_text_w(&o, fouralldb_core::i18n::Lang::EnUs, Some(80));
    assert!(text.contains("NOTE:"), "{text}");
    assert!(
        text.contains("inicio") && text.contains(middle) && text.contains("fim"),
        "note truncated: {text}"
    );
    assert!(!text.contains('\u{2026}'), "ellipsis found: {text}");
    assert!(!text.contains("doc:"), "RETURN NOTE leaked doc: {text}");
}

// @id TEST-INT-proj-162 @fr FR-49 @fr FR-66 @type INTEGRATION
#[test]
fn return_projections_win_over_full_in_multi_collection_find() {
    let mut db = TestDb::new();
    two_collections(&mut db);
    let o = db.run("FIND IN * RETURN DOC.title VERBOSITY full");
    assert_eq!(o.columns, vec!["collection", "DOC.title"]);
    assert_eq!(o.rows.len(), 2);
    for r in &o.rows {
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(
            r.contains_key("collection") && r.contains_key("DOC.title"),
            "{r:?}"
        );
        assert!(!r.contains_key("doc") && !r.contains_key("note"), "{r:?}");
    }
}

// @id TEST-INT-upd-060 @fr FR-47 @id UC-08-MAIN @id OP-updateRecords @type INTEGRATION
#[test]
fn update_document_fields_bumps_version_and_timestamp() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    let id = &ids[0];
    let before = db.run(&format!("GET FROM books ID '{id}'")).rows[0]["doc"].clone();
    db.run(&format!(
        "UPDATE books ID '{id}' SET DOC.year = 1966, SET DOC.extra.x = [1, 2], UNSET DOC.title"
    ));
    let after = db.run(&format!("GET FROM books ID '{id}'")).rows[0]["doc"].clone();
    assert_eq!(after["year"], json!(1966));
    assert_eq!(after["extra"], json!({"x": [1, 2]}));
    assert!(after.get("title").is_none());
    assert_eq!(after["_version"], json!(2));
    assert!(after["_updated"].as_str().unwrap() >= before["_updated"].as_str().unwrap());
    assert_eq!(after["_created"], before["_created"]);
    db.run(&format!(
        "UPDATE books ID '{id}' REPLACE DOC {{\"only\": true}}"
    ));
    let replaced = db.run(&format!("GET FROM books ID '{id}'")).rows[0]["doc"].clone();
    assert_eq!(replaced["only"], json!(true));
    assert!(replaced.get("year").is_none());
    // Por quê: o solicitante pediu que D não repita o ID (ADR-0030); o `id` da linha o identifica.
    assert!(replaced.get("_id").is_none());
    assert_eq!(replaced["_version"], json!(3));
}

// @id TEST-INT-upd-061 @fr FR-47 @type INTEGRATION
#[test]
fn update_note_replaces_the_user_vectors() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    db.run(&format!(
        "UPDATE books ID '{}' NOTE 'A cookbook of italian pasta recipes'",
        ids[0]
    ));
    let o = db.run("FIND IN books WHERE NOTE NEAR 'politics on a desert planet' RETURN DOC.title");
    assert_ne!(o.rows[0]["DOC.title"], json!("Dune"));
    let o = db.run("FIND IN books WHERE NOTE NEAR 'italian pasta recipes' RETURN DOC.title");
    assert_eq!(o.rows[0]["DOC.title"], json!("Dune"));
}

// @id TEST-INT-upd-062 @fr FR-47 @fr FR-20 @type INTEGRATION
#[test]
fn update_graph_replaces_only_owned_elements_and_keeps_the_anchor() {
    let mut db = TestDb::new();
    db.books();
    let a = db.insert_book(
        "A",
        1,
        "a",
        "SET self:Book CREATE (self)-[:HAS]->(:Chapter {n: 1})",
    );
    let b = db.insert_book(
        "B",
        2,
        "b",
        "MERGE (t:Tag {name: 'shared'}) CREATE (self)-[:TAGGED]->(t)",
    );
    db.run(&format!("UPDATE books ID '{a}' GRAPH $$MATCH (t:Tag {{name: 'shared'}}) CREATE (self)-[:TAGGED]->(t) SET self:Novel$$"));
    let chapters = db.run("CYPHER 'MATCH (c:Chapter) RETURN count(c) AS n'");
    assert_eq!(chapters.rows[0]["n"], json!(0), "owned chapter removed");
    let tag = db.run("CYPHER 'MATCH (t:Tag)<-[:TAGGED]-(r:Record) RETURN count(r) AS n'");
    assert_eq!(
        tag.rows[0]["n"],
        json!(2),
        "shared tag kept and linked twice"
    );
    let anchor = db.run(&format!(
        "CYPHER $$MATCH (r:Record {{_id: '{a}'}}) RETURN labels(r) AS l$$"
    ));
    let labels = anchor.rows[0]["l"].as_array().unwrap().clone();
    assert!(
        labels.contains(&json!("Novel")) && !labels.contains(&json!("Book")),
        "{labels:?}"
    );
    let _ = b;
}

// @id TEST-INT-upd-065 @fr FR-03 @id UC-08-EXCEPTION-3A @type INTEGRATION
#[test]
fn a_failing_update_changes_none_of_its_targets() {
    let mut db = TestDb::new();
    library(&mut db);
    let before: Vec<_> = db.run("FIND IN books RETURN DOC").rows;
    let e = db
        .try_run("UPDATE books WHERE DOC.year > 1900 SET DOC.k = 1, GRAPH 'MERGE (x:X)'")
        .unwrap_err();
    assert_eq!(e.code, "4QL-CYPHER-NO-SELF");
    assert_eq!(db.run("FIND IN books RETURN DOC").rows, before);
}

// @id TEST-INT-upd-066 @id UC-08-EXCEPTION-3B @type INTEGRATION
#[test]
fn if_version_detects_concurrent_changes() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    let id = &ids[0];
    db.run(&format!("UPDATE books ID '{id}' SET DOC.a = 1"));
    let e = db
        .try_run(&format!(
            "UPDATE books ID '{id}' IF VERSION 1 SET DOC.a = 2"
        ))
        .unwrap_err();
    assert_eq!(e.code, "REC-VERSION-CONFLICT");
    db.run(&format!(
        "UPDATE books ID '{id}' IF VERSION 2 SET DOC.a = 3"
    ));
    let missing = db.run("UPDATE books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' SET DOC.a = 1");
    assert_eq!(missing.counts["updated"], 0);
    assert_eq!(missing.warnings[0].code, "REC-NOT-FOUND");
}

// @id TEST-INT-upd-067 @id UC-08-EXCEPTION-1B @type INTEGRATION
#[test]
fn update_cannot_touch_reserved_keys() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    assert_eq!(
        db.code(&format!("UPDATE books ID '{}' SET DOC._id = 1", ids[0])),
        "4QL-DOC-RESERVED-KEY"
    );
    assert_eq!(
        db.code(&format!("UPDATE books ID '{}' UNSET DOC._version", ids[0])),
        "4QL-DOC-RESERVED-KEY"
    );
    assert_eq!(
        db.code(&format!(
            "UPDATE books ID '{}' REPLACE DOC {{\"_binary\": 1}}",
            ids[0]
        )),
        "4QL-DOC-RESERVED-KEY"
    );
}

// @id TEST-INT-del-070 @fr FR-20 @id UC-09-MAIN @id OP-deleteRecords @type INTEGRATION
#[test]
fn delete_removes_owned_graph_but_keeps_shared_nodes() {
    let mut db = TestDb::new();
    db.books();
    let r3 = db.insert_book(
        "C",
        3,
        "c",
        "CREATE (self)-[:WRITTEN_BY]->(:Author {name: 'Shared'})",
    );
    let r1 = db.insert_book(
        "A",
        1,
        "a",
        "CREATE (self)-[:WRITTEN_BY]->(:Author {name: 'Solo'})",
    );
    let r2 = db.insert_book(
        "B",
        2,
        "b",
        "MATCH (a:Author {name: 'Shared'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let nodes_before = db.stat("nodes");
    let o = db.run(&format!(
        "DELETE FROM books WHERE ID = '{r1}' OR ID = '{r2}'"
    ));
    assert_eq!(o.counts["deleted"], 2);
    assert_eq!(
        db.stat("nodes"),
        nodes_before - 3,
        "two anchors and the Solo author"
    );
    let authors = db.run("CYPHER 'MATCH (a:Author) RETURN a.name AS n'");
    assert_eq!(authors.rows.len(), 1);
    assert_eq!(authors.rows[0]["n"], json!("Shared"));
    assert_eq!(
        db.run(&format!("GET FROM books ID '{r1}'")).counts["returned"],
        0
    );
    assert_eq!(db.stat("records"), 1);
    let _ = r3;
}

// @id TEST-INT-del-071 @id UC-09-EXCEPTION-3A @type INTEGRATION
#[test]
fn deleting_an_owner_keeps_nodes_still_used_by_others() {
    let mut db = TestDb::new();
    db.books();
    let r1 = db.insert_book(
        "A",
        1,
        "a",
        "CREATE (self)-[:WRITTEN_BY]->(:Author {name: 'Owned'})",
    );
    db.insert_book(
        "B",
        2,
        "b",
        "MATCH (a:Author {name: 'Owned'}) CREATE (self)-[:CITES]->(a)",
    );
    let o = db.run(&format!("DELETE FROM books ID '{r1}'"));
    assert_eq!(
        o.warnings
            .iter()
            .filter(|w| w.code == "GRAPH-ORPHAN-KEPT")
            .count(),
        1
    );
    let authors = db.run("CYPHER 'MATCH (a:Author)<-[:CITES]-(r) RETURN count(r) AS n'");
    assert_eq!(authors.rows[0]["n"], json!(1));
}

// @id TEST-INT-del-073 @fr FR-46 @type INTEGRATION
#[test]
fn delete_all_requires_the_keyword_and_then_removes_everything() {
    let mut db = TestDb::new();
    library(&mut db);
    assert_eq!(db.code("DELETE FROM books"), "4QL-UNSAFE-DELETE");
    let o = db.run("DELETE FROM books ALL");
    assert_eq!(o.counts["deleted"], 5);
    assert_eq!(footprint(&mut db), [0, 0, 0, 0, 0, 0]);
}

// @id TEST-INT-find-047 @type INTEGRATION
#[test]
fn committed_records_survive_reopening_the_database() {
    let mut db = TestDb::new();
    let ids = library(&mut db);
    let mut db = db.reopen();
    assert_eq!(db.stat("records"), 5);
    let o = db.run("FIND IN books WHERE NOTE NEAR 'desert planet politics' RETURN DOC.title");
    assert_eq!(o.rows[0]["DOC.title"], json!("Dune"));
    assert_eq!(
        db.run(&format!("GET FROM books ID '{}'", ids[3])).rows[0]["doc"]["title"],
        json!("Neuromancer")
    );
}

// --- Unique space: multi-collection scope (FR-66..FR-68; ADR-0013) ---

const FILM: &str = r#"INSERT INTO films
  DOC {"title": "Arrival", "year": 2016}
  NOTE "A linguist decodes an alien language and experiences time non-linearly."
  GRAPH $$ SET self:Film $$"#;

fn two_collections(db: &mut TestDb) {
    db.books();
    db.run("CREATE COLLECTION films");
    db.insert_book(
        "Dune",
        1965,
        "A science fiction novel about politics, religion and ecology on a desert planet.",
        "SET self:Book",
    );
    db.run(FILM);
}

// @id TEST-INT-multi-120 @fr FR-66 @type INTEGRATION
#[test]
fn find_over_star_merges_collections_names_rows_and_orders_by_score() {
    let mut db = TestDb::new();
    two_collections(&mut db);
    let o = db.run("FIND IN * WHERE NOTE NEAR 'desert planet politics' RETURN DOC.title, SCORE");
    assert_eq!(o.counts["matched"], 2);
    assert_eq!(o.columns[0], "collection");
    let colls: Vec<&str> = o
        .rows
        .iter()
        .map(|r| r["collection"].as_str().unwrap())
        .collect();
    assert!(colls.contains(&"books"), "books present: {colls:?}");
    assert!(colls.contains(&"films"), "films present: {colls:?}");
    let scores: Vec<f64> = o
        .rows
        .iter()
        .map(|r| r["SCORE"].as_f64().unwrap())
        .collect();
    assert!(
        scores.windows(2).all(|w| w[0] >= w[1]),
        "global score order: {scores:?}"
    );
}

// @id TEST-INT-meta-160 @fr FR-75 @type INTEGRATION
#[test]
fn return_meta_reads_the_reserved_key_like_where_and_doc_underscore() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book("Dune", 1965, "n", "SET self:Book");
    db.run(&format!("UPDATE books ID '{id}' SET DOC.checked = true"));
    let by_meta = db.run("FIND IN books RETURN META.version, META.created, DOC.title");
    let by_doc = db.run("FIND IN books RETURN DOC._version, DOC._created, DOC.title");
    assert_eq!(by_meta.rows.len(), 1);
    // The column is named after the key it reads, so both spellings give the same row.
    assert_eq!(by_meta.rows, by_doc.rows, "{:?}", by_meta.rows);
    assert_eq!(by_meta.rows[0]["DOC._version"], json!(2));
    assert!(by_meta.rows[0]["DOC._created"].is_string());
    let filtered = db.run("FIND IN books WHERE META.version = 2 RETURN META.version");
    assert_eq!(filtered.rows.len(), 1, "WHERE and RETURN agree on META");
    let none = db.run("FIND IN books WHERE META.version = 9 RETURN META.version");
    assert_eq!(none.rows.len(), 0);
}

// @id TEST-INT-note-proj-180 @fr FR-49 @type INTEGRATION
// Why: RETURN NOTE used to hand back {text, passages}; readers want the text, and the
// passages (model, source, language) are diagnostics asked for by name.
#[test]
fn return_note_gives_the_text_and_note_passages_gives_the_diagnostics() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "Desert planet politics.", "SET self:Book");
    let text = db.run("FIND IN books RETURN NOTE");
    assert_eq!(text.columns, vec!["NOTE"]);
    assert_eq!(text.rows[0]["NOTE"], json!("Desert planet politics."));
    let multi = db.run("FIND IN * RETURN NOTE");
    assert_eq!(multi.rows[0]["NOTE"], json!("Desert planet politics."));
    let p = db.run("FIND IN books RETURN NOTE.passages");
    assert_eq!(p.columns, vec!["NOTE.passages"]);
    let first = &p.rows[0]["NOTE.passages"][0];
    assert_eq!(first["text"], json!("Desert planet politics."));
    assert_eq!(first["source"], json!("user"));
    assert!(first["model_version"].is_number() || first["model_version"].is_string());
    assert!(
        db.code("FIND IN books RETURN NOTE.nope")
            .starts_with("4QL-SYNTAX")
    );
}

// @id TEST-INT-insert-170 @fr FR-50 @type INTEGRATION
#[test]
fn insert_result_names_each_record_by_its_title_or_name_when_it_has_one() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run(
        "INSERT INTO books DOC {\"title\": \"Dune\"} NOTE 'a' GRAPH 'SET self:B', \
         DOC {\"name\": \"Emma\", \"title\": 7} NOTE 'b' GRAPH 'SET self:B', \
         DOC {\"year\": 1} NOTE 'c' GRAPH 'SET self:B'",
    );
    assert_eq!(o.columns, ["id", "label"]);
    let labels: Vec<_> = o.rows.iter().map(|r| r["label"].clone()).collect();
    assert_eq!(labels, [json!("Dune"), json!("Emma"), json!(null)]);
    assert_eq!(o.ids.len(), 3, "ids are unchanged");
    assert_eq!(o.rows[0]["id"], json!(o.ids[0]));
    // No record has a title or name: the result stays a plain list of ids.
    let plain = db.run("INSERT INTO books DOC {\"year\": 2} NOTE 'd' GRAPH 'SET self:B'");
    assert_eq!(plain.columns, ["id"]);
    assert!(plain.rows[0].get("label").is_none());
}

// @id TEST-INT-multi-130 @fr FR-66 @type INTEGRATION
#[test]
fn explicit_order_by_score_over_several_collections_follows_the_direction() {
    let mut db = TestDb::new();
    two_collections(&mut db);
    let scores = |db: &mut TestDb, dir: &str| -> Vec<f64> {
        let q = format!(
            "FIND IN * WHERE NOTE NEAR 'desert planet politics' RETURN DOC.title, SCORE ORDER BY SCORE {dir}"
        );
        db.run(&q)
            .rows
            .iter()
            .map(|r| r["SCORE"].as_f64().unwrap())
            .collect()
    };
    let desc = scores(&mut db, "DESC");
    let asc = scores(&mut db, "ASC");
    assert_eq!(desc.len(), 2, "{desc:?}");
    assert!(desc.windows(2).all(|w| w[0] >= w[1]), "DESC: {desc:?}");
    assert!(asc.windows(2).all(|w| w[0] <= w[1]), "ASC: {asc:?}");
    assert_ne!(
        desc, asc,
        "the two scores differ, so the directions must differ"
    );
}

// @id TEST-INT-kind-158 @fr FR-74 @type INTEGRATION
#[test]
fn find_kind_counts_only_the_rows_that_match_the_filter() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    db.insert_book(
        "Emma",
        1815,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Jane Austen'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let o = db.run("FIND NODES WHERE p.name = 'Frank Herbert' RETURN labels");
    assert_eq!(o.rows.len(), 1);
    assert_eq!(
        o.counts["matched"], 1,
        "matched counts the filtered rows, not every node"
    );
    assert_eq!(o.counts["returned"], 1);
    let rels = db.run("FIND RELATIONSHIPS WHERE type = 'NO_SUCH_TYPE'");
    assert_eq!(rels.counts["matched"], 0);
    assert_eq!(rels.rows.len(), 0);
}

// @id TEST-INT-multi-121 @fr FR-67 @type INTEGRATION
#[test]
fn multi_update_without_expect_is_a_dry_run() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book("Dune", 1965, "note", "SET self:Book");
    let before = db.run(&format!("GET FROM books ID '{id}'")).rows[0].clone();
    let o = db.run("UPDATE * WHERE DOC.year = 1965 SET DOC.year = 1900");
    assert_eq!(o.counts["matched"], 1);
    assert!(o.extra.get("dry_run").is_some(), "dry-run marker expected");
    let after = db.run(&format!("GET FROM books ID '{id}'")).rows[0].clone();
    assert_eq!(before, after, "dry run changed nothing");
}

// @id TEST-INT-multi-122 @fr FR-67 @type INTEGRATION
#[test]
fn multi_delete_with_expect_mismatch_writes_nothing() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n1", "SET self:Book");
    db.insert_book("Nova", 1968, "n2", "SET self:Book");
    let e = db.code("DELETE FROM * WHERE DOC.year < 1970 EXPECT 5");
    assert_eq!(e, "4QL-EXPECT-MISMATCH");
    assert_eq!(db.run("FIND IN books").counts["matched"], 2);
}

// @id TEST-INT-multi-123 @fr FR-67 @type INTEGRATION
#[test]
fn multi_update_with_matching_expect_applies_everywhere() {
    let mut db = TestDb::new();
    two_collections(&mut db);
    let o = db.run("UPDATE * WHERE DOC.year > 1900 SET DOC.seen = true EXPECT 2");
    assert_eq!(o.counts["updated"], 2);
    assert_eq!(
        db.run("FIND IN books WHERE DOC.seen = true").counts["matched"],
        1
    );
    assert_eq!(
        db.run("FIND IN films WHERE DOC.seen = true").counts["matched"],
        1
    );
}

// @id TEST-INT-multi-124 @fr FR-68 @type INTEGRATION
#[test]
fn mass_write_requires_admin_role() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    db.session.role = fouralldb_core::fql::Role::Write;
    let e = db.code("UPDATE * WHERE DOC.year < 1900 SET DOC.a = 1");
    assert_eq!(e, "AUTH-FORBIDDEN");
    db.session.role = fouralldb_core::fql::Role::Admin;
    db.run("UPDATE * WHERE DOC.year < 1900 SET DOC.a = 1");
}

// @id TEST-INT-multi-125 @fr FR-67 @type INTEGRATION
#[test]
fn multi_update_rejects_binary_stream_and_reserved_keys() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    assert_eq!(
        db.code("UPDATE * WHERE DOC.year < 3000 SET DOC._x = 1"),
        "4QL-DOC-RESERVED-KEY"
    );
    assert_eq!(
        db.code("UPDATE * WHERE DOC.year < 3000 BINARY STREAM 'f'"),
        "4QL-SCOPE-STREAM"
    );
}

// @id TEST-INT-multi-126 @fr FR-67 @type INTEGRATION
#[test]
fn max_bounds_cap_mass_writes() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n1", "SET self:Book");
    db.insert_book("Nova", 1968, "n2", "SET self:Book");
    let e = db.code("UPDATE * WHERE DOC.year < 3000 SET DOC.a = 1 MAX 1");
    assert_eq!(e, "4QL-MAX-AFFECTED");
    assert_eq!(db.run("FIND IN books WHERE DOC.a = 1").counts["matched"], 0);
}

// @id TEST-INT-multi-127 @fr FR-67 @type INTEGRATION
#[test]
fn single_collection_expect_reselects_inside_the_lock() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n1", "SET self:Book");
    let o = db.run("DELETE FROM books WHERE DOC.year < 1970 EXPECT 1");
    assert_eq!(o.counts["deleted"], 1);
    db.insert_book("Nova", 1968, "n2", "SET self:Book");
    let e = db.code("DELETE FROM books WHERE DOC.year < 3000 EXPECT 9");
    assert_eq!(e, "4QL-EXPECT-MISMATCH");
}

// @id TEST-INT-multi-128 @fr FR-70 @type INTEGRATION
#[test]
fn cancelled_mass_write_commits_nothing() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let stmt = fouralldb_core::fql::parse("UPDATE * WHERE DOC.year < 3000 SET DOC.a = 1 EXPECT 1")
        .unwrap();
    let mut session = db.session.clone();
    let r = db.engine.execute_with_cancel(
        &stmt,
        &mut session,
        &fouralldb_core::engine::Params::default(),
        None,
        cancel,
    );
    assert!(r.is_err(), "cancelled statement must fail");
    assert_eq!(db.run("FIND IN books WHERE DOC.a = 1").counts["matched"], 0);
}

// --- Graph first class: GRAPH WRITE statement (FR-71/FR-72; ADR-0014) ---

// @id TEST-INT-graphwrite-130 @fr FR-72 @fr FR-71 @type INTEGRATION
#[test]
fn graph_write_creates_a_free_element() {
    let mut db = TestDb::new();
    db.books();
    // INV-15: application requires EXPECT; a bare statement is a dry run.
    db.run("GRAPH WRITE $$CREATE (t:Tag {name: 'urgent'})$$ EXPECT 1");
    let o = db.run("CYPHER $$MATCH (t:Tag) RETURN t.name$$");
    assert_eq!(o.rows.len(), 1, "free node created and readable: {o:?}");
}

// @id TEST-INT-graphwrite-131 @fr FR-67 @fr FR-72 @type INTEGRATION
#[test]
fn graph_write_without_expect_is_a_dry_run() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run("GRAPH WRITE $$CREATE (t:Tag {name: 'x'})$$");
    assert!(o.extra.get("dry_run").is_some(), "dry run marker");
    assert_eq!(
        db.run("CYPHER $$MATCH (t:Tag) RETURN t.name$$").rows.len(),
        0
    );
}

// @id TEST-INT-graphwrite-132 @fr FR-67 @fr FR-72 @type INTEGRATION
#[test]
fn graph_write_with_expect_applies() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run("GRAPH WRITE $$CREATE (t:Tag {name: 'x'})$$ EXPECT 1");
    assert_eq!(o.counts["affected"], 1);
    assert_eq!(
        db.run("CYPHER $$MATCH (t:Tag) RETURN t.name$$").rows.len(),
        1
    );
}

// @id TEST-INT-graphwrite-133 @fr FR-67 @fr FR-72 @type INTEGRATION
#[test]
fn graph_write_expect_mismatch_writes_nothing() {
    let mut db = TestDb::new();
    db.books();
    let e = db.code("GRAPH WRITE $$CREATE (t:Tag {name: 'x'})$$ EXPECT 9");
    assert_eq!(e, "4QL-EXPECT-MISMATCH");
    assert_eq!(
        db.run("CYPHER $$MATCH (t:Tag) RETURN t.name$$").rows.len(),
        0
    );
}

// @id TEST-INT-graphwrite-134 @fr FR-72 @fr FR-71 @type INTEGRATION
#[test]
fn graph_write_delete_owned_needs_force() {
    let mut db = TestDb::new();
    db.books();
    // The Author is owned by the record (MERGE creates, self links it).
    let id = db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let e = db.code("GRAPH WRITE $$MATCH (a:Author) DETACH DELETE a$$");
    assert_eq!(e, "4QL-GRAPH-OWNERSHIP");
    assert_eq!(
        db.run(&format!("GET FROM books ID '{id}'")).rows.len(),
        1,
        "record intact"
    );
}

// @id TEST-INT-graphwrite-135 @fr FR-72 @fr FR-71 @type INTEGRATION
#[test]
fn graph_write_never_touches_anchors_even_with_force() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    let e = db.code("GRAPH WRITE $$MATCH (r:Record) DETACH DELETE r$$ FORCE");
    assert_eq!(e, "GRF-FORBIDDEN");
}

// @id TEST-INT-graphwrite-136 @fr FR-72 @fr FR-68 @type INTEGRATION
#[test]
fn graph_write_force_requires_admin() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    db.session.role = fouralldb_core::fql::Role::Write;
    let e = db.code("GRAPH WRITE $$MATCH (b:Book) DETACH DELETE b$$ FORCE");
    assert_eq!(e, "AUTH-FORBIDDEN");
    db.session.role = fouralldb_core::fql::Role::Admin;
    let o = db.run(
        "GRAPH WRITE $$MATCH (a:Author {name: 'Frank Herbert'}) DETACH DELETE a$$ EXPECT 2 FORCE",
    );
    assert_eq!(
        o.counts["affected"], 2,
        "admin FORCE deletes the owned node"
    );
    assert_eq!(
        db.run("CYPHER $$MATCH (a:Author) RETURN a.name$$")
            .rows
            .len(),
        0
    );
}

// @id TEST-INT-graphwrite-137 @fr FR-72 @type INTEGRATION
#[test]
fn graph_write_set_on_owned_needs_force() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    assert_eq!(
        db.code("GRAPH WRITE $$MATCH (a:Author) SET a.name = 'X'$$"),
        "4QL-GRAPH-OWNERSHIP"
    );
    assert_eq!(
        db.code("GRAPH WRITE $$MATCH (a:Author) REMOVE a.name$$"),
        "4QL-GRAPH-OWNERSHIP"
    );
    assert_eq!(
        db.run("CYPHER $$MATCH (a:Author {name: 'Frank Herbert'}) RETURN a.name$$")
            .rows
            .len(),
        1,
        "owned node untouched"
    );
}
// @id TEST-INT-graphwrite-138 @fr FR-71 @fr FR-72 @type INTEGRATION
#[test]
fn free_element_survives_gc_and_record_deletion() {
    let mut db = TestDb::new();
    db.books();
    db.run("GRAPH WRITE $$CREATE (t:Tag {name: 'scifi'})$$ EXPECT 1");
    let id = db.insert_book(
        "Dune",
        1965,
        "n",
        "MATCH (t:Tag {name: 'scifi'}) CREATE (self)-[:TAGGED]->(t)",
    );
    assert_eq!(db.stat("free_nodes"), 1);
    db.run(&format!("DELETE FROM books WHERE ID = '{id}' EXPECT 1"));
    assert_eq!(
        db.run("CYPHER $$MATCH (t:Tag) RETURN t.name$$").rows.len(),
        1,
        "free node survived the record deletion and GC"
    );
    db.run("GRAPH WRITE $$MATCH (t:Tag {name: 'scifi'}) SET t.name = 'classic'$$ EXPECT 1");
}
// @id TEST-INT-graphwrite-139 @fr FR-71 @type INTEGRATION
#[test]
fn stats_counts_free_graph_elements() {
    let mut db = TestDb::new();
    db.books();
    assert_eq!(db.stat("free_nodes"), 0);
    assert_eq!(db.stat("free_relationships"), 0);
    db.run(
        "GRAPH WRITE $$CREATE (a:Tag {name: 'x'}) CREATE (b:Tag {name: 'y'}) CREATE (a)-[:NEXT]->(b)$$ EXPECT 3",
    );
    assert_eq!(db.stat("free_nodes"), 2);
    assert_eq!(db.stat("free_relationships"), 1);
}
// @id TEST-INT-graphwrite-140 @fr FR-71 @fr FR-72 @type INTEGRATION
#[test]
fn legacy_null_owner_stays_immutable() {
    let mut db = TestDb::new();
    db.books();
    let g = "SET self:Book MERGE (a:Author {name: 'Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)";
    let r1 = db.insert_book("Dune", 1965, "n", g);
    let r2 = db.insert_book("Dune Messiah", 1969, "n", g);
    db.run(&format!("DELETE FROM books WHERE ID = '{r1}' EXPECT 1"));
    assert_eq!(
        db.code("GRAPH WRITE $$MATCH (a:Author) SET a.name = 'X'$$"),
        "4QL-GRAPH-OWNERSHIP",
        "legacy author needs FORCE"
    );
    assert_eq!(db.stat("free_nodes"), 0, "legacy is not free");
    assert_eq!(
        db.run("CYPHER $$MATCH (a:Author {name: 'Herbert'}) RETURN a.name$$")
            .rows
            .len(),
        1
    );
    let mut db = db.reopen();
    assert_eq!(
        db.code("GRAPH WRITE $$MATCH (a:Author) SET a.name = 'X'$$"),
        "4QL-GRAPH-OWNERSHIP",
        "legacy stays immutable after reopen"
    );
    db.run("GRAPH WRITE $$MATCH (a:Author) SET a.name = 'Frank Herbert'$$ EXPECT 1 FORCE");
    db.run(&format!("DELETE FROM books WHERE ID = '{r2}' EXPECT 1"));
    assert_eq!(
        db.run("CYPHER $$MATCH (a:Author) RETURN a.name$$")
            .rows
            .len(),
        0,
        "legacy orphan collected by GC after the last user is gone"
    );
}

// --- F3: FIND <tipo> + META/BINARY filters (FR-74..78) ---

fn jpegb() -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
    v.extend(std::iter::repeat_n(0u8, 60));
    v
}

fn insert_book_with_file(db: &mut TestDb, io: &mut MemIo, title: &str) -> String {
    io.files.insert(format!("covers/{title}.jpg"), jpegb());
    db.run_with(
        &format!(
            "INSERT INTO books DOC {{\"title\": \"{title}\"}} NOTE 'cover' GRAPH 'SET self:Book' BINARY STREAM 'covers/{title}.jpg'"
        ),
        json!({}),
        Some(io),
    )
    .ids[0]
    .clone()
}
// @id TEST-INT-kind-150 @fr FR-74 @type INTEGRATION
#[test]
fn find_collections_filters_and_projects_typed_fields() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    let o = db.run("FIND COLLECTIONS WHERE records > 0 RETURN name, records");
    assert_eq!(o.rows.len(), 1);
    assert_eq!(o.rows[0]["name"], json!("books"));
    assert_eq!(o.rows[0]["records"], json!(1));
}
// @id TEST-INT-kind-151 @fr FR-74 @fr FR-78 @type INTEGRATION
#[test]
fn find_collections_counter_is_incremental() {
    let mut db = TestDb::new();
    db.books();
    let r1 = db.insert_book("Dune", 1965, "n", "SET self:Book");
    let r2 = db.insert_book("Dune Messiah", 1969, "n", "SET self:Book");
    assert_eq!(
        db.run("FIND COLLECTIONS RETURN records").rows[0]["records"],
        json!(2)
    );
    db.run(&format!("DELETE FROM books WHERE ID = '{r1}' EXPECT 1"));
    assert_eq!(
        db.run("FIND COLLECTIONS RETURN records").rows[0]["records"],
        json!(1),
        "counter decrements on delete (FR-78: no O(N) record_ids scan)"
    );
    let _ = r2;
}
// @id TEST-INT-kind-152 @fr FR-74 @type INTEGRATION
#[test]
fn find_binaries_filters_by_media_type() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let id = insert_book_with_file(&mut db, &mut io, "Dune");
    let o = db.run("FIND BINARIES WHERE media_type = 'image/jpeg' RETURN hash, size, name");
    assert_eq!(o.rows.len(), 1);
    assert_eq!(o.rows[0]["name"], json!("Dune.jpg"));
    assert_eq!(o.rows[0]["size"], json!(jpegb().len()));
    assert_eq!(
        o.rows[0]["hash"],
        json!(blake3::hash(&jpegb()).to_hex().to_string())
    );
    let _ = id;
}
// @id TEST-INT-kind-153 @fr FR-74 @type INTEGRATION
#[test]
fn find_indexes_lists_collection_path_and_entries() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    db.run("CREATE INDEX ON books (year)");
    let o = db.run("FIND INDEXES RETURN collection, path");
    assert_eq!(o.rows.len(), 1);
    assert_eq!(o.rows[0]["collection"], json!("books"));
    assert_eq!(o.rows[0]["path"], json!("year"));
}
// @id TEST-INT-kind-154 @fr FR-74 @type INTEGRATION
#[test]
fn find_nodes_filters_properties_and_projects_owner() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let o = db.run("FIND NODES WHERE p.name = 'Frank Herbert' RETURN labels, owner");
    assert_eq!(o.rows.len(), 1);
    assert_eq!(o.rows[0]["labels"], json!(["Author"]));
    assert_eq!(o.rows[0]["owner"], json!(id));
}
// @id TEST-INT-kind-156 @fr FR-74 @fr NFR-05 @type INTEGRATION
#[test]
fn find_nodes_without_return_names_its_columns() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    let o = db.run("FIND NODES");
    assert!(!o.rows.is_empty());
    assert!(
        !o.columns.iter().any(|c| c == "*"),
        "a literal star column cannot project any value: {:?}",
        o.columns
    );
    assert_eq!(o.columns.first().map(String::as_str), Some("id"));
    for key in ["labels", "p", "owner"] {
        assert!(o.columns.iter().any(|c| c == key), "{key}: {:?}", o.columns);
    }
    for c in &o.columns {
        assert!(o.rows[0].contains_key(c), "column {c} is not in the row");
    }
}
// @id TEST-INT-kind-155 @fr FR-74 @type INTEGRATION
#[test]
fn find_relationships_filters_by_type() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "n",
        "SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let o = db.run("FIND RELATIONSHIPS WHERE type = 'WRITTEN_BY' RETURN from, to");
    assert_eq!(o.rows.len(), 1);
}
// @id TEST-INT-kind-156 @fr FR-74 @type INTEGRATION
#[test]
fn find_passages_filters_by_record() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book("Dune", 1965, "desert planet politics", "SET self:Book");
    let o = db.run(&format!(
        "FIND PASSAGES WHERE record = '{id}' RETURN text, source"
    ));
    assert_eq!(o.rows.len(), 1);
    assert_eq!(o.rows[0]["source"], json!("user"));
}
// @id TEST-INT-kind-157 @fr FR-74 @fr FR-76 @type INTEGRATION
#[test]
fn find_chunks_lists_only() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let _ = insert_book_with_file(&mut db, &mut io, "Dune");
    let o = db.run("FIND CHUNKS RETURN hash, size, stored, refcount");
    assert!(!o.rows.is_empty());
    assert!(o.rows[0]["refcount"].as_u64().unwrap() >= 1);
}
// @id TEST-INT-kind-158 @fr FR-74 @type INTEGRATION
#[test]
fn collection_named_binaries_still_findable_via_in() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION binaries");
    db.run("INSERT INTO binaries DOC {\"title\": \"B\"} NOTE 'n' GRAPH 'SET self:Binary2'");
    let o = db.run("FIND IN binaries WHERE DOC.title = 'B' RETURN DOC.title");
    assert_eq!(o.rows.len(), 1, "keyword is contextual (FR-74)");
}
// @id TEST-INT-kind-159 @fr FR-74 @type INTEGRATION
#[test]
fn read_role_can_find_kinds() {
    let mut db = TestDb::new();
    db.books();
    db.session.role = fouralldb_core::fql::Role::Read;
    let o = db.run("FIND COLLECTIONS RETURN name");
    assert_eq!(o.rows.len(), 1);
}
// @id TEST-INT-kind-160 @fr FR-75 @type INTEGRATION
#[test]
fn meta_and_binary_fields_work_in_where_and_order_by() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let _ = insert_book_with_file(&mut db, &mut io, "Dune");
    let o = db.run(
        "FIND IN books WHERE BINARY.media_type = 'image/jpeg' RETURN ID ORDER BY META.created DESC",
    );
    assert_eq!(
        o.rows.len(),
        1,
        "FR-75: BINARY.*/META.* in WHERE and ORDER BY"
    );
}
// @id TEST-INT-kind-161 @fr FR-78 @type INTEGRATION
#[test]
fn find_multi_respects_result_limit_early() {
    let mut db = TestDb::with_config(fouralldb_core::engine::EngineConfig {
        max_result_rows: 1,
        ..fouralldb_core::engine::EngineConfig::default()
    });
    db.books();
    db.insert_book("Dune", 1965, "n", "SET self:Book");
    db.insert_book("Dune Messiah", 1969, "n", "SET self:Book");
    assert_eq!(
        db.code("FIND IN books WHERE DOC.year > 0"),
        "SRV-RESULT-LIMIT"
    );
}

// @id TEST-INT-insert-100 @fr FR-03 @fr FR-19 @type INTEGRATION
// Finding a02: a MATCH in G that finds nothing must not pass silently; the record is still stored.
#[test]
fn insert_warns_when_a_graph_match_finds_no_target() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run(
        "INSERT INTO books DOC {\"t\": 1} NOTE 'n' GRAPH $$ SET self:Film MATCH (b:Book {title:'ghost'}) CREATE (self)-[:BASED_ON]->(b) $$",
    );
    assert_eq!(o.counts["inserted"], 1);
    assert_eq!(o.warnings.len(), 1);
    assert_eq!(o.warnings[0].code, "4QL-GRAPH-NO-MATCH");
}

// @id TEST-INT-insert-101 @fr FR-19 @type INTEGRATION
#[test]
fn insert_does_not_warn_when_every_graph_match_finds_a_target() {
    let mut db = TestDb::new();
    db.books();
    db.run(
        "INSERT INTO books DOC {\"t\": 1} NOTE 'n' GRAPH $$ SET self:Book, self.title = 'real' $$",
    );
    let o = db.run(
        "INSERT INTO books DOC {\"t\": 2} NOTE 'n' GRAPH $$ SET self:Film MATCH (b:Book {title:'real'}) CREATE (self)-[:BASED_ON]->(b) $$",
    );
    assert!(o.warnings.is_empty(), "{:?}", o.warnings);
}

// @id TEST-INT-insert-102 @fr FR-14 @type INTEGRATION
// Finding a09: an oversized note gets its own code and reports the limit in bytes (not characters).
#[test]
fn an_oversized_note_is_refused_with_its_own_code_and_stores_nothing() {
    let cfg = fouralldb_core::engine::EngineConfig {
        workers: 1,
        max_note_size: 100,
        ..Default::default()
    };
    let mut db = TestDb::with_config(cfg);
    db.books();
    let boundary = "a".repeat(100);
    db.run(&format!(
        "INSERT INTO books DOC {{\"t\": 1}} NOTE '{boundary}' GRAPH 'SET self:B'"
    ));
    // 60 two-byte characters = 120 bytes: under 100 characters, over 100 bytes.
    let multibyte = "é".repeat(60);
    let e = db
        .try_run(&format!(
            "INSERT INTO books DOC {{\"t\": 2}} NOTE '{multibyte}' GRAPH 'SET self:B'"
        ))
        .unwrap_err();
    assert_eq!(e.code, "4QL-NOTE-TOO-LARGE");
    assert!(
        e.args.iter().any(|(k, v)| k == "limit" && v == "100"),
        "{:?}",
        e.args
    );
    assert_eq!(db.stat("records"), 1);
}

// @id TEST-INT-find-100 @fr FR-08 @fr NFR-04 @type INTEGRATION
// Property (F1.4): FIND ... ORDER BY equals an in-memory sort of the same data, both directions,
// with ties, negatives and documents that lack the field (missing values last ascending).
#[test]
fn find_order_by_matches_an_in_memory_sort_for_generated_data() {
    let mut db = TestDb::new();
    db.books();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut years: Vec<Option<i64>> = Vec::new();
    for i in 0..60 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let y = ((seed >> 33) % 21) as i64 - 10; // many ties, negatives
        let doc = if i % 7 == 3 {
            json!({"i": i})
        } else {
            json!({"i": i, "year": y})
        };
        years.push(if i % 7 == 3 { None } else { Some(y) });
        db.run_with(
            "INSERT INTO books DOC $d NOTE 'n' GRAPH 'SET self:B'",
            json!({"d": doc}),
            None,
        );
    }
    for desc in [false, true] {
        let dir = if desc { "DESC" } else { "ASC" };
        let o = db.run(&format!(
            "FIND IN books RETURN DOC.i, DOC.year ORDER BY DOC.year {dir} LIMIT 1000"
        ));
        let got: Vec<Option<i64>> = o.rows.iter().map(|r| r["DOC.year"].as_i64()).collect();
        let mut want = years.clone();
        want.sort_by(|a, b| match (a, b) {
            (Some(x), Some(y)) => {
                if desc {
                    y.cmp(x)
                } else {
                    x.cmp(y)
                }
            }
            (Some(_), None) => {
                if desc {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            }
            (None, Some(_)) => {
                if desc {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            }
            (None, None) => std::cmp::Ordering::Equal,
        });
        assert_eq!(got, want, "ORDER BY DOC.year {dir}");
    }
}

// @id TEST-INT-gc-100 @fr FR-83 @nfr NFR-03 @type INTEGRATION
// Why: concurrent writers must all persist through the barrier (group commit, a04). Sharing of
// flushes depends on fsync latency, so it is proven deterministically by TEST-UNIT-gc-100.
#[test]
fn concurrent_inserts_all_persist_and_flush_through_the_barrier() {
    use fouralldb_core::engine::{Engine, EngineConfig, Session};
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), EngineConfig::default()).unwrap();
    let mut s = Session::admin();
    let q = fouralldb_core::fql::parse("CREATE COLLECTION c").unwrap();
    engine
        .execute(&q, &mut s, &Default::default(), None)
        .unwrap();
    let (threads, each) = (8, 6);
    std::thread::scope(|sc| {
        for t in 0..threads {
            let engine = &engine;
            sc.spawn(move || {
                let mut s = Session::admin();
                for i in 0..each {
                    let q = fouralldb_core::fql::parse(&format!(
                        r#"INSERT INTO c DOC {{"t":{t},"i":{i}}} NOTE "note {t} {i}" GRAPH $$ SET self:N $$"#
                    ))
                    .unwrap();
                    engine
                        .execute(&q, &mut s, &Default::default(), None)
                        .unwrap();
                }
            });
        }
    });
    let total = threads * each;
    let q = fouralldb_core::fql::parse("FIND IN c RETURN DOC.t").unwrap();
    let out = engine
        .execute(&q, &mut Session::admin(), &Default::default(), None)
        .unwrap();
    assert_eq!(out.rows.len(), total);
    assert!(
        engine.flush_count() >= 1 && engine.flush_count() <= total as u64,
        "flushes {} for {total} inserts",
        engine.flush_count()
    );
}

// @id TEST-INT-del-100 @fr FR-19 @fr FR-20 @type INTEGRATION
// Why: deleting a record that another record links to silently removed that record's edge (F4.6).
#[test]
fn deleting_a_record_that_other_records_link_to_warns_with_the_count() {
    let mut db = TestDb::new();
    db.books();
    let book = db.insert_book("Dune", 1965, "desert", "SET self:Book, self.title = 'Dune'");
    db.run("CREATE COLLECTION films");
    for t in ["F1", "F2"] {
        db.run(&format!(
            r#"INSERT INTO films DOC {{"title":"{t}"}} NOTE "film" GRAPH $$ SET self:Film MATCH (b:Book {{title:'Dune'}}) CREATE (self)-[:BASED_ON]->(b) $$"#
        ));
    }
    let o = db.run(&format!("DELETE FROM books ID '{book}'"));
    let w: Vec<_> = o
        .warnings
        .iter()
        .filter(|w| w.code == "GRF-DANGLING")
        .collect();
    assert_eq!(w.len(), 1);
    assert!(w[0].args.contains(&("count".into(), "2".into())));
    let free = db.run("INSERT INTO books DOC {\"t\":1} NOTE \"n\" GRAPH $$ SET self:B $$");
    assert!(free.warnings.iter().all(|w| w.code != "GRF-DANGLING"));
}

// @id TEST-INT-insert-103 @fr FR-03 @fr FR-19 @type INTEGRATION
// Why: `REQUIRE MATCH` turns the silent "MATCH found nothing" into an error that stores nothing
// (F1.2): a batch with one unmatched record keeps none of its records.
#[test]
fn require_match_fails_atomically_when_a_graph_match_finds_nothing() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:Book, self.title = 'Dune'");
    let ok = r#"DOC {"t":"ok"} NOTE "a" GRAPH $$ SET self:Film MATCH (b:Book {title:'Dune'}) CREATE (self)-[:BASED_ON]->(b) $$ REQUIRE MATCH"#;
    let miss = r#"DOC {"t":"miss"} NOTE "b" GRAPH $$ SET self:Film MATCH (b:Book {title:'Nope'}) CREATE (self)-[:BASED_ON]->(b) $$ REQUIRE MATCH"#;
    db.run("CREATE COLLECTION films");
    assert_eq!(
        db.code(&format!("INSERT INTO films {ok}, {miss}")),
        "4QL-GRAPH-REQUIRED"
    );
    assert_eq!(db.run("FIND IN films").rows.len(), 0, "nothing stored");
    db.run(&format!("INSERT INTO films {ok}"));
    assert_eq!(db.run("FIND IN films").rows.len(), 1);
    // Without REQUIRE the old behaviour stays: stored, with the warning.
    let o = db.run(
        &miss
            .replace(" REQUIRE MATCH", "")
            .replace("DOC", "INSERT INTO films DOC"),
    );
    assert!(o.warnings.iter().any(|w| w.code == "4QL-GRAPH-NO-MATCH"));
}

// @id TEST-INT-upd-100 @fr FR-03 @fr FR-19 @type INTEGRATION
#[test]
fn update_graph_require_match_keeps_the_old_graph_when_nothing_matches() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:Book, self.title = 'Dune'");
    let id = db
        .run(r#"INSERT INTO books DOC {"title":"Film"} NOTE "f" GRAPH $$ SET self:Film MATCH (b:Book {title:'Dune'}) CREATE (self)-[:BASED_ON]->(b) $$"#)
        .ids[0]
        .clone();
    let q = format!(
        "UPDATE books ID '{id}' GRAPH $$ SET self:Film MATCH (b:Book {{title:'Nope'}}) CREATE (self)-[:BASED_ON]->(b) $$ REQUIRE MATCH"
    );
    assert_eq!(db.code(&q), "4QL-GRAPH-REQUIRED");
    let n = db.run("CYPHER $$ MATCH (:Film)-[r:BASED_ON]->(:Book) RETURN count(r) $$");
    assert_eq!(
        n.rows[0].values().next().unwrap(),
        &json!(1),
        "old link kept"
    );
}

// @id TEST-INT-hint-100 @fr FR-45 @fr NFR-02 @type INTEGRATION
// Why: F3.6 — a filter on a field without an index that scans many records says which index
// would help; with the index, or on a small collection, there is no hint.
#[test]
fn a_big_unindexed_filter_hints_the_index_that_would_help() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION big");
    let docs: Vec<String> = (0..1200)
        .map(|i| {
            format!(
                r#"DOC {{"n":{i},"g":{}}} NOTE "x {i}" GRAPH $$ SET self:B $$"#,
                i % 7
            )
        })
        .collect();
    for chunk in docs.chunks(300) {
        db.run(&format!("INSERT INTO big {}", chunk.join(", ")));
    }
    let hint = |o: &fouralldb_core::engine::Outcome| {
        o.warnings
            .iter()
            .find(|w| w.code == "4QL-HINT-INDEX")
            .cloned()
    };
    let o = db.run("FIND IN big WHERE DOC.g = 3 AND DOC.n > 10 RETURN ID LIMIT 5");
    let w = hint(&o).expect("hint expected");
    assert!(
        w.args.contains(&("path".into(), "g".into())),
        "{:?}",
        w.args
    );
    assert!(w.args.contains(&("collection".into(), "big".into())));
    db.run("CREATE INDEX ON big (g)");
    assert!(hint(&db.run("FIND IN big WHERE DOC.g = 3 RETURN ID LIMIT 5")).is_none());
    // Small collections and unfiltered scans stay quiet.
    db.books();
    db.insert_book("Dune", 1965, "d", "SET self:B");
    assert!(hint(&db.run("FIND IN books WHERE DOC.year = 1965")).is_none());
    assert!(hint(&db.run("FIND IN big RETURN ID LIMIT 5")).is_none());
}

// @id TEST-INT-multi-123 @fr FR-66 @type INTEGRATION
// Why: `FIND IN * RETURN COLLECTION, ...` listed the `collection` column twice.
#[test]
fn multi_collection_find_lists_the_collection_column_once() {
    let mut db = TestDb::new();
    two_collections(&mut db);
    for q in [
        "FIND IN * RETURN COLLECTION, DOC.title",
        "FIND IN * RETURN DOC.title, COLLECTION",
        "FIND IN * RETURN DOC.title",
    ] {
        let o = db.run(q);
        let n = o.columns.iter().filter(|c| *c == "collection").count();
        assert_eq!(n, 1, "{q}: {:?}", o.columns);
        assert_eq!(o.columns[0], "collection", "{q}");
        assert!(o.rows.iter().all(|r| r.contains_key("collection")), "{q}");
    }
}

// @id TEST-INT-insert-004 @fr FR-11 @type INTEGRATION
// Why: notes with no letter or digit (punctuation, emoji, zero-width) were embedded as noise.
#[test]
fn insert_rejects_a_note_with_no_letter_or_digit_and_stores_nothing() {
    let mut db = TestDb::new();
    db.books();
    let before = footprint(&mut db);
    for bad in [
        "...",
        "\u{1F600}",
        "\u{200B}",
        " - * ! ",
        "\u{200B}\u{FE0F}?",
    ] {
        let o = db.try_run_with(
            "INSERT INTO books DOC {} NOTE $n GRAPH 'SET self:X'",
            json!({"n": bad}),
            None,
        );
        assert_eq!(o.unwrap_err().code, "4QL-NOTE-EMPTY", "note {bad:?}");
    }
    assert_eq!(footprint(&mut db), before);
}

// @fr FR-07 @fr FR-17 @adr 0030: the row's `id` identifies the record; D and G do not repeat it.
#[test]
fn record_output_does_not_repeat_the_id_inside_doc_or_graph() {
    let mut db = TestDb::new();
    db.books();
    let id = db.run(DUNE).ids[0].clone();
    for q in [
        format!("GET FROM books ID '{id}' VERBOSITY full"),
        format!("GET FROM books ID '{id}'"),
        "FIND IN books RETURN DOC, GRAPH".to_owned(),
        "FIND IN * VERBOSITY full".to_owned(),
    ] {
        let out = serde_json::to_string(&db.run(&q).rows).unwrap();
        assert!(!out.contains("\"_id\""), "{q}: {out}");
    }
    // Still stored: explicit path and graph matching by anchor keep working.
    let o = db.run(&format!("GET FROM books ID '{id}' RETURN DOC._id"));
    assert_eq!(o.rows[0]["DOC._id"], json!(id));
    let o = db.run(&format!(
        "CYPHER $$MATCH (r:Record {{_id: '{id}'}}) RETURN r.collection AS c$$"
    ));
    assert_eq!(o.rows[0]["c"], json!("books"));
}

// @fr FR-17 @adr 0030: only the anchor's `_id` is redundant; a user node keeps its own.
#[test]
fn record_output_keeps_the_id_property_of_a_user_node() {
    let mut db = TestDb::new();
    db.books();
    let id = db
        .run("INSERT INTO books DOC {} NOTE 'n' GRAPH $$CREATE (self)-[:BY]->(:Author {_id: 'auth-17'})$$")
        .ids[0]
        .clone();
    let out = db.run(&format!("GET FROM books ID '{id}' VERBOSITY full"));
    let graph = serde_json::to_string(&out.rows[0]["graph"]).unwrap();
    assert!(graph.contains("\"_id\":\"auth-17\""), "{graph}");
    assert!(!graph.contains(&id), "{graph}");
}

// @id TEST-INT-ix-eq-prefix @fr FR-74 @type INTEGRATION
#[test]
fn an_equality_lookup_reads_only_its_value_and_never_a_longer_one() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION w");
    db.run("CREATE INDEX ON w (v)");
    for v in [
        "Gênesis 1:1",
        "Gênesis 1:10",
        "Gênesis 1:1",
        "Gênesis 1",
        "Êxodo 1:1",
    ] {
        db.run(&format!("INSERT INTO w DOC {{\"v\": \"{v}\"}} NOTE 'n'"));
    }
    db.run("INSERT INTO w DOC {\"v\": 11} NOTE 'n', DOC {\"v\": 1} NOTE 'n', DOC {\"v\": [\"Gênesis 1:1\", \"x\"]} NOTE 'n'");
    let mut count = |q: &str| db.run(q).rows.len();
    assert_eq!(
        count("FIND IN w WHERE DOC.v = 'Gênesis 1:1'"),
        3,
        "two strings and one array element"
    );
    assert_eq!(count("FIND IN w WHERE DOC.v = 'Gênesis 1'"), 1);
    assert_eq!(
        count("FIND IN w WHERE DOC.v = 1"),
        1,
        "a number is not the string '1'"
    );
    // 'Gênesis 1:10', 'Êxodo 1:1' and the array element 'x'.
    assert_eq!(
        count("FIND IN w WHERE DOC.v > 'Gênesis 1:1'"),
        3,
        "a range still walks the index"
    );
    let plan = db.run("EXPLAIN FIND IN w WHERE DOC.v = 'Gênesis 1:1'");
    assert_eq!(plan.rows[0]["step"], json!("index_lookup"));
    assert_eq!(plan.rows[0]["est_rows"], json!(3));
}
