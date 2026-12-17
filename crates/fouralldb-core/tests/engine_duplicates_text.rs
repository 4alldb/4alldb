// SPDX-License-Identifier: AGPL-3.0-only
//! Near-duplicate text and exact duplicate pages (FR-124, ADR-0046).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde_json::json;

fn insert(db: &mut TestDb, name: &str, note: &str) {
    db.run_with(
        "INSERT INTO docs DOC $d NOTE $n",
        json!({"d": {"source": {"name": name}, "ingest": {"text_hash": format!("hash-{name}")}}, "n": note}),
        None,
    );
}

fn words(seed: u64, n: usize) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678_9ABC_DEF0;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push(format!("w{:04}", x % 5000));
    }
    out.join(" ")
}

// @id TEST-INT-dup-text-001 @fr FR-124 @type INTEGRATION
#[test]
fn near_duplicate_notes_are_reported_and_unrelated_ones_are_not() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION docs");
    let base = words(1, 120);
    let mut edited: Vec<&str> = base.split_whitespace().collect();
    edited[20] = "changed";
    edited[70] = "another";
    let edited = edited.join(" ");
    let other = words(9, 120);
    insert(&mut db, "book-a.md", &base);
    insert(&mut db, "book-a.pdf", &edited);
    insert(&mut db, "other.md", &other);
    let rows = db.run("DISCOVER ON docs KIND duplicate_text").rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["kind"], json!("duplicate_text"));
    assert_eq!(row["method"], json!("minhash-text-v1"));
    let subject = row["subject"].as_str().unwrap();
    assert!(
        subject.contains("book-a.md") && subject.contains("book-a.pdf"),
        "{subject}"
    );
    assert!(!subject.contains("other.md"), "{subject}");
    assert!(row["score"].as_f64().unwrap() >= 0.5, "{row:?}");
}

// @id TEST-INT-dup-text-002 @fr FR-124 @type INTEGRATION
#[test]
fn exact_duplicate_pages_are_grouped_by_text_hash() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION docs");
    let note = "the same page text with enough words to be meaningful for a citation";
    for (name, hash) in [("a.pdf", "same"), ("b.md", "same"), ("c.pdf", "other")] {
        db.run_with(
            "INSERT INTO docs DOC $d NOTE $n",
            json!({"d": {"source": {"name": name}, "ingest": {"text_hash": hash}}, "n": note}),
            None,
        );
    }
    let rows = db.run("DISCOVER ON docs KIND duplicate_page").rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["kind"], json!("duplicate_page"));
    assert_eq!(row["method"], json!("exact-text-v1"));
    assert_eq!(row["score"], json!(1.0));
    let subject = row["subject"].as_str().unwrap();
    assert!(
        subject.contains("a.pdf") && subject.contains("b.md"),
        "{subject}"
    );
    assert!(!subject.contains("c.pdf"), "{subject}");
}
