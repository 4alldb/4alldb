// SPDX-License-Identifier: AGPL-3.0-only
//! JOIN between documents of different collections (ADR-0050, FR-133..FR-142).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{
    Change, DbError, EngineConfig, ExtTx, ExtView, JoinSchema, Outcome, Warning, WriteGuard,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Customers and orders whose names differ in case, accents and spacing.
fn shop() -> TestDb {
    shop_in(TestDb::new())
}

fn shop_in(mut db: TestDb) -> TestDb {
    for c in ["customers", "orders", "cities"] {
        db.run(&format!("CREATE COLLECTION {c}"));
    }
    db.run(
        r#"INSERT INTO customers
           DOC {"name": "Ana Souza", "city": "São Paulo", "active": true} NOTE 'n',
           DOC {"name": "Bruno Lima", "city": "Rio", "active": false} NOTE 'n',
           DOC {"name": "Carla Dias", "city": "Recife", "active": true} NOTE 'n'"#,
    );
    db.run(
        r#"INSERT INTO orders
           DOC {"no": 1, "customer": "ana souza", "total": 150} NOTE 'n',
           DOC {"no": 2, "customer": "Bruno Lima", "total": 80} NOTE 'n',
           DOC {"no": 3, "customer": "Bruno  Lima", "total": 300} NOTE 'n',
           DOC {"no": 4, "customer": "Nobody", "total": 500} NOTE 'n',
           DOC {"no": 5, "total": 10} NOTE 'n'"#,
    );
    db.run(r#"INSERT INTO cities DOC {"name": "sao paulo", "uf": "SP"} NOTE 'n'"#);
    db
}

const JOIN: &str = "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name";

/// Order numbers of the rows, in order.
fn nos(o: &Outcome) -> Vec<i64> {
    o.rows
        .iter()
        .map(|r| {
            let no = r.get("doc").and_then(|d| d.get("no")).or(r.get("DOC.no"));
            no.and_then(Value::as_i64)
                .unwrap_or_else(|| panic!("{r:?}"))
        })
        .collect()
}

fn sorted(mut v: Vec<i64>) -> Vec<i64> {
    v.sort();
    v
}

fn warning<'a>(o: &'a Outcome, code: &str) -> Option<&'a Warning> {
    o.warnings.iter().find(|w| w.code == code)
}

// @id TEST-INT-join-001 @fr FR-133 @fr FR-134 @fr FR-136 @type INTEGRATION
#[test]
fn one_statement_joins_normalized_names_and_nests_the_match_under_its_alias() {
    let mut db = shop();
    let o = db.run(JOIN);
    assert_eq!(
        sorted(nos(&o)),
        vec![1, 2, 3],
        "no row for an order without customer"
    );
    assert_eq!(o.counts["matched"], 3, "one row per root, not per pair");
    for r in &o.rows {
        let c = r["c"].as_array().unwrap();
        assert_eq!(c.len(), 1, "{r:?}");
        let want = if r["doc"]["no"] == json!(1) {
            "Ana Souza"
        } else {
            "Bruno Lima"
        };
        assert_eq!(c[0]["doc"]["name"], json!(want));
        assert!(c[0]["id"].is_string());
    }
    assert!(o.columns.contains(&"c".to_owned()), "{:?}", o.columns);
}

// @id TEST-INT-join-002 @fr FR-134 @type INTEGRATION
#[test]
fn left_join_keeps_orphans_and_counts_limit_and_order_apply_to_roots() {
    let mut db = shop();
    let left =
        db.run("FIND IN orders AS o LEFT JOIN customers AS c ON o.DOC.customer = c.DOC.name");
    assert_eq!(sorted(nos(&left)), vec![1, 2, 3, 4, 5]);
    let orphan = left
        .rows
        .iter()
        .find(|r| r["doc"]["no"] == json!(4))
        .unwrap();
    assert_eq!(orphan["c"], json!([]));
    let page = db.run(&format!("{JOIN} ORDER BY o.DOC.total DESC SKIP 1 LIMIT 1"));
    assert_eq!((page.counts["matched"], page.counts["returned"]), (3, 1));
    assert_eq!(
        nos(&page),
        vec![1],
        "totals 300, 150, 80: the second is order 1"
    );
}

// @id TEST-INT-join-003 @fr FR-135 @type INTEGRATION
#[test]
fn where_filters_each_side_and_return_projects_each_alias() {
    let mut db = shop();
    let active = db.run(&format!("{JOIN} WHERE c.DOC.active = true"));
    assert_eq!(nos(&active), vec![1]);
    let big = db.run(&format!(
        "{JOIN} WHERE o.DOC.total > 100 AND c.D.city CONTAINS 'Rio'"
    ));
    assert_eq!(nos(&big), vec![3]);
    let p = db.run(&format!(
        "{JOIN} WHERE o.DOC.no = 1 RETURN o.DOC.no, c.DOC.city"
    ));
    assert_eq!(p.columns, vec!["DOC.no", "c"]);
    assert_eq!(p.rows[0]["c"], json!([{"DOC.city": "São Paulo"}]));
    let only_c = db.run(&format!("{JOIN} WHERE o.DOC.no = 2 RETURN c.DOC.name"));
    assert!(only_c.rows[0]["id"].is_string(), "the root keeps its ID");
    assert_eq!(only_c.rows[0]["c"], json!([{"DOC.name": "Bruno Lima"}]));
    // Without RETURN of c, c is not shown.
    let no_c = db.run(&format!("{JOIN} RETURN o.DOC.no"));
    assert!(no_c.rows.iter().all(|r| r.get("c").is_none()));
}

// @id TEST-INT-join-004 @fr FR-136 @type INTEGRATION
#[test]
fn numbers_match_their_canonical_text_but_not_padded_codes_nor_null() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION codes");
    db.run("CREATE COLLECTION items");
    db.run(
        r#"INSERT INTO codes DOC {"code": "007", "k": "pad"} NOTE 'n', DOC {"code": "10", "k": "ten"} NOTE 'n',
           DOC {"code": null, "k": "null"} NOTE 'n', DOC {"code": ["x", 3], "k": "arr"} NOTE 'n'"#,
    );
    db.run(
        r#"INSERT INTO items DOC {"ref": 7, "i": 1} NOTE 'n', DOC {"ref": 10, "i": 2} NOTE 'n',
           DOC {"ref": null, "i": 3} NOTE 'n', DOC {"i": 4} NOTE 'n', DOC {"ref": 3.0, "i": 5} NOTE 'n'"#,
    );
    let o = db.run(
        "FIND IN items AS i JOIN codes AS c ON i.DOC.ref = c.DOC.code RETURN i.DOC.i, c.DOC.k",
    );
    let got: Vec<(i64, Value)> = o
        .rows
        .iter()
        .map(|r| (r["DOC.i"].as_i64().unwrap(), r["c"][0]["DOC.k"].clone()))
        .collect();
    let mut got = got;
    got.sort_by_key(|g| g.0);
    assert_eq!(
        got,
        vec![(2, json!("ten")), (5, json!("arr"))],
        "an array element matches"
    );
}

// @id TEST-INT-join-005 @fr FR-142 @type INTEGRATION
#[test]
fn a_normalized_match_warns_once_with_an_example_and_an_identical_one_does_not() {
    let mut db = shop();
    let o = db.run(JOIN);
    let w = warning(&o, "4QL-JOIN-NORMALIZED").expect("warning");
    let arg = |k: &str| {
        w.args
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(arg("count"), "2", "'ana souza' and 'Bruno  Lima'");
    assert_eq!(
        (arg("outer"), arg("inner")),
        ("o.customer".to_owned(), "c.name".to_owned())
    );
    assert!(arg("example").contains('×'), "{}", arg("example"));
    let exact = db.run(&format!("{JOIN} WHERE o.DOC.no = 2"));
    assert!(
        warning(&exact, "4QL-JOIN-NORMALIZED").is_none(),
        "{:?}",
        exact.warnings
    );
}

// @id TEST-INT-join-006 @fr FR-142 @type INTEGRATION
#[test]
fn a_warning_never_shows_a_credential_like_value() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION a");
    db.run("CREATE COLLECTION b");
    db.run(r#"INSERT INTO a DOC {"api_token": "Zeta Key One"} NOTE 'n'"#);
    db.run(r#"INSERT INTO b DOC {"api_token": "zeta key one"} NOTE 'n'"#);
    let o = db.run("FIND IN a JOIN b AS y ON a.DOC.api_token = y.DOC.api_token");
    let w = warning(&o, "4QL-JOIN-NORMALIZED").expect("warning");
    let text = format!("{:?}", w.args);
    assert!(!text.to_lowercase().contains("zeta"), "{text}");
}

// @id TEST-INT-join-007 @fr FR-133 @fr FR-134 @type INTEGRATION
#[test]
fn a_chained_inner_join_drops_roots_whose_chain_breaks() {
    let mut db = shop();
    let o = db.run(&format!(
        "{JOIN} JOIN cities AS t ON c.DOC.city = t.DOC.name"
    ));
    assert_eq!(nos(&o), vec![1], "only Ana's city exists");
    assert_eq!(o.rows[0]["t"][0]["doc"]["uf"], json!("SP"));
    let left = db.run(&format!(
        "{JOIN} LEFT JOIN cities AS t ON c.DOC.city = t.DOC.name"
    ));
    assert_eq!(sorted(nos(&left)), vec![1, 2, 3]);
}

// @id TEST-INT-join-008 @fr FR-137 @type INTEGRATION
#[test]
fn fuzzy_and_near_match_only_when_asked_and_report_a_score() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION products");
    db.run("CREATE COLLECTION sales");
    db.run(
        r#"INSERT INTO products DOC {"name": "Notebook Dell Inspiron"} NOTE 'n',
           DOC {"name": "Cadeira Gamer"} NOTE 'n'"#,
    );
    db.run(r#"INSERT INTO sales DOC {"product": "notebok dell inspiron"} NOTE 'n'"#);
    let base = "FIND IN sales AS s JOIN products AS p ON s.DOC.product = p.DOC.name";
    assert_eq!(
        db.run(base).rows.len(),
        0,
        "a typo never matches without USING"
    );
    let f = db.run(&format!("{base} USING FUZZY RETURN p.DOC.name, p.SCORE"));
    assert_eq!(f.rows.len(), 1);
    let m = &f.rows[0]["p"];
    assert_eq!(m.as_array().unwrap().len(), 1, "{m}");
    assert_eq!(m[0]["DOC.name"], json!("Notebook Dell Inspiron"));
    let score = m[0]["SCORE"].as_f64().unwrap();
    assert!((0.6..1.0).contains(&score), "{score}");
    let strict = db.run(&format!("{base} USING FUZZY MIN SCORE 0.99"));
    assert_eq!(strict.rows.len(), 0);
    // NEAR compares meaning: a typo is FUZZY's job, the same words in another form are NEAR's.
    db.run(r#"INSERT INTO sales DOC {"product": "INSPIRON notebook, Dell"} NOTE 'n'"#);
    let near = db.run(&format!(
        "{base} USING NEAR RETURN s.DOC.product, p.DOC.name, p.SCORE"
    ));
    let hit = near
        .rows
        .iter()
        .find(|r| r["DOC.product"] == json!("INSPIRON notebook, Dell"))
        .unwrap_or_else(|| panic!("{:?}", near.rows));
    let names: Vec<&Value> = hit["p"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["DOC.name"])
        .collect();
    assert_eq!(
        names,
        vec![&json!("Notebook Dell Inspiron")],
        "never the unrelated chair"
    );
    assert!(hit["p"][0]["SCORE"].as_f64().unwrap() >= 0.75);
}

// @id TEST-INT-join-009 @fr FR-138 @type INTEGRATION
#[test]
fn update_with_join_is_a_dry_run_without_expect_and_changes_only_matching_roots() {
    let mut db = shop();
    let q = "UPDATE orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name \
             WHERE c.DOC.active = false SET DOC.blocked = true";
    let dry = db.run(q);
    assert_eq!(dry.extra["dry_run"]["orders"], json!(2), "{:?}", dry.extra);
    assert_eq!(
        db.run("FIND IN orders WHERE DOC.blocked EXISTS").rows.len(),
        0
    );
    assert_eq!(db.code(&format!("{q} EXPECT 3")), "4QL-EXPECT-MISMATCH");
    assert_eq!(
        db.run("FIND IN orders WHERE DOC.blocked EXISTS").rows.len(),
        0
    );
    db.run(&format!("{q} EXPECT 2"));
    let blocked = db.run("FIND IN orders WHERE DOC.blocked = true");
    assert_eq!(sorted(nos(&blocked)), vec![2, 3]);
    assert_eq!(
        db.run("FIND IN customers WHERE DOC.blocked EXISTS")
            .rows
            .len(),
        0,
        "only the root"
    );
}

// @id TEST-INT-join-010 @fr FR-138 @fr FR-137 @type INTEGRATION
#[test]
fn delete_with_join_needs_expect_and_refuses_approximate_matches() {
    let mut db = shop();
    let q = "DELETE FROM orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name \
             WHERE c.DOC.city = 'Rio'";
    assert_eq!(db.run(q).extra["dry_run"]["orders"], json!(2));
    assert_eq!(db.run("FIND IN orders").rows.len(), 5);
    assert_eq!(
        db.code(&format!("{q} USING FUZZY")),
        "4QL-SYNTAX-001",
        "USING belongs to the JOIN"
    );
    let fuzzy = "DELETE FROM orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name \
                 USING FUZZY WHERE c.DOC.city = 'Rio' EXPECT 2";
    assert_eq!(db.code(fuzzy), "4QL-JOIN-APPROX-WRITE");
    db.run(&format!("{q} EXPECT 2"));
    assert_eq!(sorted(nos(&db.run("FIND IN orders"))), vec![1, 4, 5]);
    assert_eq!(
        db.run("FIND IN customers").rows.len(),
        3,
        "only the root is deleted"
    );
}

// @id TEST-INT-join-011 @fr FR-133 @fr FR-139 @type INTEGRATION
#[test]
fn a_join_reports_its_plan_and_its_errors() {
    let mut db = shop();
    let plan = db.run(&format!("EXPLAIN {JOIN} WHERE c.DOC.active = true"));
    let steps = plan.plan.unwrap()["steps"].clone();
    let join = steps
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == json!("join"))
        .unwrap()
        .clone();
    assert_eq!(
        (
            join["alias"].clone(),
            join["on"].clone(),
            join["mode"].clone()
        ),
        (json!("c"), json!("explicit"), json!("normalized"))
    );
    let debug = db.run(&format!("{JOIN} VERBOSITY debug"));
    assert!(
        debug.plan.unwrap()["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["step"] == json!("join"))
    );
    assert_eq!(
        db.code("FIND IN orders AS o JOIN customers AS c"),
        "4QL-JOIN-ON-REQUIRED"
    );
    assert_eq!(
        db.code("FIND IN orders AS o JOIN nowhere AS c ON o.DOC.x = c.DOC.y"),
        "4QL-COLL-NOT-FOUND"
    );
    // Why: FR-139 is implemented; the proof covers the roots and their matches.
    assert_eq!(
        db.run(&format!("PROVE {JOIN}")).counts["proved"],
        5,
        "3 orders and 2 customers"
    );
}

// @id TEST-INT-join-012 @fr FR-136 @type INTEGRATION
#[test]
fn an_index_on_the_joined_field_changes_nothing_in_the_result() {
    let mut db = shop();
    let before = sorted(nos(&db.run(JOIN)));
    db.run("CREATE INDEX ON customers (name)");
    db.run("CREATE INDEX ON orders (customer)");
    assert_eq!(sorted(nos(&db.run(JOIN))), before);
}

fn index_step(o: &Outcome) -> Value {
    o.plan.as_ref().unwrap()["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == json!("join"))
        .unwrap()["index"]
        .clone()
}

// @id TEST-INT-join-013 @fr FR-133 @fr FR-136 @type INTEGRATION
#[test]
fn a_repeated_join_reuses_its_index_and_every_write_invalidates_it() {
    let mut db = shop();
    let q = format!("{JOIN} VERBOSITY debug");
    assert_eq!(index_step(&db.run(&q)), json!("built"));
    assert_eq!(index_step(&db.run(&q)), json!("cached"));
    // A filter on the joined side is read on the matches only, from the same index.
    let side = db.run(&format!(
        "{JOIN} WHERE c.DOC.active = false VERBOSITY debug"
    ));
    assert_eq!(
        (index_step(&side), sorted(nos(&side))),
        (json!("cached"), vec![2, 3])
    );
    db.run(r#"UPDATE customers WHERE DOC.name = 'Bruno Lima' SET DOC.name = "Bruno Costa""#);
    let after = db.run(&q);
    assert_eq!(index_step(&after), json!("built"), "an update invalidates");
    assert_eq!(nos(&after), vec![1]);
    db.run(r#"INSERT INTO customers DOC {"name": "nobody"} NOTE 'n'"#);
    assert_eq!(sorted(nos(&db.run(&q))), vec![1, 4], "an insert is seen");
    db.run("DELETE FROM customers WHERE DOC.name = 'Ana Souza'");
    assert_eq!(nos(&db.run(&q)), vec![4], "a delete is seen");
}

/// Masks as an edition sees them: `orders.customer` REFERENCES `customers.name`; keys are the raw
/// JSON value. `twice`: a second relation between the same collections.
#[derive(Debug)]
struct Masks {
    twice: bool,
}

impl JoinSchema for Masks {
    fn declared(&self, collection: &str, path: &str) -> bool {
        matches!(
            (collection, path),
            ("orders", "customer") | ("customers", "name" | "city")
        )
    }
    fn key(
        &self,
        _: &str,
        paths: &[String],
        doc: &serde_json::Map<String, Value>,
    ) -> Option<String> {
        paths
            .iter()
            .map(|p| doc.get(p).map(Value::to_string))
            .collect::<Option<Vec<_>>>()
            .map(|v| v.join("|"))
    }
    fn references(&self, outer: &str, inner: &str) -> Vec<Vec<(String, String)>> {
        let mut out = Vec::new();
        if (outer, inner) == ("orders", "customers") {
            out.push(vec![("customer".to_owned(), "name".to_owned())]);
            if self.twice {
                out.push(vec![("city".to_owned(), "city".to_owned())]);
            }
        }
        out
    }
}

impl WriteGuard for Masks {
    fn check(&self, _: &ExtTx<'_>, _: &[Change]) -> Result<(), DbError> {
        Ok(())
    }
    fn drop_collection(&self, _: &ExtTx<'_>, _: &str) -> Result<(), DbError> {
        Ok(())
    }
    fn join_schema(&self, _: &ExtView<'_>) -> Result<Option<Box<dyn JoinSchema>>, DbError> {
        Ok(Some(Box::new(Masks { twice: self.twice })))
    }
}

fn masked(twice: bool) -> TestDb {
    let guard: Arc<dyn WriteGuard> = Arc::new(Masks { twice });
    shop_in(TestDb::with_config(EngineConfig {
        workers: 2,
        guard: Some(guard),
        ..EngineConfig::default()
    }))
}

// @id TEST-INT-join-014 @fr FR-140 @fr FR-142 @type INTEGRATION
#[test]
fn declared_fields_match_strictly_and_say_what_normalization_would_have_matched() {
    let mut db = masked(false);
    let o = db.run(JOIN);
    assert_eq!(nos(&o), vec![2], "only the identical 'Bruno Lima'");
    assert!(warning(&o, "4QL-JOIN-NORMALIZED").is_none());
    let w = warning(&o, "4QL-JOIN-STRICT-MISS").expect("strict miss");
    let arg = |k: &str| {
        w.args
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(
        (arg("count"), arg("checked"), arg("total")),
        ("2".into(), "3".into(), "3".into())
    );
    // An undeclared field keeps the normalized match, masks or not.
    let free = db.run("FIND IN orders AS o JOIN customers AS c ON o.DOC.total = c.DOC.total");
    assert!(warning(&free, "4QL-JOIN-STRICT-MISS").is_none());
    let fuzzy = db.run(&format!("{JOIN} USING FUZZY"));
    assert!(warning(&fuzzy, "4QL-JOIN-STRICT").is_some());
    assert_eq!(nos(&fuzzy), vec![2], "FUZZY is ignored on declared fields");
}

// @id TEST-INT-join-015 @fr FR-140 @type INTEGRATION
#[test]
fn without_on_the_masks_give_the_relation_or_say_it_is_ambiguous() {
    let mut db = masked(false);
    let o = db.run("FIND IN orders AS o JOIN customers AS c VERBOSITY debug");
    assert_eq!(nos(&o), vec![2]);
    let step = o.plan.unwrap()["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == json!("join"))
        .unwrap()
        .clone();
    assert_eq!(
        (step["on"].clone(), step["mode"].clone()),
        (json!("masks"), json!("strict"))
    );
    assert_eq!(
        db.code("FIND IN customers AS c JOIN cities AS t"),
        "4QL-JOIN-ON-REQUIRED"
    );
    let mut two = masked(true);
    let e = two
        .try_run("FIND IN orders AS o JOIN customers AS c")
        .unwrap_err();
    assert_eq!(e.code, "4QL-JOIN-AMBIGUOUS");
    assert!(
        format!("{:?}", e.args).contains("o.DOC.customer = c.DOC.name"),
        "{:?}",
        e.args
    );
}
