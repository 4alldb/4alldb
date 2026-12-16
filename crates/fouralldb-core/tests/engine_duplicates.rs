// SPDX-License-Identifier: AGPL-3.0-only
//! Near-duplicate binaries found from their chunk hashes (ADR-0043, FR-109).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::blob::ChunkParams;
use fouralldb_core::engine::EngineConfig;
use serde_json::json;

/// Pseudo-random bytes, so content-defined chunking finds many cut points.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn put(db: &mut TestDb, name: &str, bytes: Vec<u8>) {
    let mut io = MemIo::default();
    io.files.insert(name.to_owned(), bytes);
    db.run_with(
        &format!("INSERT INTO files DOC $d NOTE 'x' BINARY STREAM '{name}'"),
        json!({"d": {"title": name}}),
        Some(&mut io),
    );
}

// @id TEST-INT-dup-001 @fr FR-109 @type INT
#[test]
fn two_binaries_sharing_most_of_their_chunks_are_reported_and_unrelated_ones_are_not() {
    // Small chunks, so a small file has many; with the default 4 MiB only large files can match.
    let mut db = TestDb::with_config(EngineConfig {
        chunk_params: ChunkParams {
            min: 4 << 10,
            avg: 16 << 10,
            max: 64 << 10,
        },
        ..EngineConfig::default()
    });
    db.run("CREATE COLLECTION files");
    let base = noise(1, 1 << 20);
    let mut edited = base.clone();
    edited.extend(noise(2, 64 << 10));
    put(&mut db, "report.bin", base.clone());
    put(&mut db, "report-v2.bin", edited);
    put(&mut db, "other.bin", noise(3, 1 << 20));
    // The very same bytes are one stored binary, not a pair.
    put(&mut db, "copy.bin", base);
    let rows = db.run("DISCOVER ON files KIND duplicate").rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let subject = rows[0]["subject"].as_str().unwrap();
    assert!(
        subject.contains("report") && !subject.contains("other"),
        "{subject}"
    );
    assert!(rows[0]["score"].as_f64().unwrap() >= 0.5);
}
