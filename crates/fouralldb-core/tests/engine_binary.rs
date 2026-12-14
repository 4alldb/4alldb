// SPDX-License-Identifier: AGPL-3.0-only
//! ENG-level tests for binaries and automatic metadata (UC-04, UC-05, UC-10, UC-18).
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

/// Minimal JPEG with EXIF built like the core test samples.
fn jpeg() -> Vec<u8> {
    let mut j = vec![0xff, 0xd8];
    j.extend_from_slice(&[0xff, 0xc0, 0, 11, 8, 0x07, 0x08, 0x04, 0xb0, 1, 1, 0x11, 0]);
    j.extend_from_slice(&[0xff, 0xd9]);
    j
}

fn insert_with_file(db: &mut TestDb, io: &mut MemIo, title: &str, file: &str) -> String {
    let q = format!(
        "INSERT INTO books DOC {{\"title\": \"{title}\"}} NOTE 'A book cover.' GRAPH 'SET self:Book' BINARY STREAM '{file}'"
    );
    db.run_with(&q, json!({}), Some(io)).ids[0].clone()
}

// @id TEST-INT-meta-161 @fr FR-75 @fr FR-40 @type INTEGRATION
#[test]
fn meta_reaches_nested_binary_metadata_in_where_order_by_and_return() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files.insert("a.jpg".into(), jpeg());
    insert_with_file(&mut db, &mut io, "Dune", "a.jpg");
    db.insert_book("Emma", 1815, "no cover", "SET self:Book");
    let size = jpeg().len();
    let by_meta = db.run(&format!(
        "FIND IN books WHERE META.binary.size >= {size} RETURN DOC.title, META.binary.size ORDER BY META.binary.size DESC"
    ));
    let by_doc = db.run(&format!(
        "FIND IN books WHERE DOC._binary.size >= {size} RETURN DOC.title, DOC._binary.size ORDER BY DOC._binary.size DESC"
    ));
    assert_eq!(
        by_meta.rows.len(),
        1,
        "only the record with a binary matches"
    );
    assert_eq!(by_meta.rows, by_doc.rows);
    assert_eq!(by_meta.rows[0]["DOC._binary.size"], json!(size));
    // A bare META key still works, and a path with an empty segment is refused.
    assert_eq!(
        db.run("FIND IN books WHERE META.version = 1 RETURN DOC.title")
            .rows
            .len(),
        2
    );
    let bad = db.try_run("FIND IN books WHERE META.binary. > 1 RETURN DOC.title");
    assert!(bad.is_err());
}

// @id TEST-INT-blob-030 @fr FR-34 @type INTEGRATION
// @id TEST-INT-blob-028 @fr FR-33 @fr FR-35 @fr FR-37 @surface UC-05-MAIN @surface UC-04-MAIN @surface OP-extractMetadata @type INTEGRATION
#[test]
fn a_binary_adds_metadata_to_document_vectors_and_graph() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files.insert("covers/dune_cover.jpg".into(), jpeg());
    let id = insert_with_file(&mut db, &mut io, "Dune", "covers/dune_cover.jpg");
    let rec = db
        .run(&format!("GET FROM books ID '{id}' VERBOSITY full"))
        .rows[0]
        .clone();
    let b = &rec["doc"]["_binary"];
    assert_eq!(b["name"], json!("dune_cover.jpg"));
    assert_eq!(b["media_type"], json!("image/jpeg"));
    assert_eq!(b["size"], json!(jpeg().len()));
    assert_eq!(b["hash"], json!(blake3::hash(&jpeg()).to_hex().to_string()));
    assert_eq!(b["width"], json!(1200));
    assert_eq!(b["height"], json!(1800));
    for k in ["stored_size", "compression", "ratio", "chunks", "uploaded"] {
        assert!(b.get(k).is_some(), "{k}");
    }
    assert_eq!(
        rec["doc"]["title"],
        json!("Dune"),
        "FR-34: user data untouched"
    );
    let passages = rec["note"]["passages"].as_array().unwrap();
    let auto: Vec<_> = passages
        .iter()
        .filter(|p| p["source"] == json!("auto"))
        .collect();
    assert_eq!(auto.len(), 2);
    assert!(auto.iter().any(|p| {
        p["language"] == json!("en-US")
            && p["text"]
                .as_str()
                .unwrap()
                .starts_with("JPEG image named dune_cover.jpg, 1200 by 1800 pixels")
    }));
    assert!(auto.iter().any(|p| {
        p["language"] == json!("pt-BR")
            && p["text"]
                .as_str()
                .unwrap()
                .starts_with("Imagem JPEG chamada dune_cover.jpg")
    }));
    let g = db.run("CYPHER $$ MATCH (r:Record)-[:HAS_BINARY]->(b:Binary)-[:OF_TYPE]->(m:MediaType) RETURN b.hash, m.name $$");
    assert_eq!(g.rows[0]["m.name"], json!("image/jpeg"));
}

// @id TEST-INT-blob-033 @surface UC-05-EXCEPTION-2A @type INTEGRATION
// @id TEST-INT-blob-029 @fr FR-37 @fr FR-27 @surface UC-05-EXCEPTION-2A @type INTEGRATION
#[test]
fn two_records_with_the_same_file_share_one_binary_node_and_one_copy() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let data = noise(300_000, 7);
    io.files.insert("a.bin".into(), data.clone());
    insert_with_file(&mut db, &mut io, "A", "a.bin");
    let stored_once = db.stat("bytes_stored");
    insert_with_file(&mut db, &mut io, "B", "a.bin");
    assert_eq!(
        db.stat("bytes_stored"),
        stored_once,
        "chunks stored once (FR-27)"
    );
    assert_eq!(db.stat("binaries"), 1);
    assert_eq!(db.stat("bytes_logical"), 2 * data.len() as u64);
    let n = db.run("CYPHER $$ MATCH (b:Binary)<-[:HAS_BINARY]-(r) RETURN count(DISTINCT b) AS b, count(r) AS r $$");
    assert_eq!(n.rows[0]["b"], json!(1));
    assert_eq!(n.rows[0]["r"], json!(2));
    let rec = db.run("FIND IN books RETURN BINARY LIMIT 1").rows[0]["BINARY"].clone();
    assert!(
        rec.get("width").is_none(),
        "no extractor for octet-stream: generic fields only"
    );
    assert!(rec.get("warnings").is_none());
}

// @id TEST-INT-blob-020 @fr FR-24 @fr FR-26 @surface UC-10-MAIN @surface OP-fetchBinary @type INTEGRATION
#[test]
fn fetch_returns_the_exact_bytes_whole_or_by_range() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let data = noise(3 << 20, 11);
    io.files.insert("big.bin".into(), data.clone());
    let id = insert_with_file(&mut db, &mut io, "Big", "big.bin");
    let o = db.run_with(
        &format!("FETCH BINARY FROM books ID '{id}'"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(*io.downloaded.lock().unwrap(), data);
    assert_eq!(o.counts["bytes"], data.len() as u64);
    let meta = io.meta.lock().unwrap().clone().unwrap();
    assert_eq!(meta.hash, blake3::hash(&data).to_hex().to_string());
    db.run_with(
        &format!("FETCH BINARY FROM books ID '{id}' RANGE 1000000..1000100"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(*io.downloaded.lock().unwrap(), data[1_000_000..1_000_100]);
    let over = db.run_with(
        &format!("FETCH BINARY FROM books ID '{id}' RANGE 10..99999999"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(over.warnings[0].code, "BIN-RANGE-TRUNCATED");
    assert_eq!(
        db.try_run_with(
            &format!("FETCH BINARY FROM books ID '{id}' RANGE 50..10"),
            json!({}),
            Some(&mut io)
        )
        .unwrap_err()
        .code,
        "BIN-RANGE"
    );
}

// @id TEST-INT-blob-024 @surface UC-10-EXCEPTION-2A @surface UC-10-EXCEPTION-2B @surface UC-10-EXCEPTION-2C @type INTEGRATION
#[test]
fn fetch_errors_for_missing_record_or_binary() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book("No file", 1, "plain", "SET self:B");
    let mut io = MemIo::default();
    assert_eq!(
        db.try_run_with(
            &format!("FETCH BINARY FROM books ID '{id}'"),
            json!({}),
            Some(&mut io)
        )
        .unwrap_err()
        .code,
        "BIN-NONE"
    );
    assert_eq!(
        db.try_run_with(
            "FETCH BINARY FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27'",
            json!({}),
            Some(&mut io)
        )
        .unwrap_err()
        .code,
        "REC-NOT-FOUND"
    );
}

// @id TEST-INT-insert-004 @fr FR-03 @surface UC-04-EXCEPTION-2B @type INTEGRATION
#[test]
fn an_interrupted_upload_stores_no_record() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo {
        cut_after: Some(100_000),
        ..MemIo::default()
    };
    io.files.insert("cut.bin".into(), noise(1 << 20, 3));
    let before = footprint(&mut db);
    let e = db
        .try_run_with(
            "INSERT INTO books DOC {} NOTE 'n' GRAPH 'SET self:B' BINARY STREAM 'cut.bin'",
            json!({}),
            Some(&mut io),
        )
        .unwrap_err();
    assert_eq!(e.code, "SRV-STORAGE");
    assert_eq!(footprint(&mut db), before);
}

// @id TEST-INT-upd-064 @fr FR-40 @type INTEGRATION
// @id TEST-INT-upd-063 @fr FR-40 @fr FR-47 @surface UC-08-EXCEPTION-3C @type INTEGRATION
#[test]
fn replacing_or_removing_a_binary_replaces_its_automatic_parts() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files.insert("cover.jpg".into(), jpeg());
    io.files
        .insert("notes.txt".into(), b"plain text notes".repeat(10));
    let id = insert_with_file(&mut db, &mut io, "Dune", "cover.jpg");
    db.run_with(
        &format!("UPDATE books ID '{id}' BINARY STREAM 'notes.txt'"),
        json!({}),
        Some(&mut io),
    );
    let rec = db
        .run(&format!("GET FROM books ID '{id}' VERBOSITY full"))
        .rows[0]
        .clone();
    assert_eq!(rec["doc"]["_binary"]["media_type"], json!("text/plain"));
    assert!(rec["doc"]["_binary"].get("width").is_none());
    let autos: Vec<String> = rec["note"]["passages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["source"] == json!("auto"))
        .map(|p| p["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(autos.len(), 2);
    assert!(autos.iter().all(|t| !t.contains("JPEG")));
    assert_eq!(
        db.stat("binaries"),
        1,
        "the JPEG binary is no longer referenced"
    );
    db.run(&format!("UPDATE books ID '{id}' REMOVE BINARY"));
    let rec = db
        .run(&format!("GET FROM books ID '{id}' VERBOSITY full"))
        .rows[0]
        .clone();
    assert!(rec["doc"].get("_binary").is_none());
    assert!(
        rec["note"]["passages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["source"] == json!("user"))
    );
    assert_eq!(db.stat("binaries"), 0);
    assert_eq!(db.stat("chunk_refs"), 0);
    assert_eq!(
        db.run(&format!("UPDATE books ID '{id}' REMOVE BINARY"))
            .warnings[0]
            .code,
        "BIN-NONE"
    );
    assert_eq!(
        db.run("CYPHER 'MATCH (b:Binary) RETURN count(b) AS n'")
            .rows[0]["n"],
        json!(0)
    );
}

// @id TEST-INT-blob-032 @fr FR-64 @type INTEGRATION
#[test]
fn the_automatic_sentence_is_found_in_both_languages() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files.insert("dune_cover.jpg".into(), jpeg());
    insert_with_file(&mut db, &mut io, "Dune", "dune_cover.jpg");
    db.insert_book(
        "Cooking",
        2000,
        "Recipes for soups and bread.",
        "SET self:B",
    );
    for q in [
        "JPEG image 1200 by 1800 pixels",
        "Imagem JPEG chamada dune_cover",
    ] {
        let o = db.run(&format!(
            "FIND IN books WHERE NOTE NEAR '{q}' RETURN DOC.title LIMIT 1"
        ));
        assert_eq!(o.rows[0]["DOC.title"], json!("Dune"), "{q}");
    }
}

// @id TEST-INT-blob-031 @fr FR-38 @type INTEGRATION
#[test]
fn a_failing_extractor_keeps_the_insert_and_records_a_warning() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let mut broken_pdf = b"%PDF-1.7\n".to_vec();
    broken_pdf.extend(noise(5000, 9));
    io.files.insert("broken.pdf".into(), broken_pdf);
    let id = insert_with_file(&mut db, &mut io, "Broken", "broken.pdf");
    let b = db
        .run(&format!("GET FROM books ID '{id}' RETURN BINARY"))
        .rows[0]["BINARY"]
        .clone();
    assert_eq!(b["media_type"], json!("application/pdf"));
    assert_eq!(b["warnings"][0]["code"], json!("BIN-EXTRACT"));
    assert!(b["size"].as_u64().unwrap() > 0);
}

// @id TEST-INT-compact-099 @fr OR-05 @type INTEGRATION
// @id TEST-INT-del-072 @fr FR-27 @surface UC-18-MAIN @surface OP-compact @type INTEGRATION
#[test]
fn deleting_the_last_user_of_a_binary_lets_compact_reclaim_space() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let data = noise(2 << 20, 21);
    io.files.insert("f.bin".into(), data.clone());
    let a = insert_with_file(&mut db, &mut io, "A", "f.bin");
    let b = insert_with_file(&mut db, &mut io, "B", "f.bin");
    db.run(&format!("DELETE FROM books ID '{a}'"));
    db.run_with(
        &format!("FETCH BINARY FROM books ID '{b}'"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(
        *io.downloaded.lock().unwrap(),
        data,
        "B still reads its file"
    );
    db.run(&format!("DELETE FROM books ID '{b}'"));
    assert_eq!(db.stat("chunk_refs"), 0);
    let pack_bytes = |db: &TestDb| {
        std::fs::read_dir(db.dir.path().join("packs"))
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum::<u64>()
    };
    let before = pack_bytes(&db);
    let c = db.run("COMPACT");
    assert!(c.counts["chunks_removed"] > 0);
    assert!(pack_bytes(&db) < before);
    // Por quê: the draft omitted the upload channel; the intent is that a re-upload after COMPACT
    // writes the chunks again instead of pointing at removed ones.
    let again = insert_with_file(&mut db, &mut io, "Again", "f.bin");
    db.run_with(
        &format!("FETCH BINARY FROM books ID '{again}'"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(*io.downloaded.lock().unwrap(), data);
}

// @id TEST-INT-compact-087 @surface UC-18-MAIN @type INTEGRATION
#[test]
fn compact_keeps_every_live_chunk_readable() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    let keep = noise(1 << 20, 31);
    io.files.insert("keep.bin".into(), keep.clone());
    io.files.insert("drop.bin".into(), noise(1 << 20, 32));
    let k = insert_with_file(&mut db, &mut io, "Keep", "keep.bin");
    let d = insert_with_file(&mut db, &mut io, "Drop", "drop.bin");
    db.run(&format!("DELETE FROM books ID '{d}'"));
    db.run("COMPACT");
    let mut db = db.reopen();
    db.run_with(
        &format!("FETCH BINARY FROM books ID '{k}'"),
        json!({}),
        Some(&mut io),
    );
    assert_eq!(*io.downloaded.lock().unwrap(), keep);
}

// @id TEST-INT-stats-101 @fr FR-48 @fr OR-05 @type INTEGRATION
// Why: STATS could not say how much COMPACT would free; FIND CHUNKS WHERE refcount = 0 was the only way.
#[test]
fn stats_reports_orphan_chunks_and_the_bytes_compact_would_free() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files.insert("f.bin".into(), noise(2 << 20, 33));
    let a = insert_with_file(&mut db, &mut io, "A", "f.bin");
    let b = insert_with_file(&mut db, &mut io, "B", "f.bin");
    db.run(&format!("DELETE FROM books ID '{a}'"));
    assert_eq!(db.stat("orphan_chunks"), 0, "B still uses the chunk");
    db.run(&format!("DELETE FROM books ID '{b}'"));
    let (n, bytes) = (db.stat("orphan_chunks"), db.stat("orphan_bytes"));
    assert!(n > 0 && bytes >= 2 << 20, "orphans {n}, bytes {bytes}");
    let freed = db.run("COMPACT").counts["bytes_freed"];
    assert_eq!(freed, bytes, "COMPACT frees exactly what STATS announced");
    assert_eq!((db.stat("orphan_chunks"), db.stat("orphan_bytes")), (0, 0));
}

// @id TEST-INT-dedup-103 @fr FR-27 @fr FR-40 @type INTEGRATION
// Why: `_binary.compression` is the level REQUESTED; stored_size/ratio must still describe the shared chunk.
#[test]
fn deduplicated_upload_reports_the_stored_size_of_the_shared_chunk() {
    let mut db = TestDb::new();
    db.books();
    let mut io = MemIo::default();
    io.files
        .insert("t.txt".into(), b"linha repetida de teste\n".repeat(80_000));
    for (t, lvl) in [("A", "fast"), ("B", "ultra")] {
        db.run_with(
            &format!("INSERT INTO books DOC {{\"title\": \"{t}\"}} NOTE 'n' GRAPH 'SET self:Book' BINARY STREAM 't.txt' COMPRESSION {lvl}"),
            json!({}),
            Some(&mut io),
        );
    }
    let o = db.run("FIND IN books RETURN DOC.title, DOC._binary.compression, DOC._binary.stored_size, DOC._binary.ratio ORDER BY DOC.title");
    let physical = db.stat("bytes_stored");
    let sizes: Vec<u64> = o
        .rows
        .iter()
        .map(|r| r["DOC._binary.stored_size"].as_u64().unwrap())
        .collect();
    assert_eq!(
        sizes[0], sizes[1],
        "both records point at the same physical chunk"
    );
    assert_eq!(sizes[0], physical, "and report what is really stored");
}
