// SPDX-License-Identifier: AGPL-3.0-only
//! What the community edition refuses (ADR-0026): paid statements answer `4QL-EDITION` and change
//! nothing.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;

use common::TestDb;
use fouralldb_core::blob::{BackendProvider, BinaryBackend, ExternalStore, Store};
use fouralldb_core::engine::{EXTERNAL_BINARIES, Engine, EngineConfig};
use serde_json::json;
use std::sync::Arc;

// @id TEST-INT-edition-001 @type INTEGRATION
#[test]
fn database_and_user_statements_belong_to_the_enterprise_edition() {
    let mut db = TestDb::new();
    db.engine
        .bootstrap_admin("admin", "correct horse battery")
        .unwrap();
    for s in [
        "CREATE DATABASE vendas",
        "DROP DATABASE vendas CONFIRM 'vendas'",
        "SHOW DATABASES",
        "USE vendas",
        "GRANT write ON DATABASE vendas TO admin",
        "REVOKE ON DATABASE vendas FROM admin",
        "CREATE USER ana PASSWORD 'long enough' ROLE read",
        "ALTER USER admin SET ROLE read",
        "DROP USER admin",
        "SHOW USERS",
    ] {
        assert_eq!(db.code(s), "4QL-EDITION", "{s}");
    }
    assert!(!db.dir.path().join("databases").exists());
    assert_eq!(db.engine.user_count().unwrap(), 1);
    assert_eq!(
        db.engine.role_of("admin").unwrap().map(|r| r.as_str()),
        Some("admin")
    );
}

// @id TEST-INT-edition-002 @type INTEGRATION
#[test]
fn the_admin_keeps_password_changes_and_tokens() {
    let mut db = TestDb::new();
    db.engine
        .bootstrap_admin("admin", "correct horse battery")
        .unwrap();
    db.run_with(
        "ALTER USER admin SET PASSWORD $p",
        json!({"p": "another-pass"}),
        None,
    );
    assert_eq!(
        db.try_run_with(
            "ALTER USER admin SET PASSWORD $p",
            json!({"p": "short"}),
            None
        )
        .unwrap_err()
        .code,
        "4QL-PASSWORD-WEAK"
    );
    assert!(db.engine.authenticate("admin", "another-pass").is_ok());
    let t = db.run("CREATE TOKEN FOR admin");
    let token = t.rows[0]["token"].as_str().unwrap().to_owned();
    assert_eq!(db.engine.authenticate_token(&token).unwrap().0, "admin");
}

// @id TEST-INT-edition-003 @type INTEGRATION
#[test]
fn backup_refuses_to_mirror_external_binaries() {
    let mut db = TestDb::new();
    let out = db.dir.path().join("b");
    let s = format!("BACKUP TO '{}' BINARIES TO '/tmp/x'", out.display());
    assert_eq!(db.code(&s), "4QL-EDITION");
    assert!(!out.exists(), "nothing is written before refusing");
}

/// An external store that keeps nothing: enough to mark a data directory.
#[derive(Debug)]
struct Elsewhere;

impl BackendProvider for Elsewhere {
    fn scoped(&self, _database: &str) -> Arc<dyn BackendProvider> {
        Arc::new(Elsewhere)
    }
    fn open(&self) -> std::io::Result<Arc<dyn ExternalStore>> {
        Ok(Arc::new(Elsewhere))
    }
}

impl ExternalStore for Elsewhere {
    fn kind(&self) -> Store {
        Store::Object
    }
    fn put(&self, _: &[u8; 32], _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn get(&self, _: &[u8; 32]) -> std::io::Result<Vec<u8>> {
        Err(std::io::ErrorKind::NotFound.into())
    }
    fn delete(&self, _: &[u8; 32]) -> std::io::Result<()> {
        Ok(())
    }
    fn list(&self) -> std::io::Result<Vec<[u8; 32]>> {
        Ok(Vec::new())
    }
}

// @id TEST-INT-edition-004 @type INTEGRATION
// Why: an edition without external stores must refuse a directory that used one, not lose data.
#[test]
fn a_data_directory_that_used_external_binaries_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let with = EngineConfig {
        workers: 2,
        binaries: BinaryBackend::External(Arc::new(Elsewhere)),
        supports: &[EXTERNAL_BINARIES],
        ..Default::default()
    };
    drop(Engine::open(dir.path(), with).unwrap());
    let community = EngineConfig {
        workers: 2,
        ..Default::default()
    };
    let e = Engine::open(dir.path(), community).unwrap_err();
    assert_eq!(e.code, "SRV-EDITION-REQUIRED");
}

// @id TEST-INT-edition-005 @fr FR-58 @type INTEGRATION
// Why: HELP of this edition must not advertise what it refuses.
#[test]
fn help_lists_only_what_this_edition_runs() {
    let mut db = TestDb::new();
    let all = db.run("HELP");
    let text = serde_json::to_string(&all.rows).unwrap();
    for paid in [
        "DATABASE",
        "GRANT",
        "CREATE USER",
        "DROP USER",
        "SHOW USERS",
        "ROLE",
        "BINARIES TO",
        "DUMP",
        "MASK",
        "USE ",
    ] {
        assert!(!text.contains(paid), "{paid}: {text}");
    }
    for topic in ["CREATE DATABASE", "GRANT", "CREATE USER", "SHOW USERS"] {
        assert_eq!(
            db.code(&format!("HELP {topic}")),
            "4QL-HELP-UNKNOWN",
            "{topic}"
        );
    }
    for topic in [
        "CREATE TOKEN",
        "ALTER USER",
        "REVOKE TOKEN",
        "EXPORT",
        "BACKUP",
    ] {
        let one = db.run(&format!("HELP {topic}"));
        let example = one.rows[0]["example"].as_str().unwrap().to_owned();
        assert!(!example.contains("ana"), "{example}");
    }
}
