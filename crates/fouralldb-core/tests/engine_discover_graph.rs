// SPDX-License-Identifier: AGPL-3.0-only
//! Patterns in the shape of the graph on planted groups (ADR-0043, FR-109).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde_json::{Value, json};

/// Three groups of 24 records, each drawing 3 tags from its own pool of 6, plus one record that
/// holds tags of the first two groups.
fn network(db: &mut TestDb, per_group: usize) {
    db.run("CREATE COLLECTION net");
    let mut x = 7u64;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for g in 0..3 {
        for i in 0..per_group {
            let mut tags: Vec<String> = Vec::new();
            while tags.len() < 3 {
                let t = format!("g{g}tag{}", next(6));
                if !tags.contains(&t) {
                    tags.push(t);
                }
            }
            db.run_with(
                "INSERT INTO net DOC $d NOTE 'n'",
                json!({"d": {"title": format!("g{g}-{i}"), "tags": tags}}),
                None,
            );
        }
    }
    db.run_with(
        "INSERT INTO net DOC $d NOTE 'n'",
        json!({"d": {"title": "Ponte", "tags": ["g0tag0","g0tag1","g0tag2","g1tag0","g1tag1","g1tag2"]}}),
        None,
    );
}

fn of(db: &mut TestDb, kind: &str) -> Vec<Value> {
    db.run(&format!("DISCOVER ON net KIND {kind}"))
        .rows
        .into_iter()
        .map(Value::Object)
        .collect()
}

/// The groups whose tags a subject names (`g1tag0+g1tag4` -> `g1`).
fn groups_in(s: &str) -> Vec<&str> {
    let mut g: Vec<&str> = s.split('+').filter_map(|p| p.get(..2)).collect();
    g.sort_unstable();
    g.dedup();
    g
}

// @id TEST-INT-disc-030 @fr FR-109 @type INTEGRATION
#[test]
fn the_planted_groups_are_found_and_named_by_their_own_tags() {
    let mut db = TestDb::new();
    network(&mut db, 24);
    let c = of(&mut db, "community");
    let pure: Vec<&Value> = c
        .iter()
        .filter(|r| {
            groups_in(r["subject"].as_str().unwrap()).len() == 1
                && r["support"].as_u64().unwrap() >= 18
        })
        .collect();
    let mut found: Vec<&str> = pure
        .iter()
        .map(|r| groups_in(r["subject"].as_str().unwrap())[0])
        .collect();
    found.sort_unstable();
    found.dedup();
    assert_eq!(found, ["g0", "g1", "g2"], "{c:#?}");
}

// @id TEST-INT-disc-031 @fr FR-109 @type INTEGRATION
#[test]
fn the_record_that_joins_two_groups_is_a_hotspot() {
    let mut db = TestDb::new();
    network(&mut db, 24);
    let h = of(&mut db, "hotspot");
    assert!(h.iter().any(|r| r["subject"] == json!("Ponte")), "{h:#?}");
}

// @id TEST-INT-disc-032 @fr FR-109 @type INTEGRATION
#[test]
fn latent_links_stay_inside_a_group_and_the_report_is_repeatable() {
    let mut db = TestDb::new();
    network(&mut db, 24);
    let l = of(&mut db, "link");
    assert!(!l.is_empty());
    for r in &l {
        let s = r["subject"].as_str().unwrap();
        let (a, b) = s.split_once(" <-> ").unwrap();
        let same = a.split('-').next() == b.split('-').next() || a == "Ponte" || b == "Ponte";
        assert!(same, "two records of different groups look related: {s}");
    }
    assert_eq!(l, of(&mut db, "link"));
}

// @id TEST-INT-disc-033 @fr FR-108 @type INTEGRATION
#[test]
fn a_small_collection_reports_no_shape() {
    let mut db = TestDb::new();
    network(&mut db, 4);
    for k in ["community", "hotspot", "link"] {
        assert!(of(&mut db, k).is_empty(), "{k}");
    }
}

// @id TEST-INT-disc-034 @fr FR-109 @type INTEGRATION
#[test]
fn the_record_holding_two_groups_together_is_reported_as_a_bridge() {
    let mut db = TestDb::new();
    network(&mut db, 24);
    let b = of(&mut db, "bridge");
    assert!(
        b.iter()
            .any(|r| r["subject"] == json!("Ponte") && r["support"].as_u64().unwrap() >= 2),
        "{b:#?}"
    );
}
