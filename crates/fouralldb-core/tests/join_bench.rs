// SPDX-License-Identifier: AGPL-3.0-only
//! FR-133 / ADR-0050: latency of a normalized hash JOIN. Run by hand:
//! `TMPDIR=/dev/shm cargo test --release -p fouralldb-core --test join_bench -- --ignored --nocapture`
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

mod common;
use common::*;
use serde_json::{Value, json};
use std::time::Instant;

fn env(k: &str, d: usize) -> usize {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}

fn load(db: &mut TestDb, coll: &str, n: usize, doc: impl Fn(usize) -> Value) {
    let batch = 500;
    let q = format!(
        "INSERT INTO {coll} {}",
        (0..batch)
            .map(|i| format!("DOC $d{i} NOTE 'n' GRAPH 'SET self:X' NO AUTO"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for start in (0..n).step_by(batch) {
        let mut p = serde_json::Map::new();
        for i in 0..batch {
            p.insert(format!("d{i}"), doc((start + i) % n));
        }
        db.run_with(&q, Value::Object(p), None);
    }
}

// @id TEST-PERF-join-001 @fr FR-133 @type PERF
// Prints numbers; it asserts nothing.
#[test]
#[ignore = "benchmark: run by hand in release"]
fn join_latency_roots_by_joined() {
    let (roots, joined, runs) = (
        env("ROOTS", 10_000),
        env("JOINED", 100_000),
        env("RUNS", 20),
    );
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION customers");
    db.run("CREATE COLLECTION orders");
    let t = Instant::now();
    load(
        &mut db,
        "customers",
        joined,
        |i| json!({"name": format!("Cliente Número {i}"), "city": if i % 2 == 0 { "São Paulo" } else { "Rio" }}),
    );
    load(
        &mut db,
        "orders",
        roots,
        |i| json!({"no": i, "customer": format!("cliente numero {}", i * 7 % joined)}),
    );
    println!(
        "load {roots} + {joined}: {:.1} s",
        t.elapsed().as_secs_f64()
    );
    for (name, q) in [
        (
            "all roots, LIMIT 100",
            "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name LIMIT 100",
        ),
        (
            "joined side filtered",
            "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name WHERE c.DOC.city = 'Rio' LIMIT 100",
        ),
        (
            "root filtered",
            "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name WHERE o.DOC.no < 100",
        ),
        (
            "scan of the joined side, no JOIN",
            "FIND IN customers WHERE DOC.city = 'nowhere'",
        ),
    ] {
        let mut ms: Vec<f64> = (0..runs)
            .map(|_| {
                let t = Instant::now();
                db.run(q);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        let p = |q: f64| ms[((ms.len() as f64 * q).ceil() as usize).clamp(1, ms.len()) - 1];
        println!("{name}: p50 {:.0} ms, p95 {:.0} ms", p(0.5), p(0.95));
    }
}
