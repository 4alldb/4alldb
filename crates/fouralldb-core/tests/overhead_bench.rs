// SPDX-License-Identifier: AGPL-3.0-only
//! NFR-12: what evidence and the derived queue add to an insert. Run by hand, in release, with
//! `TMPDIR` on a RAM disk so that the disk sync does not hide the CPU cost:
//! `TMPDIR=/dev/shm cargo test --release -p fouralldb-core --test overhead_bench -- --ignored --nocapture`
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

mod common;
use common::*;
use fouralldb_core::engine::{DeriveMode, EngineConfig, EvidenceMode};
use serde_json::json;
use std::time::Instant;

fn run(evidence: EvidenceMode, derive: DeriveMode, n: usize) -> f64 {
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        evidence,
        derive,
        ..EngineConfig::default()
    });
    db.run("CREATE COLLECTION b");
    let note = "palavra ".repeat(120);
    let t = Instant::now();
    for i in 0..n {
        db.run_with(
            "INSERT INTO b DOC $d NOTE $n GRAPH 'SET self:B'",
            json!({"d": {"title": format!("t{i}"), "tags": ["a", "b"], "body": "x".repeat(600)}, "n": note}),
            None,
        );
    }
    t.elapsed().as_secs_f64() * 1e6 / n as f64
}

// @id TEST-PERF-over-001 @type PERF
// Measures NFR-12 and NFR-02; it asserts nothing, so it claims neither as met.
#[test]
#[ignore = "benchmark: run by hand in release"]
fn insert_cost_with_evidence_and_derivation() {
    let n = 4000;
    let (mut base, mut full) = (f64::MAX, f64::MAX);
    for _ in 0..3 {
        base = base.min(run(EvidenceMode::Off, DeriveMode::Off, n));
        full = full.min(run(EvidenceMode::Enforce, DeriveMode::Suggest, n));
    }
    let ev = run(EvidenceMode::Enforce, DeriveMode::Off, n);
    println!(
        "us/insert: off={base:.1} evidence={ev:.1} evidence+derive={full:.1} overhead={:.1}% inserts/s={:.0}",
        (full / base - 1.0) * 100.0,
        1e6 / full
    );
}
