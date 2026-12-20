// SPDX-License-Identifier: AGPL-3.0-only
//! ENG-level tests for collections, indexes, users, session, help, stats, explain and maintenance.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::Session;
use fouralldb_core::fql::{Format, Role, Verbosity};
use serde_json::json;

// @id TEST-INT-coll-080 @fr FR-48 @surface UC-01-VARIANT-1-1 @surface UC-01-VARIANT-1-2 @surface UC-01-VARIANT-1-3 @surface UC-01-VARIANT-1-4 @type INTEGRATION
#[test]
fn collections_are_created_listed_described_altered_and_dropped_with_their_records() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION books COMPRESSION fast");
    db.run("CREATE COLLECTION films");
    let list = db.run("SHOW COLLECTIONS");
    assert_eq!(list.counts["collections"], 2);
    assert_eq!(list.rows[0]["name"], json!("books"));
    assert_eq!(list.rows[0]["compression"], json!("fast"));
    assert_eq!(list.rows[1]["compression"], json!("balanced"));
    db.insert_book(
        "Dune",
        1965,
        "desert planet",
        "SET self:Book CREATE (self)-[:HAS]->(:Chapter {n: 1})",
    );
    let d = db.run("DESCRIBE books");
    assert_eq!(d.counts["records"], 1);
    assert_eq!(d.counts["vectors"], 1);
    assert_eq!(d.extra["sample"]["title"], json!("Dune"));
    assert!(
        d.rows
            .iter()
            .any(|r| r["field"] == json!("year") && r["types"] == json!("number"))
    );
    db.run("ALTER COLLECTION books SET COMPRESSION ultra");
    assert_eq!(
        db.run("SHOW COLLECTIONS").rows[0]["compression"],
        json!("ultra")
    );
    let dropped = db.run("DROP COLLECTION books");
    assert_eq!(dropped.counts["deleted"], 1);
    assert_eq!(footprint(&mut db), [0, 0, 0, 0, 0, 0]);
    assert_eq!(db.run("SHOW COLLECTIONS").counts["collections"], 1);
}

// @id TEST-INT-coll-081 @surface UC-01-EXCEPTION-1.1.2A @surface UC-01-EXCEPTION-1.1.2B @surface OP-createCollection @type INTEGRATION
#[test]
fn collection_errors_have_their_codes() {
    let mut db = TestDb::new();
    db.books();
    assert_eq!(db.code("CREATE COLLECTION books"), "4QL-COLL-EXISTS");
    let o = db.run("CREATE COLLECTION IF NOT EXISTS books");
    assert_eq!(o.warnings[0].code, "4QL-COLL-EXISTS");
    assert_eq!(db.code("CREATE COLLECTION `x`"), "4QL-SYNTAX-003");
    let long = format!("CREATE COLLECTION {}", "a".repeat(65));
    assert_eq!(db.code(&long), "4QL-COLL-NAME");
    assert_eq!(db.code("DESCRIBE nope"), "4QL-COLL-NOT-FOUND");
    assert_eq!(db.code("DROP COLLECTION nope"), "4QL-COLL-NOT-FOUND");
    assert_eq!(
        db.run("DROP COLLECTION IF EXISTS nope").warnings[0].code,
        "4QL-COLL-NOT-FOUND"
    );
}

// @id TEST-UNIT-plan-040 @fr FR-45 @type UNIT
// @id TEST-INT-find-043 @fr FR-09 @fr FR-45 @surface UC-02-VARIANT-1-1 @surface UC-12-MAIN @type INTEGRATION
#[test]
fn an_index_gives_the_same_results_and_explain_shows_it() {
    let mut db = TestDb::new();
    db.books();
    for y in 1960..1990 {
        db.run_with(
            "INSERT INTO books DOC $d NOTE 'n' GRAPH 'SET self:B'",
            json!({"d": {"year": y, "even": y % 2 == 0}}),
            None,
        );
    }
    let q = "FIND IN books WHERE DOC.year = 1965 AND DOC.even = false RETURN DOC.year";
    let scan = db.run(q).rows;
    let e1 = db.run(&format!("EXPLAIN {q}"));
    assert_eq!(
        e1.plan.as_ref().unwrap()["steps"][0]["step"],
        json!("collection_scan")
    );
    let ix = db.run("CREATE INDEX ON books (year)");
    assert_eq!(ix.counts["entries"], 30);
    assert_eq!(db.run(q).rows, scan);
    let e2 = db.run(&format!("EXPLAIN {q}"));
    assert_eq!(
        e2.plan.as_ref().unwrap()["steps"][0]["step"],
        json!("index_lookup")
    );
    assert_eq!(e2.plan.as_ref().unwrap()["steps"][0]["est_rows"], json!(1));
    let ranged = db.run("FIND IN books WHERE DOC.year >= 1985 RETURN DOC.year");
    assert_eq!(ranged.rows.len(), 5);
    let debug = db.run("FIND IN books WHERE DOC.year = 1970 VERBOSITY debug");
    assert!(debug.plan.is_some(), "debug output carries the plan");
}

// @id TEST-INT-ix-082 @surface UC-02-VARIANT-1-2 @surface UC-02-VARIANT-1-3 @surface UC-02-VARIANT-1-4 @surface UC-02-EXCEPTION-1.1.2B @type INTEGRATION
#[test]
fn unique_indexes_reject_duplicates_and_indexes_follow_writes() {
    let mut db = TestDb::new();
    db.books();
    db.run("INSERT INTO books DOC {\"isbn\": \"1\"} NOTE 'a' GRAPH 'SET self:B', DOC {\"isbn\": \"1\"} NOTE 'b' GRAPH 'SET self:B'");
    assert_eq!(
        db.code("CREATE UNIQUE INDEX isbn_ix ON books (isbn)"),
        "4QL-INDEX-UNIQUE"
    );
    assert_eq!(
        db.run("SHOW INDEXES ON books").counts["indexes"],
        0,
        "nothing created"
    );
    db.run("DELETE FROM books WHERE DOC.isbn = '1'");
    db.run("CREATE UNIQUE INDEX isbn_ix ON books (isbn)");
    db.run("INSERT INTO books DOC {\"isbn\": \"2\"} NOTE 'a' GRAPH 'SET self:B'");
    assert_eq!(
        db.code("INSERT INTO books DOC {\"isbn\": \"2\"} NOTE 'b' GRAPH 'SET self:B'"),
        "4QL-INDEX-UNIQUE"
    );
    assert_eq!(
        db.code("CREATE INDEX isbn_ix ON books (other)"),
        "4QL-INDEX-EXISTS"
    );
    let show = db.run("SHOW INDEXES ON books");
    assert_eq!(show.rows[0]["entries"], json!(1));
    db.run("UPDATE books WHERE DOC.isbn = '2' SET DOC.isbn = '3'");
    assert_eq!(
        db.run("FIND IN books WHERE DOC.isbn = '3'").counts["matched"],
        1
    );
    assert_eq!(
        db.run("FIND IN books WHERE DOC.isbn = '2'").counts["matched"],
        0
    );
    db.run("REBUILD INDEX isbn_ix ON books");
    db.run("DROP INDEX isbn_ix ON books");
    assert_eq!(
        db.code("DROP INDEX isbn_ix ON books"),
        "4QL-INDEX-NOT-FOUND"
    );
    assert_eq!(db.code("CREATE INDEX ON books (_binary.size)"), "4QL-PATH");
}

// @id TEST-SEC-role-004 @fr FR-58 @type SEC
#[test]
fn roles_limit_what_a_session_can_run() {
    let mut db = TestDb::new();
    db.books();
    db.session = Session {
        user: "r".into(),
        role: Role::Read,
        language: None,
        verbosity: Verbosity::Brief,
        format: Format::Json,
        // Por quê: Session gained `database` (FR-85); the role check under test is unchanged.
        database: "default".into(),
    };
    for q in [
        "INSERT INTO books DOC {} NOTE 'n' GRAPH 'SET self:X'",
        "DELETE FROM books ALL",
        "UPDATE books ALL SET DOC.a = 1",
        "CREATE COLLECTION x",
        "COMPACT",
        "SHOW USERS",
    ] {
        assert_eq!(db.code(q), "AUTH-FORBIDDEN", "{q}");
    }
    db.run("FIND IN books");
    db.session.role = Role::Write;
    db.run("INSERT INTO books DOC {} NOTE 'n' GRAPH 'SET self:X'");
    for q in [
        "CREATE USER z PASSWORD 'long enough' ROLE read",
        "REINDEX",
        "CREATE INDEX ON books (a)",
    ] {
        assert_eq!(db.code(q), "AUTH-FORBIDDEN", "{q}");
    }
}

// @id TEST-INT-sess-085 @fr FR-49 @surface UC-16-MAIN @surface UC-16-VARIANT-1A @surface UC-16-EXCEPTION-1B @type INTEGRATION
#[test]
fn session_defaults_apply_until_a_statement_overrides_them() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:B");
    db.run("SET VERBOSITY quiet");
    let q = db.run("FIND IN books");
    assert_eq!(q.verbosity, Verbosity::Quiet);
    assert_eq!(q.rows[0].keys().collect::<Vec<_>>(), vec!["id"]);
    assert!(q.summary.is_none(), "quiet has no summary");
    let full = db.run("FIND IN books VERBOSITY full");
    assert!(full.rows[0].contains_key("note") && full.rows[0].contains_key("graph"));
    assert_eq!(
        db.run("FIND IN books").verbosity,
        Verbosity::Quiet,
        "session default unchanged"
    );
    db.run("SET LANGUAGE 'PT-br'");
    assert_eq!(db.session.language.as_deref(), Some("pt-BR"));
    let w = db.run("SET LANGUAGE 'fr-FR'");
    assert_eq!(w.warnings[0].code, "I18N-FALLBACK");
    db.run("SET FORMAT text");
    assert_eq!(db.session.format, Format::Text);
}

// @id TEST-INT-nav-092 @fr FR-48 @fr NFR-06 @type INTEGRATION
// @id TEST-INT-stats-089 @fr FR-48 @surface UC-13-MAIN @surface UC-13-EXCEPTION-1A @type INTEGRATION
#[test]
fn help_and_stats_describe_the_system() {
    let mut db = TestDb::new();
    let all = db.run("HELP");
    assert!(all.counts["topics"] >= 30);
    let find = db.run("HELP FIND");
    assert!(
        find.rows[0]["syntax"]
            .as_str()
            .unwrap()
            .starts_with("FIND IN")
    );
    assert_eq!(find.rows[0]["description"], json!("help.find"));
    let e = db.try_run("HELP FNID").unwrap_err();
    assert_eq!(e.code, "4QL-HELP-UNKNOWN");
    assert!(e.args.contains(&("suggestion".into(), "FIND".into())));
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:B");
    let s = db.run("STATS");
    assert_eq!(s.counts["records"], 1);
    assert!(s.counts["queries"] >= 4);
    assert_eq!(
        s.extra["model"]["name"],
        // Why: ADR-0033, model v3.
        json!("potion-multilingual-latin-i8")
    );
}

// @id TEST-INT-explain-051 @surface UC-12-EXCEPTION-1B @surface OP-explain @type INTEGRATION
#[test]
fn explain_never_changes_data_and_rejects_unplannable_statements() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:B");
    db.run("EXPLAIN DELETE FROM books WHERE DOC.year = 1965");
    assert_eq!(db.stat("records"), 1);
    assert_eq!(
        db.code("EXPLAIN CREATE COLLECTION x"),
        "4QL-EXPLAIN-UNSUPPORTED"
    );
    let p = db.run("EXPLAIN FIND IN books WHERE NOTE NEAR 'desert'");
    assert_eq!(p.plan.unwrap()["steps"][0]["step"], json!("vector_search"));
}

// @id TEST-INT-cy-049 @surface OP-cypherQuery @surface UC-11-EXCEPTION-1A @type INTEGRATION
#[test]
fn standalone_cypher_is_read_only() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "desert",
        "MERGE (a:Author {name: 'Frank'}) CREATE (self)-[:WRITTEN_BY]->(a)",
    );
    let o =
        db.run("CYPHER $$ MATCH (b:Record)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) $$");
    assert_eq!(o.columns, vec!["a.name", "count(b)"]);
    assert_eq!(o.rows[0]["count(b)"], json!(1));
    assert_eq!(
        db.code("CYPHER 'MATCH (n) SET n.x = 1 RETURN n'"),
        "4QL-CYPHER-READONLY"
    );
    assert_eq!(
        db.code("CYPHER 'MATCH (a)-[*]->(b) RETURN b'"),
        "4QL-GRAPH-HOPS"
    );
}

// @id TEST-INT-reidx-086 @fr FR-15 @surface UC-17-MAIN @surface OP-reindex @type INTEGRATION
#[test]
fn reindex_regenerates_every_vector_with_the_current_model() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert planet politics", "SET self:B");
    db.insert_book("Emma", 1815, "matchmaking in a village", "SET self:B");
    let o = db.run("REINDEX books");
    assert_eq!(o.counts["records"], 2);
    assert_eq!(o.counts["vectors"], 2);
    let f = db
        .run("FIND IN books WHERE NOTE NEAR 'politics on a desert world' RETURN DOC.title LIMIT 1");
    assert_eq!(f.rows[0]["DOC.title"], json!("Dune"));
    assert_eq!(db.code("REINDEX nope"), "4QL-COLL-NOT-FOUND");
}

// @id TEST-SEC-path-011 @surface UC-19-EXCEPTION-1A @type SEC
// @fr OR-04
// @id TEST-INT-backup-088 @surface UC-19-MAIN @surface OP-backup @surface OP-restore @type INTEGRATION
#[test]
fn backup_and_restore_reproduce_the_database() {
    let mut db = TestDb::new();
    db.books();
    let id = db.insert_book(
        "Dune",
        1965,
        "desert planet",
        "MERGE (a:Author {name: 'F'}) CREATE (self)-[:BY]->(a)",
    );
    let target = db.dir.path().join("bk");
    let b = db.run(&format!("BACKUP TO '{}'", target.display()));
    assert!(b.counts["bytes"] > 0);
    assert_eq!(
        db.code(&format!("BACKUP TO '{}'", target.display())),
        "ADM-BACKUP-TARGET"
    );
    let restored = tempfile::tempdir().unwrap();
    let data = restored.path().join("data");
    fouralldb_core::engine::restore(&target, &data, fouralldb_core::engine::Overwrite::No).unwrap();
    let engine = fouralldb_core::engine::Engine::open(
        &data,
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap();
    let mut other = TestDb {
        dir: restored,
        engine,
        session: Session::admin(),
    };
    assert_eq!(
        other.run(&format!("GET FROM books ID '{id}'")).rows[0]["doc"]["title"],
        json!("Dune")
    );
    assert_eq!(other.stat("nodes"), db.stat("nodes"));
    assert_eq!(
        fouralldb_core::engine::restore(&target, &data, fouralldb_core::engine::Overwrite::No)
            .unwrap_err()
            .code,
        "ADM-BACKUP-TARGET"
    );
    let manifest = target.join("MANIFEST.json");
    let mut m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    m["files"][0]["blake3"] = json!("00");
    std::fs::write(&manifest, serde_json::to_vec(&m).unwrap()).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    assert_eq!(
        fouralldb_core::engine::restore(
            &target,
            &fresh.path().join("d"),
            fouralldb_core::engine::Overwrite::No
        )
        .unwrap_err()
        .code,
        "BIN-CORRUPT"
    );
}

// @id TEST-INT-format-095 @fr OR-06 @surface UC-20-EXCEPTION-2A @type INTEGRATION
#[test]
fn a_newer_data_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("FORMAT"), "4alldb-format 99\n").unwrap();
    let e = fouralldb_core::engine::Engine::open(
        dir.path(),
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, "SRV-FORMAT-NEWER");
}

// @id TEST-INT-format-100 @fr FR-04 @type INTEGRATION
// ULID databases (format 1) cannot be read as UUIDv7 (ADR-0016): refuse instead of misreading owners.
#[test]
fn an_older_data_format_is_refused_and_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("FORMAT"), "4alldb-format 1\n").unwrap();
    let e = fouralldb_core::engine::Engine::open(
        dir.path(),
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap_err();
    assert_eq!(e.code, "SRV-FORMAT-OLDER");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("FORMAT")).unwrap(),
        "4alldb-format 1\n"
    );
    assert!(
        !dir.path().join("db.redb").exists(),
        "no database file is created"
    );
}

// @id TEST-INT-format-101 @fr FR-04 @type INTEGRATION
#[test]
fn a_fresh_data_directory_is_stamped_with_the_current_format() {
    let dir = tempfile::tempdir().unwrap();
    fouralldb_core::engine::Engine::open(
        dir.path(),
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("FORMAT")).unwrap(),
        format!("4alldb-format {}\n", fouralldb_core::engine::FORMAT_VERSION)
    );
}

// @id TEST-INT-hnsw-096 @fr OR-07 @fr NFR-04 @type INTEGRATION
#[test]
fn the_vector_index_switches_to_hnsw_is_saved_and_is_rebuilt_when_stale() {
    let cfg = fouralldb_core::engine::EngineConfig {
        workers: 2,
        hnsw_threshold: 60,
        ..Default::default()
    };
    let mut db = TestDb::with_config(cfg.clone());
    db.books();
    let topics = [
        "desert planet politics",
        "ocean submarine voyage",
        "chocolate cake recipe",
        "mountain climbing guide",
        "jazz piano history",
    ];
    let records: Vec<String> = (0..100)
        .map(|i| {
            format!(
                "DOC {{\"i\": {i}}} NOTE '{} number {i}' GRAPH 'SET self:B'",
                topics[i % 5]
            )
        })
        .collect();
    db.run(&format!("INSERT INTO books {}", records.join(", ")));
    let q = "FIND IN books WHERE NOTE NEAR 'submarine under the ocean' RETURN DOC.i LIMIT 5";
    let first = db.run(q);
    assert!(
        first
            .rows
            .iter()
            .all(|r| r["DOC.i"].as_i64().unwrap() % 5 == 1),
        "{:?}",
        first.rows
    );
    assert_eq!(db.engine.index_status("books").as_deref(), Some("hnsw"));
    // Saved as soon as it was built; an unchanged graph is not written again.
    let path = db.dir.path().join("index").join("books.hnsw");
    assert!(path.exists());
    assert_eq!(db.engine.save_indexes().unwrap(), 0);
    let mut db = TestDb {
        engine: {
            drop(db.engine);
            fouralldb_core::engine::Engine::open(db.dir.path(), cfg.clone()).unwrap()
        },
        dir: db.dir,
        session: db.session,
    };
    assert_eq!(db.run(q).rows, first.rows);
    assert_eq!(
        db.engine.index_status("books").as_deref(),
        Some("hnsw-loaded")
    );
    // A write after the save makes the file stale: it must be rebuilt, not trusted.
    db.run("DELETE FROM books WHERE DOC.i = 1");
    db.engine.save_indexes().unwrap();
    db.run(
        "INSERT INTO books DOC {\"i\": 999} NOTE 'deep ocean submarine voyage' GRAPH 'SET self:B'",
    );
    let mut db = TestDb {
        engine: {
            drop(db.engine);
            fouralldb_core::engine::Engine::open(db.dir.path(), cfg.clone()).unwrap()
        },
        dir: db.dir,
        session: db.session,
    };
    let after = db.run(q);
    assert_eq!(
        db.engine.index_status("books").as_deref(),
        Some("hnsw-rebuilt")
    );
    assert!(
        after
            .rows
            .iter()
            .any(|r| r["DOC.i"] == serde_json::json!(999))
    );
    assert!(
        after
            .rows
            .iter()
            .all(|r| r["DOC.i"] != serde_json::json!(1))
    );
    std::fs::remove_file(&path).unwrap();
    let mut db = TestDb {
        engine: {
            drop(db.engine);
            fouralldb_core::engine::Engine::open(db.dir.path(), cfg).unwrap()
        },
        dir: db.dir,
        session: db.session,
    };
    assert_eq!(db.run(q).rows.len(), 5);
    // Por quê: a missing file means a plain build from the stored vectors ("hnsw"); "hnsw-rebuilt"
    // is reserved for a stale file, as the status definition in vector.rs states.
    assert_eq!(db.engine.index_status("books").as_deref(), Some("hnsw"));
}

// @id TEST-INT-explain-100 @fr FR-45 @fr OR-07 @type INTEGRATION
// Finding a06: EXPLAIN on a single collection must report the real vector method, not a fixed "exact".
#[test]
fn explain_reports_hnsw_for_a_collection_above_the_threshold() {
    let cfg = fouralldb_core::engine::EngineConfig {
        workers: 2,
        hnsw_threshold: 60,
        ..Default::default()
    };
    let mut db = TestDb::with_config(cfg);
    db.books();
    let records: Vec<String> = (0..100)
        .map(|i| format!("DOC {{\"i\": {i}}} NOTE 'topic number {i}' GRAPH 'SET self:B'"))
        .collect();
    db.run(&format!("INSERT INTO books {}", records.join(", ")));
    let q = "FIND IN books WHERE NOTE NEAR 'topic' LIMIT 3";
    db.run(q);
    let plan = db.run(&format!("EXPLAIN {q}")).plan.unwrap().to_string();
    assert!(plan.contains("\"method\":\"hnsw\""), "{plan}");
    assert!(!plan.contains("\"method\":\"exact\""), "{plan}");
}

// @id TEST-INT-compact-100 @fr FR-84 @type INTEGRATION
// Why: DROP leaves free pages inside db.redb; offline compaction must shrink the file and keep survivors (a07).
#[test]
fn offline_compaction_shrinks_the_key_value_file_and_keeps_surviving_records() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION keep");
    db.run("CREATE COLLECTION junk");
    let keep = db.run(
        r#"INSERT INTO keep DOC {"title":"stay"} NOTE "survivor note" GRAPH $$ SET self:Keep $$"#,
    );
    let id = keep.ids[0].clone();
    for i in 0..300 {
        let q = format!(
            r#"INSERT INTO junk DOC {{"n":{i},"pad":"{}"}} NOTE "filler note {i}" GRAPH $$ SET self:Junk $$"#,
            "x".repeat(4000)
        );
        db.run(&q);
    }
    db.run("DROP COLLECTION junk");
    let db = db.reopen();
    let TestDb { dir, engine, .. } = db;
    drop(engine);
    let (before, after) = fouralldb_core::engine::compact_database(dir.path()).unwrap();
    assert!(after < before / 2, "before {before} after {after}");
    let engine = fouralldb_core::engine::Engine::open(
        dir.path(),
        fouralldb_core::engine::EngineConfig::default(),
    )
    .unwrap();
    let mut db = TestDb {
        dir,
        engine,
        session: Session::admin(),
    };
    assert_eq!(
        db.run(&format!("GET FROM keep ID '{id}'")).rows[0]["doc"]["title"],
        json!("stay")
    );
}

// @id TEST-INT-stats-100 @fr FR-83 @fr FR-84 @type INTEGRATION
// Why: operators need file size, resident memory and durability flushes to see a05/a07/a04 happen.
#[test]
fn stats_reports_file_size_resident_memory_and_durability_flushes() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book("Dune", 1965, "desert", "SET self:B");
    let s = db.run("STATS");
    assert!(s.counts["db_file_bytes"] > 0);
    assert!(s.counts["flushes"] >= 1);
    if cfg!(target_os = "linux") {
        assert!(s.counts["rss_bytes"] > 1_000_000);
    }
}

// @id TEST-INT-slow-100 @fr NFR-07 @type INTEGRATION
// Why: F3.7 — an administrator can list the recent slow statements without reading the log file;
// the server stores the text already masked, the list is bounded and shows the newest first.
#[test]
fn show_slow_lists_recent_slow_statements_newest_first_and_stays_bounded() {
    let mut db = TestDb::new();
    assert_eq!(db.run("SHOW SLOW").rows.len(), 0);
    db.engine.record_slow("FIND IN books WHERE DOC.x = 1", 1500);
    db.engine.record_slow("FIND IN films", 2500);
    let rows = db.run("SHOW SLOW").rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["statement"], json!("FIND IN films"));
    assert_eq!(rows[0]["elapsed_ms"], json!(2500));
    assert_eq!(db.stat("slow_queries"), 2);
    for i in 0..300 {
        db.engine.record_slow(&format!("FIND IN c{i}"), 1000 + i);
    }
    let rows = db.run("SHOW SLOW").rows;
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[0]["statement"], json!("FIND IN c299"));
    // Only administrators may read other people's statements.
    db.session = Session {
        role: Role::Write,
        ..Session::admin()
    };
    assert_eq!(db.code("SHOW SLOW"), "AUTH-FORBIDDEN");
}

// @id TEST-INT-restore-100 @fr OR-04 @fr FR-03 @type INTEGRATION
// Why: F4.3 — the manifest records what the backup holds; restore proves it holds the same
// after copying (counts of collections, records, vectors, graph and chunks), and says so.
#[test]
fn restore_verifies_the_restored_database_against_the_manifest_counts() {
    let mut db = TestDb::new();
    db.books();
    db.insert_book(
        "Dune",
        1965,
        "desert planet",
        "SET self:Book CREATE (self)-[:BY]->(:A {n:1})",
    );
    db.insert_book("Emma", 1815, "matchmaking", "SET self:Book");
    let target = db.dir.path().join("bk");
    db.run(&format!("BACKUP TO '{}'", target.display()));
    let m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(target.join("MANIFEST.json")).unwrap()).unwrap();
    assert_eq!(m["counts"]["records"], json!(2));
    assert_eq!(m["counts"]["collections"], json!(1));
    assert!(m["counts"]["vectors"].as_u64().unwrap() >= 2);
    let ok = tempfile::tempdir().unwrap();
    let report = fouralldb_core::engine::restore_verified(
        &target,
        &ok.path().join("d"),
        fouralldb_core::engine::Overwrite::No,
    )
    .unwrap();
    assert_eq!(report.records, 2);
    // A manifest that lies about the content (checksums intact) is caught after the copy.
    let manifest = target.join("MANIFEST.json");
    let mut bad = m.clone();
    bad["counts"]["records"] = json!(3);
    std::fs::write(&manifest, serde_json::to_vec(&bad).unwrap()).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let e = fouralldb_core::engine::restore_verified(
        &target,
        &fresh.path().join("d"),
        fouralldb_core::engine::Overwrite::No,
    )
    .unwrap_err();
    assert_eq!(e.code, "ADM-RESTORE-MISMATCH");
    assert!(e.args.contains(&("what".into(), "records".into())));
    // Old backups without counts still restore (nothing to compare).
    let mut old = m;
    old.as_object_mut().unwrap().remove("counts");
    std::fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();
    let again = tempfile::tempdir().unwrap();
    fouralldb_core::engine::restore_verified(
        &target,
        &again.path().join("d"),
        fouralldb_core::engine::Overwrite::No,
    )
    .unwrap();
}

// @id TEST-INT-plan-041 @fr FR-45 @type INTEGRATION
// Why: EXPLAIN estimated the scan with the record count of the WHOLE database (1129 for a 579-record collection).
#[test]
fn explain_scan_estimate_counts_only_the_scanned_collection() {
    let mut db = TestDb::new();
    db.books();
    db.run("CREATE COLLECTION films");
    for i in 0..3 {
        db.run_with(
            "INSERT INTO books DOC $d NOTE 'n' GRAPH 'SET self:B'",
            json!({"d": {"i": i}}),
            None,
        );
    }
    for i in 0..5 {
        db.run_with(
            "INSERT INTO films DOC $d NOTE 'n' GRAPH 'SET self:F'",
            json!({"d": {"i": i}}),
            None,
        );
    }
    let e = db.run("EXPLAIN FIND IN books WHERE DOC.i = 1");
    let scan = &e.plan.as_ref().unwrap()["steps"][0];
    assert_eq!(scan["step"], json!("collection_scan"));
    assert_eq!(scan["est_rows"], json!(3));
    assert_eq!(scan["est_cost"], json!(3));
}
