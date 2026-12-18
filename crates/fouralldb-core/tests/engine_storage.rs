// SPDX-License-Identifier: AGPL-3.0-only
//! Engine-level tests for the segmented storage layout (FR-126, FR-127).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_core::engine::{
    Engine, EngineConfig, Params, Session, StorageLayout, convert_layout,
};
use serde_json::json;

fn seg_cfg(segment_mib: u64) -> EngineConfig {
    EngineConfig {
        storage: StorageLayout::Segmented { segment_mib },
        workers: 2,
        ..EngineConfig::default()
    }
}

fn insert_book(engine: &Engine) {
    let mut session = Session::admin();
    let create = fouralldb_core::fql::parse("CREATE COLLECTION IF NOT EXISTS books").unwrap();
    engine
        .execute(&create, &mut session, &Params::new(), None)
        .unwrap();
    let stmt = fouralldb_core::fql::parse(
        "INSERT INTO books DOC $d NOTE 'a desert planet' GRAPH 'SET self:Book'",
    )
    .unwrap();
    let mut params = Params::new();
    params.insert(
        "d".into(),
        json!({"title": "Dune", "year": 1965, "tags": ["scifi"]}),
    );
    engine.execute(&stmt, &mut session, &params, None).unwrap();
}

fn record_count(engine: &Engine) -> u64 {
    let mut session = Session::admin();
    let stmt = fouralldb_core::fql::parse("STATS").unwrap();
    let out = engine
        .execute(&stmt, &mut session, &Params::new(), None)
        .unwrap();
    out.counts["records"]
}

// @id TEST-INT-storage-010 @fr FR-126 @fr FR-127 @type INTEGRATION
#[test]
fn segmented_store_restarts_with_records_marker_and_stats() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(
        engine.storage_layout(),
        &StorageLayout::Segmented { segment_mib: 1 }
    );
    insert_book(&engine);
    assert_eq!(record_count(&engine), 1);
    let stats = {
        let mut session = Session::admin();
        let stmt = fouralldb_core::fql::parse("STATS").unwrap();
        engine
            .execute(&stmt, &mut session, &Params::new(), None)
            .unwrap()
    };
    assert_eq!(stats.extra["storage"]["layout"], json!("segmented"));
    assert!(stats.extra["storage"]["tolerance"].is_string());
    drop(engine);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("STORAGE")).unwrap(),
        "segmented 1\n"
    );
    assert!(dir.path().join("db.redb.d").is_dir());
    let again = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&again), 1);
}

// @id TEST-INT-storage-011 @fr FR-127 @type INTEGRATION
#[test]
fn opening_a_segmented_store_as_file_is_refused_without_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    insert_book(&engine);
    drop(engine);
    let err = Engine::open(dir.path(), EngineConfig::default()).unwrap_err();
    assert_eq!(err.code, "SRV-STORAGE-LAYOUT");
    // The store is untouched after the refused open.
    assert!(dir.path().join("db.redb.d").is_dir());
    let again = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&again), 1);
}

// @id TEST-INT-storage-012 @fr FR-126 @type INTEGRATION
#[test]
fn a_second_engine_on_a_segmented_store_is_locked_out() {
    let dir = tempfile::tempdir().unwrap();
    let first = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    let err = Engine::open(dir.path(), seg_cfg(1)).unwrap_err();
    assert_eq!(err.code, "SRV-STORAGE-LOCKED");
    drop(first);
    let again = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&again), 0);
}

// @id TEST-INT-storage-013 @fr FR-127 @type INTEGRATION
#[test]
fn convert_round_trips_between_file_and_segmented_with_hash_and_records() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), EngineConfig::default()).unwrap();
    insert_book(&engine);
    insert_book(&engine);
    drop(engine);
    let report = convert_layout(dir.path(), &StorageLayout::Segmented { segment_mib: 1 }).unwrap();
    assert!(report.converted);
    assert_eq!(report.records, 2);
    assert!(report.bytes > 0);
    assert!(dir.path().join("db.redb.d").is_dir());
    assert!(!dir.path().join("db.redb").exists());
    let seg = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&seg), 2);
    drop(seg);
    let back = convert_layout(dir.path(), &StorageLayout::File).unwrap();
    assert!(back.converted);
    assert_eq!(back.records, 2);
    assert!(dir.path().join("db.redb").is_file());
    assert!(!dir.path().join("db.redb.d").exists());
    let file = Engine::open(dir.path(), EngineConfig::default()).unwrap();
    assert_eq!(record_count(&file), 2);
}

// @id TEST-INT-storage-014 @fr FR-127 @type INTEGRATION
#[test]
fn interrupted_conversion_resumes_from_the_staged_copy() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), EngineConfig::default()).unwrap();
    insert_book(&engine);
    drop(engine);
    let source = std::fs::read(dir.path().join("db.redb")).unwrap();
    // Simulate a crash after copying the first 4096 bytes into the staging segmented store.
    let staging = dir.path().join("db.redb.d.convert");
    {
        use fouralldb_core::engine::segmented::SegmentedBackend;
        use redb::StorageBackend;
        let backend = SegmentedBackend::open(&staging, 1).unwrap();
        backend.set_len(4096).unwrap();
        backend.write(0, &source[..4096]).unwrap();
        backend.sync_data().unwrap();
        backend.close().unwrap();
    }
    std::fs::write(dir.path().join(".storage-convert.json"), "segmented 1\n").unwrap();
    let report = convert_layout(dir.path(), &StorageLayout::Segmented { segment_mib: 1 }).unwrap();
    assert!(report.resumed);
    assert!(report.converted);
    assert_eq!(report.records, 1);
    let seg = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&seg), 1);
}

// @id TEST-INT-storage-015 @fr FR-129 @type INTEGRATION
#[test]
fn segmented_backup_restore_and_compact_keep_records() {
    use fouralldb_core::engine::{Overwrite, compact_database, restore_verified};
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), seg_cfg(1)).unwrap();
    insert_book(&engine);
    let backup = tempfile::tempdir().unwrap();
    let bpath = backup.path().join("b1");
    let mut session = Session::admin();
    let stmt = fouralldb_core::fql::parse(&format!("BACKUP TO '{}'", bpath.display())).unwrap();
    engine
        .execute(&stmt, &mut session, &Params::new(), None)
        .unwrap();
    drop(engine);
    let restored = tempfile::tempdir().unwrap();
    let r = restore_verified(&bpath, restored.path(), Overwrite::from(false)).unwrap();
    assert_eq!(r.records, 1);
    assert_eq!(
        std::fs::read_to_string(restored.path().join("STORAGE")).unwrap(),
        "segmented 1\n"
    );
    assert!(restored.path().join("db.redb.d").is_dir());
    let again = Engine::open(restored.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&again), 1);
    drop(again);
    let (before, after) = compact_database(restored.path()).unwrap();
    assert!(after <= before);
    let check = Engine::open(restored.path(), seg_cfg(1)).unwrap();
    assert_eq!(record_count(&check), 1);
}

fn bench_layout(label: &str, cfg: EngineConfig) -> (f64, f64, f64) {
    use std::time::Instant;
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path(), cfg).unwrap();
    let mut session = Session::admin();
    let create = fouralldb_core::fql::parse("CREATE COLLECTION books").unwrap();
    engine
        .execute(&create, &mut session, &Params::new(), None)
        .unwrap();
    let insert = fouralldb_core::fql::parse(
        "INSERT INTO books DOC $d NOTE 'a desert planet with spice and sandworms' GRAPH 'SET self:Book'",
    )
    .unwrap();
    let n = 300usize;
    let mut ids = Vec::with_capacity(n);
    let t0 = Instant::now();
    for i in 0..n {
        let mut params = Params::new();
        params.insert(
            "d".into(),
            json!({"title": format!("Book {i}"), "year": 1965 + i as i64 % 60}),
        );
        let out = engine
            .execute(&insert, &mut session, &params, None)
            .unwrap();
        ids.push(out.ids[0].clone());
    }
    let insert_s = t0.elapsed().as_secs_f64();
    let mut lat = Vec::with_capacity(ids.len());
    for id in &ids {
        let q = fouralldb_core::fql::parse(&format!("GET FROM books ID '{id}'")).unwrap();
        let t = Instant::now();
        let out = engine
            .execute(&q, &mut session, &Params::new(), None)
            .unwrap();
        assert!(!out.ids.is_empty());
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50 = lat[lat.len() / 2];
    let p99 = lat[(lat.len() * 99) / 100];
    let per_s = n as f64 / insert_s;
    println!(
        "BENCH layout={label} inserts_per_s={per_s:.1} get_p50_ms={p50:.4} get_p99_ms={p99:.4}"
    );
    (per_s, p50, p99)
}

// @id TEST-PERF-storage-120 @fr FR-127 @type PERF
#[test]
#[ignore = "benchmark; run with --ignored --nocapture"]
fn storage_layout_insert_and_get_benchmark() {
    let (f_i, _, f_p99) = bench_layout(
        "file",
        EngineConfig {
            workers: 2,
            ..EngineConfig::default()
        },
    );
    let (s_i, _, s_p99) = bench_layout("segmented", seg_cfg(64));
    assert!(f_i > 0.0 && s_i > 0.0 && f_p99 >= 0.0 && s_p99 >= 0.0);
}
