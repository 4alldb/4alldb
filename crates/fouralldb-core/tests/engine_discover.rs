// SPDX-License-Identifier: AGPL-3.0-only
//! Discovery on planted structure (ADR-0040, ADR-0043, FR-107..FR-110): the engine must find
//! what was put in the data and nothing it must not (credentials), the same way every time.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{DeriveMode, EngineConfig};
use serde_json::{Value, json};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const AUTHORS: [&str; 12] = [
    "Ana Lima",
    "Bruno Reis",
    "Carla Dias",
    "Davi Souza",
    "Eva Costa",
    "Fabio Melo",
    "Gina Alves",
    "Hugo Pinto",
    "Iara Rocha",
    "Joao Matos",
    "Lia Nunes",
    "Mario Cruz",
];
const CURATORS: [&str; 10] = [
    "Casa Azul",
    "Casa Verde",
    "Casa Rosa",
    "Casa Cinza",
    "Casa Ouro",
    "Casa Prata",
    "Casa Lilas",
    "Casa Terra",
    "Casa Mar",
    "Casa Sol",
];
const CITIES: [(&str, &str); 8] = [
    ("Goiania", "Brasil"),
    ("Lisboa", "Portugal"),
    ("Porto", "Portugal"),
    ("Recife", "Brasil"),
    ("Madri", "Espanha"),
    ("Sevilha", "Espanha"),
    ("Curitiba", "Brasil"),
    ("Braga", "Portugal"),
];
const TAGS: [&str; 15] = [
    "mar", "sol", "rio", "vento", "terra", "fogo", "noite", "dia", "serra", "ilha", "lago",
    "campo", "praia", "mata", "deserto",
];

/// `n` records of a collection `people` with a known structure.
fn planted(db: &mut TestDb, n: usize) {
    db.run("CREATE COLLECTION people");
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    for i in 0..n {
        let (city, country) = CITIES[r.below(8) as usize];
        let tags: Vec<&str> = if i % 8 == 0 {
            vec!["alpha", "beta"]
        } else {
            let a = r.below(15) as usize;
            let b = (a + 1 + r.below(14) as usize) % 15;
            vec![TAGS[a], TAGS[b]]
        };
        let status = ["open", "closed", "draft"][r.below(3) as usize];
        let doc = json!({
            "title": format!("Livro numero {i}"),
            "author": AUTHORS[r.below(12) as usize],
            "curator": CURATORS[r.below(10) as usize],
            "status": status,
            "published": format!("2020-01-{:02}", 1 + r.below(28)),
            "blurb": "Um texto bem mais longo que descreve o livro com muitas palavras seguidas sem fim claro",
            "city": city,
            "country": country,
            "tags": tags,
            "senha": format!("segredo-{i}"),
        });
        db.run_with(
            "INSERT INTO people DOC $d NOTE $n",
            json!({"d": doc, "n": format!("Nota do livro {i}.")}),
            None,
        );
    }
}

fn discover(db: &mut TestDb, q: &str) -> Vec<Value> {
    db.run(q).rows.into_iter().map(Value::Object).collect()
}

fn find<'a>(rows: &'a [Value], kind: &str, subject: &str) -> Option<&'a Value> {
    rows.iter()
        .find(|r| r["kind"] == json!(kind) && r["subject"] == json!(subject))
}

// @id TEST-INT-disc-001 @fr FR-109 @type INTEGRATION
#[test]
fn discover_finds_the_planted_structure_and_no_credential() {
    let mut db = TestDb::with_config(EngineConfig {
        // Por quê (2026-12-16): the queue asserted below exists only in `auto` mode.
        derive: DeriveMode::Auto,
        ..EngineConfig::default()
    });
    planted(&mut db, 240);
    let rows = discover(&mut db, "DISCOVER ON people");
    for (kind, subject) in [
        ("entity", "author"),
        ("entity", "curator"),
        ("entity", "tags"),
        ("identifier", "title"),
        ("property", "status"),
        ("date", "published"),
        ("text", "blurb"),
        ("dependency", "city -> country"),
    ] {
        assert!(
            find(&rows, kind, subject).is_some(),
            "{kind} {subject} missing in {rows:#?}"
        );
    }
    assert_eq!(
        find(&rows, "entity", "author").unwrap()["state"],
        json!("active")
    );
    assert!(
        find(&rows, "dependency", "city -> country").unwrap()["score"]
            .as_f64()
            .unwrap()
            >= 0.99
    );
    // `city` repeats without a dominant value, so it is an entity; `country` has three values, one
    // of them on a third of the records: an attribute.
    assert!(find(&rows, "entity", "city").is_some());
    assert!(find(&rows, "property", "country").is_some());
    for not in ["title", "status", "published", "blurb", "country"] {
        assert!(
            find(&rows, "entity", not).is_none(),
            "{not} is not an entity"
        );
    }
    let pair = rows
        .iter()
        .find(|r| {
            r["kind"] == json!("cooccurrence")
                && r["subject"]
                    .as_str()
                    .is_some_and(|s| s.contains("alpha") && s.contains("beta"))
        })
        .unwrap_or_else(|| panic!("alpha~beta missing in {rows:#?}"));
    assert!(pair["support"].as_u64().unwrap() >= 25, "{pair}");
    let all = serde_json::to_string(&rows).unwrap();
    assert!(
        !all.contains("senha") && !all.contains("segredo"),
        "a credential field leaked: {all}"
    );
    assert!(db.stat("derive_pending") > 0);
}

// @id TEST-INT-disc-002 @fr FR-108 @type INTEGRATION
#[test]
fn a_small_collection_activates_no_rule_and_says_why() {
    let mut db = TestDb::new();
    planted(&mut db, 12);
    let o = db.run("DISCOVER ON people");
    assert!(
        o.warnings.iter().any(|w| w.code == "DRV-SAMPLE-SMALL"),
        "{:?}",
        o.warnings
    );
    assert!(
        o.rows.iter().all(|r| r["state"] != json!("active")),
        "{:?}",
        o.rows
    );
}

// @id TEST-INT-disc-003 @fr FR-109 @type INTEGRATION
#[test]
fn the_same_data_gives_the_same_insights_in_the_same_order() {
    let mut db = TestDb::new();
    planted(&mut db, 120);
    let a = discover(&mut db, "DISCOVER ON people");
    let b = discover(&mut db, "DISCOVER ON people");
    assert_eq!(a, b);
    assert!(a.len() >= 6);
}

// @id TEST-INT-disc-004 @fr FR-109 @type INTEGRATION
#[test]
fn kind_and_top_narrow_the_report() {
    let mut db = TestDb::new();
    planted(&mut db, 120);
    let e = discover(&mut db, "DISCOVER ON people KIND entity");
    assert!(!e.is_empty() && e.iter().all(|r| r["kind"] == json!("entity")));
    let two = discover(&mut db, "DISCOVER ON people TOP 2");
    assert_eq!(two.len(), 2);
    assert_eq!(db.code("DISCOVER ON people KIND nonsense"), "4QL-VALUE");
    assert_eq!(db.code("DISCOVER ON nope"), "4QL-COLL-NOT-FOUND");
}

// @id TEST-INT-disc-005 @fr FR-109 @fr FR-62 @type INTEGRATION
#[test]
fn the_explanation_follows_the_session_language_and_the_structure_does_not() {
    let mut db = TestDb::new();
    planted(&mut db, 120);
    let en = discover(&mut db, "DISCOVER ON people KIND dependency");
    db.run("SET LANGUAGE 'pt-BR'");
    let pt = discover(&mut db, "DISCOVER ON people KIND dependency");
    assert_eq!(en.len(), pt.len());
    assert_ne!(en[0]["explanation"], pt[0]["explanation"]);
    assert!(
        pt[0]["explanation"].as_str().unwrap().contains("determina"),
        "{}",
        pt[0]["explanation"]
    );
    for (a, b) in en.iter().zip(&pt) {
        for k in ["kind", "subject", "score", "support", "method", "state"] {
            assert_eq!(a[k], b[k], "{k} must not change with the language");
        }
    }
}

// @id TEST-INT-disc-006 @fr FR-108 @type INTEGRATION
#[test]
fn in_auto_mode_a_matured_rule_reaches_the_graph_of_later_records_and_in_suggest_mode_it_does_not()
{
    for (mode, edges) in [(DeriveMode::Auto, 1), (DeriveMode::Suggest, 0)] {
        let mut db = TestDb::with_config(EngineConfig {
            workers: 2,
            derive: mode,
            ..EngineConfig::default()
        });
        planted(&mut db, 120);
        db.run("DISCOVER ON people");
        let id = db
            .run_with(
                "INSERT INTO people DOC $d NOTE 'n'",
                json!({"d": {"curator": "Casa Azul", "title": "Novo"}}),
                None,
            )
            .ids[0]
            .clone();
        let g = db
            .run(&format!("GET FROM people ID '{id}' VERBOSITY full"))
            .rows[0]["graph"]
            .to_string();
        assert_eq!(g.matches("HAS_CURATOR").count(), edges, "{mode:?}: {g}");
    }
}

// @id TEST-INT-disc-007 @fr FR-108 @type INTEGRATION
#[test]
fn in_auto_mode_the_queue_step_matures_rules_without_anyone_asking() {
    let mut db = TestDb::with_config(EngineConfig {
        workers: 2,
        derive: DeriveMode::Auto,
        ..EngineConfig::default()
    });
    planted(&mut db, 70);
    db.engine.derive_step(1000).unwrap();
    let id = db
        .run_with(
            "INSERT INTO people DOC $d NOTE 'n'",
            json!({"d": {"curator": "Casa Sol"}}),
            None,
        )
        .ids[0]
        .clone();
    let g = db
        .run(&format!("GET FROM people ID '{id}' VERBOSITY full"))
        .rows[0]["graph"]
        .to_string();
    assert!(g.contains("HAS_CURATOR"), "{g}");
    let rules = discover(&mut db, "DISCOVER ON people KIND entity");
    assert_eq!(
        find(&rules, "entity", "curator").unwrap()["state"],
        json!("active")
    );
}

// @id TEST-INT-disc-008 @fr FR-110 @type INTEGRATION
#[test]
fn related_orders_records_by_how_rare_the_shared_entities_are() {
    let mut db = TestDb::new();
    planted(&mut db, 160);
    let rows = db
        .run("FIND IN people WHERE DOC.title = 'Livro numero 8' RETURN DOC.title")
        .rows;
    assert_eq!(rows.len(), 1);
    let id = db
        .run("FIND IN people WHERE DOC.title = 'Livro numero 8'")
        .ids_or_rows_id();
    let r = db.run(&format!("RELATED TO people ID '{id}' TOP 5"));
    assert_eq!(r.rows.len(), 5);
    assert!(
        r.rows.iter().all(|x| x["id"].as_str() != Some(id.as_str())),
        "never itself"
    );
    let scores: Vec<f64> = r
        .rows
        .iter()
        .map(|x| x["score"].as_f64().unwrap())
        .collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    // Record 8 holds the rare pair (alpha, beta): its best relatives share it.
    assert!(
        r.rows[0]["via"].to_string().contains("alpha")
            || r.rows[0]["via"].to_string().contains("beta"),
        "{:?}",
        r.rows[0]
    );
    assert_eq!(
        db.code("RELATED TO people ID '018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a6b'"),
        "REC-NOT-FOUND"
    );
}

trait RowId {
    fn ids_or_rows_id(&self) -> String;
}
impl RowId for fouralldb_core::engine::Outcome {
    fn ids_or_rows_id(&self) -> String {
        self.rows[0]["id"].as_str().unwrap().to_owned()
    }
}

// @id TEST-INT-disc-009 @fr FR-107 @type INTEGRATION
#[test]
fn discovery_changes_no_record_and_no_evidence_leaf() {
    let mut db = TestDb::new();
    planted(&mut db, 80);
    let leaves = db.run("EVIDENCE STATUS").counts["leaves"];
    let hash = |db: &mut TestDb| {
        let id = db
            .run("FIND IN people WHERE DOC.title = 'Livro numero 3'")
            .rows[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        db.run(&format!("PROVE RECORD FROM people ID '{id}'")).extra["evidence"]["proofs"][0]["record_hash"].clone()
    };
    let before = hash(&mut db);
    db.run("DISCOVER ON people");
    db.engine.derive_step(1000).unwrap();
    assert_eq!(db.run("EVIDENCE STATUS").counts["leaves"], leaves);
    assert_eq!(hash(&mut db), before);
    assert_eq!(db.run("EVIDENCE CHECK").counts["divergences"], 0);
}

// @id TEST-INT-disc-010 @fr FR-109 @type INTEGRATION
#[test]
fn a_read_only_user_may_ask_for_insights() {
    let mut db = TestDb::new();
    planted(&mut db, 40);
    db.session.role = fouralldb_core::fql::Role::Read;
    assert!(!db.run("DISCOVER ON people").rows.is_empty());
}

// @id TEST-INT-disc-040 @fr FR-112 @type INTEGRATION
#[test]
fn an_insight_is_proved_offline_and_a_changed_value_is_refused() {
    use fouralldb_evidence::{b64, bundle};
    let mut db = TestDb::new();
    planted(&mut db, 40);
    let rows = discover(&mut db, "DISCOVER ON people");
    let id = rows[0]["id"].as_str().unwrap().to_owned();
    let o = db.run(&format!("PROVE INSIGHT '{id}' ON people"));
    let text = o.extra["evidence"].to_string();
    let key = db.run("EVIDENCE STATUS").extra["evidence"]["public_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let pk = b64::decode(&key).unwrap();
    let r = bundle::verify(&bundle::parse(&text, 1 << 20).unwrap(), &pk).unwrap();
    assert_eq!(
        (r.level.as_str(), r.scope.as_str()),
        ("L2d", "derived-committed")
    );
    let forged = text.replacen(rows[0]["subject"].as_str().unwrap(), "forged", 1);
    assert!(bundle::verify(&bundle::parse(&forged, 1 << 20).unwrap(), &pk).is_err());
    assert_eq!(
        db.code("PROVE INSIGHT 'nope' ON people"),
        "DRV-RULE-NOT-FOUND"
    );
    assert_eq!(db.run("EVIDENCE CHECK").counts["divergences"], 0);
    db.session.role = fouralldb_core::fql::Role::Read;
    assert_eq!(
        db.code(&format!("PROVE INSIGHT '{id}' ON people")),
        "AUTH-FORBIDDEN"
    );
}

// @id TEST-INT-disc-035 @fr FR-109 @type INTEGRATION
#[test]
fn a_rare_combination_is_reported_far_below_chance() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION rare");
    for i in 0..90usize {
        let mut tags = vec![format!("p{}", i % 12), format!("p{}", (i + 5) % 12)];
        if i < 17 {
            tags.push("x".into());
        }
        if (74..90).contains(&i) || i == 0 {
            tags.push("y".into());
        }
        db.run_with(
            "INSERT INTO rare DOC $d NOTE 'n'",
            json!({"d": {"title": format!("r{i}"), "tags": tags}}),
            None,
        );
    }
    let a = discover(&mut db, "DISCOVER ON rare KIND anomaly");
    assert!(
        a.first()
            .is_some_and(|r| r["subject"] == json!("x ~ y") && r["score"].as_f64().unwrap() < 0.0),
        "{a:#?}"
    );
}

// @id TEST-INT-disc-036 @fr FR-109 @type INTEGRATION
#[test]
fn a_value_that_suddenly_becomes_common_is_a_burst() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION stream");
    for i in 0..50usize {
        let mut tags = vec![format!("q{}", i % 10), format!("q{}", (i + 3) % 10)];
        if i == 5 || i == 15 || i == 27 {
            tags.push("v".into());
        }
        if i >= 40 && i % 2 == 0 {
            tags.push("v".into());
        }
        db.run_with(
            "INSERT INTO stream DOC $d NOTE 'n'",
            json!({"d": {"title": format!("s{i}"), "tags": tags}}),
            None,
        );
    }
    let b = discover(&mut db, "DISCOVER ON stream KIND burst");
    assert!(
        b.iter()
            .any(|r| r["subject"] == json!("v") && r["support"].as_u64().unwrap() == 5),
        "{b:#?}"
    );
}
