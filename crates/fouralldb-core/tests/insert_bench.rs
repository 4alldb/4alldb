// SPDX-License-Identifier: AGPL-3.0-only
//! NFR-02: cost per insert, by shape and by size of the collection. Run by hand:
//! `TMPDIR=/dev/shm cargo test --release -p fouralldb-core --test insert_bench -- --ignored --nocapture`
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

mod common;
use common::*;
use serde_json::json;
use std::time::Instant;

// @id TEST-PERF-ins-001 @fr NFR-02 @type PERF
// Prints numbers; it asserts nothing.
#[test]
#[ignore = "benchmark: run by hand in release"]
fn insert_cost_by_shape_and_size() {
    let note = "palavra ".repeat(120);
    let n: usize = std::env::var("N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8000);
    for (name, graph) in [
        ("user graph", " GRAPH 'SET self:B'"),
        ("generated graph", ""),
    ] {
        let mut db = TestDb::new();
        db.run("CREATE COLLECTION b");
        let q = format!("INSERT INTO b DOC $d NOTE $n{graph}");
        let mut t = Instant::now();
        for i in 0..n {
            db.run_with(
                &q,
                json!({"d": {"title": format!("t{i}"), "author": "Ana", "tags": ["a", "b"], "body": "x".repeat(600)}, "n": format!("{i} {note}")}),
                None,
            );
            if (i + 1) % (n / 4) == 0 {
                println!(
                    "{name}: up to {} records: {:.0} us/insert",
                    i + 1,
                    t.elapsed().as_secs_f64() * 1e6 / (n / 4) as f64
                );
                t = Instant::now();
            }
        }
    }

    // One statement with many records: one transaction, one disk sync.
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION b");
    let q = format!("INSERT INTO b {}", vec!["DOC $d NOTE $n"; 100].join(", "));
    let t = Instant::now();
    for i in 0..(n / 100).max(1) {
        db.run_with(
            &q,
            json!({"d": {"title": format!("t{i}"), "author": "Ana", "body": "x".repeat(600)}, "n": format!("{i} {note}")}),
            None,
        );
    }
    let rows = (n / 100).max(1) * 100;
    println!(
        "batch of 100: {:.0} us/record",
        t.elapsed().as_secs_f64() * 1e6 / rows as f64
    );
}
