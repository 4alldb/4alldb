// SPDX-License-Identifier: AGPL-3.0-only
//! Remaining ENG-level checks of the battery.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde_json::json;

fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

// @id TEST-INT-blob-027 @fr FR-28 @surface UC-04-VARIANT-1A @type INTEGRATION
#[test]
fn a_binary_uses_the_statement_level_then_the_collection_default() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION hi COMPRESSION high");
    db.run("CREATE COLLECTION plain");
    let mut io = MemIo::default();
    io.files
        .insert("t.txt".into(), b"same text again and again ".repeat(4000));
    let a = db.run_with(
        "INSERT INTO hi DOC {} NOTE 'a' GRAPH 'SET self:B' BINARY STREAM 't.txt'",
        json!({}),
        Some(&mut io),
    );
    let b = db.run_with(
        "INSERT INTO plain DOC {} NOTE 'b' GRAPH 'SET self:B' BINARY STREAM 't.txt'",
        json!({}),
        Some(&mut io),
    );
    let c = db.run_with(
        "INSERT INTO hi DOC {} NOTE 'c' GRAPH 'SET self:B' BINARY STREAM 't.txt' COMPRESSION none",
        json!({}),
        Some(&mut io),
    );
    let level = |db: &mut TestDb, coll: &str, id: &str| {
        db.run(&format!(
            "GET FROM {coll} ID '{id}' RETURN BINARY.compression"
        ))
        .rows[0]["BINARY.compression"]
            .clone()
    };
    assert_eq!(level(&mut db, "hi", &a.ids[0]), json!("high"));
    assert_eq!(level(&mut db, "plain", &b.ids[0]), json!("balanced"));
    assert_eq!(level(&mut db, "hi", &c.ids[0]), json!("none"));
}

// @id TEST-INT-blob-091 @fr FR-39 @fr FR-03 @type INTEGRATION
#[test]
fn metadata_extraction_is_part_of_the_same_atomic_insert() {
    let mut db = TestDb::new();
    db.books();
    db.run("CREATE UNIQUE INDEX ON books (isbn)");
    db.run("INSERT INTO books DOC {\"isbn\": \"1\"} NOTE 'first' GRAPH 'SET self:B'");
    let before = footprint(&mut db);
    let mut io = MemIo::default();
    io.files.insert("cover.bin".into(), noise(200_000, 4));
    let e = db.try_run_with("INSERT INTO books DOC {\"isbn\": \"1\"} NOTE 'dup' GRAPH 'SET self:B' BINARY STREAM 'cover.bin'", json!({}), Some(&mut io)).unwrap_err();
    assert_eq!(e.code, "4QL-INDEX-UNIQUE");
    assert_eq!(
        footprint(&mut db),
        before,
        "no _binary, no auto vectors, no Binary node, no chunk refs"
    );
    assert_eq!(
        db.run("CYPHER 'MATCH (b:Binary) RETURN count(b) AS n'")
            .rows[0]["n"],
        json!(0)
    );
}

// @id TEST-INT-backup-098 @fr OR-04 @type INTEGRATION
#[test]
fn a_backup_taken_during_inserts_is_a_consistent_snapshot() {
    let mut db = TestDb::new();
    db.books();
    let target = db.dir.path().join("bk");
    std::thread::scope(|s| {
        let engine = &db.engine;
        let writer = s.spawn(move || {
            let mut sess = fouralldb_core::engine::Session::admin();
            for i in 0..60 {
                let st = fouralldb_core::fql::parse(&format!("INSERT INTO books DOC {{\"i\": {i}}} NOTE 'n {i}' GRAPH 'CREATE (self)-[:HAS]->(:Part {{i: {i}}})'")).unwrap();
                engine.execute(&st, &mut sess, &Default::default(), None).unwrap();
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        let st = fouralldb_core::fql::parse(&format!("BACKUP TO '{}'", target.display())).unwrap();
        engine
            .execute(
                &st,
                &mut fouralldb_core::engine::Session::admin(),
                &Default::default(),
                None,
            )
            .unwrap();
        writer.join().unwrap();
    });
    let restored = tempfile::tempdir().unwrap();
    fouralldb_core::engine::restore(
        &target,
        &restored.path().join("d"),
        fouralldb_core::engine::Overwrite::No,
    )
    .unwrap();
    let engine = fouralldb_core::engine::Engine::open(
        &restored.path().join("d"),
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap();
    let mut r = TestDb {
        dir: restored,
        engine,
        session: fouralldb_core::engine::Session::admin(),
    };
    let n = r.stat("records");
    assert!(n <= 60);
    assert_eq!(r.stat("vectors"), n, "every record has its vector");
    assert_eq!(
        r.stat("nodes"),
        2 * n,
        "every record has its anchor and part"
    );
    assert_eq!(r.stat("relationships"), n);
}

// @id TEST-PERF-dedupe-017 @fr NFR-04 @fr FR-27 @type PERF
#[test]
fn ten_versions_of_a_file_with_small_changes_cost_little_more_than_one() {
    let mut db = TestDb::with_config(fouralldb_core::engine::EngineConfig {
        workers: 2,
        chunk_params: fouralldb_core::blob::ChunkParams {
            min: 16 << 10,
            avg: 64 << 10,
            max: 256 << 10,
        },
        ..Default::default()
    });
    db.books();
    let base = noise(8 << 20, 77);
    let mut io = MemIo::default();
    for v in 0..10u8 {
        let mut f = base.clone();
        let at = (v as usize) * 700_000;
        f[at..at + 80_000].fill(v);
        io.files.insert(format!("v{v}.bin"), f);
        db.run_with(&format!("INSERT INTO books DOC {{}} NOTE 'version {v}' GRAPH 'SET self:B' BINARY STREAM 'v{v}.bin' COMPRESSION none"), json!({}), Some(&mut io));
    }
    let stored = db.stat("bytes_stored");
    let logical = db.stat("bytes_logical");
    assert_eq!(logical, 10 * base.len() as u64);
    assert!(
        stored < 2 * base.len() as u64,
        "stored {stored} for 10 versions of {}",
        base.len()
    );
}

// @id TEST-SEC-auth-002 @fr FR-58 @fr NFR-10 @type SEC
#[test]
fn passwords_are_stored_only_as_argon2_hashes() {
    let mut db = TestDb::new();
    db.engine
        .bootstrap_admin("root", "very-secret-pass-123")
        .unwrap();
    db.run_with(
        "ALTER USER root SET PASSWORD $p",
        json!({"p": "another-secret-456"}),
        None,
    );
    let t = db.run("CREATE TOKEN FOR root");
    let token = t.rows[0]["token"].as_str().unwrap().to_owned();
    // Por quê: dropping the whole TestDb also deleted its temporary directory; close only the engine.
    let TestDb { dir, engine, .. } = db;
    drop(engine);
    let raw = std::fs::read(dir.path().join("db.redb")).unwrap();
    let text = String::from_utf8_lossy(&raw);
    for secret in ["very-secret-pass-123", "another-secret-456", &token[13..]] {
        assert!(!text.contains(secret), "secret stored in clear");
    }
    assert!(text.contains("$argon2id$"));
}

// @id TEST-SEC-bomb-010 @fr FR-38 @type SEC
#[test]
fn archive_bombs_and_absurd_image_headers_stay_within_limits() {
    let mut db = TestDb::with_config(fouralldb_core::engine::EngineConfig {
        workers: 2,
        extract_max_entries: 100,
        ..Default::default()
    });
    db.books();
    // A ZIP with 50 000 entries and a PNG header claiming 2^31 x 2^31 pixels.
    let zip = {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 0..50_000 {
            w.start_file(format!("{i}"), opts).unwrap();
            w.write_all(b"").unwrap();
        }
        w.finish().unwrap().into_inner()
    };
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&0x7fff_ffffu32.to_be_bytes());
    png.extend_from_slice(&0x7fff_ffffu32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    let mut io = MemIo::default();
    io.files.insert("bomb.zip".into(), zip);
    io.files.insert("huge.png".into(), png);
    let started = std::time::Instant::now();
    let z = db.run_with(
        "INSERT INTO books DOC {} NOTE 'z' GRAPH 'SET self:B' BINARY STREAM 'bomb.zip'",
        json!({}),
        Some(&mut io),
    );
    let p = db.run_with(
        "INSERT INTO books DOC {} NOTE 'p' GRAPH 'SET self:B' BINARY STREAM 'huge.png'",
        json!({}),
        Some(&mut io),
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let zb = db
        .run(&format!("GET FROM books ID '{}' RETURN BINARY", z.ids[0]))
        .rows[0]["BINARY"]
        .clone();
    assert_eq!(zb["entries"].as_array().unwrap().len(), 100);
    assert_eq!(zb["entry_count"], json!(50_000));
    assert_eq!(zb["warnings"][0]["code"], json!("BIN-EXTRACT-TRUNCATED"));
    let pb = db
        .run(&format!("GET FROM books ID '{}' RETURN BINARY", p.ids[0]))
        .rows[0]["BINARY"]
        .clone();
    assert_eq!(
        pb["width"],
        json!(0x7fff_ffffu32),
        "only the header is read; no pixel buffer is allocated"
    );
}
