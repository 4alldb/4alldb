// SPDX-License-Identifier: AGPL-3.0-only
//! Hybrid note search (ADR-0024): `NOTE NEAR ... [USING VECTOR|LEXICAL|HYBRID]`.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::TestDb;
use fouralldb_core::engine::EngineConfig;
use serde_json::{Value, json};

fn notes(db: &mut TestDb, coll: &str, items: &[(&str, &str)]) {
    db.run(&format!("CREATE COLLECTION IF NOT EXISTS {coll}"));
    for (k, n) in items {
        db.run_with(
            &format!("INSERT INTO {coll} DOC $d NOTE $n GRAPH 'SET self:N'"),
            json!({"d": {"k": k}, "n": n}),
            None,
        );
    }
}

/// Keys in result order and their scores.
fn search(db: &mut TestDb, scope: &str, q: &str, using: &str) -> Vec<(String, f64)> {
    let o = db.run_with(
        &format!("FIND IN {scope} WHERE NOTE NEAR $q {using} RETURN DOC.k, SCORE ORDER BY SCORE DESC LIMIT 100"),
        json!({"q": q}),
        None,
    );
    o.rows
        .iter()
        .map(|r| {
            (
                r["DOC.k"].as_str().unwrap().to_owned(),
                r["SCORE"].as_f64().unwrap(),
            )
        })
        .collect()
}

fn score_of(rows: &[(String, f64)], k: &str) -> f64 {
    rows.iter().find(|r| r.0 == k).map_or(0.0, |r| r.1)
}

const SET: &[(&str, &str)] = &[
    (
        "retry",
        "The helper retry_with_backoff doubles the wait after each failed call and gives up after five attempts.",
    ),
    (
        "pool",
        "The pool caps how many database sessions the service opens; extra requests wait in a queue.",
    ),
    (
        "wait",
        "Clients wait for the reply and give up after a timeout when the server does not answer.",
    ),
    (
        "bread",
        "Feed the starter with flour and water, then let the dough rise slowly in the fridge.",
    ),
    (
        "cafe",
        "Café coado: use água logo abaixo da fervura e pó de moagem média para evitar amargor.",
    ),
];

// @id TEST-INT-hyb-001 @fr FR-14 @type INTEGRATION
// Sentinel: forcing the vector-only score makes the identifier query lose its top place.
#[test]
fn hybrid_ranks_the_note_with_the_exact_identifier_first() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    let h = search(&mut db, "n", "retry with backoff", "");
    assert_eq!(h[0].0, "retry", "{h:?}");
    let l = search(&mut db, "n", "retryWithBackoff", "USING LEXICAL");
    assert_eq!(
        l[0].0, "retry",
        "camelCase splits into the same terms: {l:?}"
    );
}

// @id TEST-INT-hyb-002 @fr FR-14 @type INTEGRATION
// Invariant: the hybrid score is 0.7 x vector + 0.3 x lexical for every record.
#[test]
fn hybrid_score_is_the_fixed_convex_mix_of_vector_and_lexical() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    for q in ["database sessions queue", "pão fermentado", "timeout"] {
        let v = search(&mut db, "n", q, "USING VECTOR");
        let l = search(&mut db, "n", q, "USING LEXICAL");
        let h = search(&mut db, "n", q, "USING HYBRID");
        assert_eq!(h, search(&mut db, "n", q, ""), "HYBRID is the default");
        assert_eq!(h.len(), SET.len());
        for (k, s) in &h {
            let want = 0.7 * score_of(&v, k) + 0.3 * score_of(&l, k);
            assert!((s - want).abs() < 1e-4, "{q} {k}: {s} vs {want}");
        }
    }
}

// @id TEST-INT-hyb-003 @fr FR-14 @type INTEGRATION
#[test]
fn lexical_scores_are_zero_without_shared_terms_and_bounded_by_one() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    let l = search(&mut db, "n", "dough fridge", "USING LEXICAL");
    assert_eq!(l[0].0, "bread");
    assert!(l[0].1 > 0.0 && l[0].1 <= 1.0, "{l:?}");
    assert_eq!(
        l.len(),
        1,
        "only the note sharing a term is returned: {l:?}"
    );
    let m = db.run_with(
        "FIND IN n WHERE NOTE NEAR $q USING LEXICAL MIN SCORE 0.99 RETURN DOC.k",
        json!({"q": "dough fridge"}),
        None,
    );
    assert!(m.rows.is_empty(), "MIN SCORE filters the lexical score");
}

// @id TEST-INT-hyb-004 @fr FR-14 @fr FR-12 @type INTEGRATION
// A query with no term in the collection keeps the vector meaning (cross-language).
#[test]
fn cross_language_query_is_still_answered_by_the_vector_part() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    let h = search(&mut db, "n", "filter coffee bitter boiling water", "");
    assert_eq!(h[0].0, "cafe", "{h:?}");
}

// @id TEST-INT-hyb-005 @fr FR-47 @fr FR-14 @type INTEGRATION
#[test]
fn update_and_delete_change_what_the_lexical_index_finds() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    let only = |db: &mut TestDb, q: &str| {
        db.run_with(
            "FIND IN n WHERE NOTE NEAR $q USING LEXICAL MIN SCORE 0.01 RETURN DOC.k",
            json!({"q": q}),
            None,
        )
        .rows
        .iter()
        .map(|r| r["DOC.k"].clone())
        .collect::<Vec<Value>>()
    };
    assert_eq!(only(&mut db, "dough"), vec![json!("bread")]);
    db.run("UPDATE n WHERE DOC.k = 'bread' NOTE 'A recipe for zyxquux soup'");
    assert!(
        only(&mut db, "dough").is_empty(),
        "the old note text is gone"
    );
    assert_eq!(only(&mut db, "zyxquux"), vec![json!("bread")]);
    db.run("DELETE FROM n WHERE DOC.k = 'bread' EXPECT 1");
    assert!(
        only(&mut db, "zyxquux").is_empty(),
        "a deleted record is gone"
    );
}

// @id TEST-INT-hyb-006 @fr FR-14 @fr FR-15 @type INTEGRATION
// The lexical index is rebuilt from stored passages: after a restart (HNSW graph loaded
// from its file, which holds no text) and after REINDEX.
#[test]
fn lexical_index_is_rebuilt_after_restart_and_reindex() {
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        hnsw_threshold: 2,
        ..EngineConfig::default()
    });
    notes(&mut db, "n", SET);
    assert_eq!(search(&mut db, "n", "dough", "USING LEXICAL")[0].0, "bread");
    let mut db = db.reopen();
    assert_eq!(search(&mut db, "n", "dough", "USING LEXICAL")[0].0, "bread");
    assert_eq!(search(&mut db, "n", "retry with backoff", "")[0].0, "retry");
    db.run("REINDEX n");
    assert_eq!(search(&mut db, "n", "dough", "USING LEXICAL")[0].0, "bread");
}

// @id TEST-INT-hyb-007 @fr FR-14 @type INTEGRATION
#[test]
fn multi_collection_hybrid_scores_are_comparable() {
    let mut db = TestDb::new();
    notes(&mut db, "a", &SET[1..]);
    notes(&mut db, "b", &SET[..1]);
    let h = search(&mut db, "a, b", "retry with backoff", "");
    assert_eq!(h[0].0, "retry", "{h:?}");
    assert!(h.windows(2).all(|w| w[0].1 >= w[1].1));
}

// @id TEST-INT-hyb-008 @fr FR-14 @type INTEGRATION
#[test]
fn explain_shows_the_mode_and_both_search_steps() {
    let mut db = TestDb::new();
    notes(&mut db, "n", SET);
    let plan = |db: &mut TestDb, using: &str| {
        let o = db.run(&format!(
            "EXPLAIN FIND IN n WHERE NOTE NEAR 'dough' {using}"
        ));
        o.plan.unwrap().to_string()
    };
    let h = plan(&mut db, "");
    assert!(
        h.contains("\"mode\":\"hybrid\"")
            && h.contains("lexical_search")
            && h.contains("vector_search"),
        "{h}"
    );
    let v = plan(&mut db, "USING VECTOR");
    assert!(
        v.contains("\"mode\":\"vector\"") && !v.contains("lexical_search"),
        "{v}"
    );
}

// @id TEST-PERF-hyb-009 @fr FR-14 @type PERF
// Quality guard (ADR-0024, phase 0): on the synthetic set hybrid MRR >= 0.80 and >= 14/15
// exact-term queries at the top; vector alone stays below on exact terms.
#[test]
fn hybrid_quality_on_the_synthetic_set_beats_vector_on_exact_terms() {
    let data: Value = serde_json::from_str(include_str!("data/hybrid_eval.json")).unwrap();
    let mut db = TestDb::new();
    let items: Vec<(String, String)> = data["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n[0].as_str().unwrap().into(), n[1].as_str().unwrap().into()))
        .collect();
    let refs: Vec<(&str, &str)> = items
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    notes(&mut db, "e", &refs);
    let run = |db: &mut TestDb, using: &str| {
        let (mut rr, mut exact_top) = (0.0, 0);
        let qs = data["queries"].as_array().unwrap();
        for q in qs {
            let r = search(db, "e", q["q"].as_str().unwrap(), using);
            let pos = r
                .iter()
                .position(|x| x.0 == q["want"].as_str().unwrap())
                .unwrap_or(99);
            rr += 1.0 / (pos as f64 + 1.0);
            if q["kind"] == "exact" && pos == 0 {
                exact_top += 1;
            }
        }
        (rr / qs.len() as f64, exact_top)
    };
    let (mrr, exact) = run(&mut db, "");
    let (_, exact_vec) = run(&mut db, "USING VECTOR");
    assert!(mrr >= 0.80, "hybrid MRR {mrr}");
    assert!(exact >= 14, "hybrid exact top-1 {exact}/15");
    assert!(
        exact_vec < exact,
        "vector exact {exact_vec} vs hybrid {exact}"
    );
}
