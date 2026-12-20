// SPDX-License-Identifier: AGPL-3.0-only
//! Generated note graph (ADR-0050, FR-133..FR-140): mentions, hyponymy, co-occurrence, aliases,
//! validation commands and regeneration.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use fouralldb_core::engine::{DeriveMode, EngineConfig};
use fouralldb_core::fql::Role;
use redb::ReadableTable;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const EXAMPLE: &str =
    "A capivara é um mamífero. O mamífero, como a capivara e a lontra, vive na América do Sul.";

fn graph_of(db: &mut TestDb, coll: &str, id: &str) -> Value {
    db.run(&format!("GET FROM {coll} ID '{id}' VERBOSITY full"))
        .rows[0]["graph"]
        .clone()
}

fn rels(g: &Value, kind: &str) -> Vec<Value> {
    g["relationships"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["type"] == json!(kind))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn concept_keys(g: &Value) -> Vec<String> {
    let mut out: Vec<String> = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "Concept")
        })
        .filter_map(|n| n["properties"]["key"].as_str().map(str::to_owned))
        .collect();
    out.sort();
    out
}

fn project_graph(g: &Value) -> Value {
    let mut identity: BTreeMap<u64, String> = BTreeMap::new();
    let mut nodes: Vec<Value> = Vec::new();
    for n in g["nodes"].as_array().unwrap() {
        let mut labels: Vec<String> = n["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_owned())
            .collect();
        labels.sort();
        let mut props = n["properties"].clone();
        if let Some(o) = props.as_object_mut() {
            o.remove("_id");
            o.remove("collection");
            o.remove("_graph");
            o.remove("_graph_rules");
        }
        let sig = format!("{labels:?}:{props}");
        if let Some(id) = n["id"].as_u64() {
            identity.insert(id, sig.clone());
        }
        nodes.push(json!({"labels": labels, "props": props}));
    }
    nodes.sort_by_key(|v| v.to_string());
    let mut rels: Vec<Value> = g["relationships"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let from = r["from"]
                .as_u64()
                .and_then(|id| identity.get(&id).cloned())
                .unwrap_or_default();
            let to = r["to"]
                .as_u64()
                .and_then(|id| identity.get(&id).cloned())
                .unwrap_or_default();
            json!({"type": r["type"], "props": r["properties"], "from": from, "to": to})
        })
        .collect();
    rels.sort_by_key(|v| v.to_string());
    json!({"nodes": nodes, "rels": rels})
}

fn cypher_keys(db: &mut TestDb, rel: &str) -> Vec<String> {
    let mut out: Vec<String> = db
        .run(&format!(
            "CYPHER 'MATCH (a:Concept)-[:{rel}]->(b:Concept) RETURN a.key AS a, b.key AS b'"
        ))
        .rows
        .iter()
        .map(|r| {
            format!(
                "{}>{}",
                r["a"].as_str().unwrap_or(""),
                r["b"].as_str().unwrap_or("")
            )
        })
        .collect();
    out.sort();
    out
}

fn insert_many(db: &mut TestDb, coll: &str, notes: &[String]) -> Vec<String> {
    let mut params = serde_json::Map::new();
    let mut parts = Vec::new();
    for (i, n) in notes.iter().enumerate() {
        params.insert(format!("d{i}"), json!({"title": format!("R{i}")}));
        params.insert(format!("n{i}"), json!(n));
        parts.push(format!("DOC $d{i} NOTE $n{i}"));
    }
    let q = format!("INSERT INTO {coll} {}", parts.join(", "));
    db.run_with(&q, Value::Object(params), None).ids
}

// @id TEST-INT-kg-001 @fr FR-135 @type INTEGRATION
#[test]
fn first_record_gets_mentions_is_a_language_and_rules_two() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let id = db
        .run(&format!(
            "INSERT INTO notas DOC {{\"title\": \"Capivaras\"}} NOTE '{EXAMPLE}'"
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut db, "notas", &id);
    assert_eq!(rels(&g, "MENTIONS").len(), 4, "{g}");
    assert_eq!(rels(&g, "IS_A").len(), 2, "{g}");
    assert_eq!(rels(&g, "IN_LANGUAGE").len(), 1, "{g}");
    assert_eq!(
        concept_keys(&g),
        ["america do sul", "capivara", "lontra", "mamifero"]
    );
    assert!(
        g["relationships"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["properties"]["_auto"] == json!(true))
    );
    let anchor = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "Record")
        })
        .unwrap();
    assert_eq!(anchor["properties"]["_graph_rules"], json!(2));
    let isa = cypher_keys(&mut db, "IS_A");
    assert_eq!(isa, ["capivara>mamifero", "lontra>mamifero"], "{isa:?}");
}

// @id TEST-INT-kg-002 @fr FR-135 @type INTEGRATION
#[test]
fn english_and_portuguese_notes_produce_the_same_structure_without_translation() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let en = db
        .run(r#"INSERT INTO notas DOC {"title": "EN"} NOTE "The cat is a mammal. The mammal, such as the cat and the otter, lives here.""#)
        .ids[0]
        .clone();
    let pt = db
        .run(r#"INSERT INTO notas DOC {"title": "PT"} NOTE "O gato é um mamífero. O mamífero, como o gato e a lontra, vive com uma família.""#)
        .ids[0]
        .clone();
    let shape = |g: &Value| {
        let mut nodes: BTreeMap<String, usize> = BTreeMap::new();
        for n in g["nodes"].as_array().unwrap() {
            for l in n["labels"].as_array().unwrap() {
                *nodes.entry(l.as_str().unwrap().to_owned()).or_default() += 1;
            }
        }
        let rels: BTreeMap<String, usize> =
            g["relationships"]
                .as_array()
                .unwrap()
                .iter()
                .fold(BTreeMap::new(), |mut m, r| {
                    *m.entry(r["type"].as_str().unwrap().to_owned()).or_default() += 1;
                    m
                });
        (nodes, rels)
    };
    let ge = graph_of(&mut db, "notas", &en);
    let gp = graph_of(&mut db, "notas", &pt);
    let se = shape(&ge);
    let sp = shape(&gp);
    assert_eq!(se.1, sp.1, "{se:?} vs {sp:?}");
    // Same labels/types; only values (keys and language code) differ.
    assert_eq!(se.1["MENTIONS"], 3, "{se:?}");
    assert_eq!(se.1["IS_A"], 2, "{se:?}");
    assert_eq!(se.1["IN_LANGUAGE"], 1, "{se:?}");
}

// @id TEST-INT-kg-003 @fr FR-104 @type INTEGRATION
#[test]
fn complement_dedupes_declared_keys_and_no_auto_turns_everything_off() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let id = db
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'
               GRAPH $$ SET self:Livro MERGE (e:Entity {{key: 'capivara'}}) CREATE (self)-[:HAS_TAGS]->(e) $$"#
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut db, "notas", &id);
    // The declared key suppresses the note mention of capivara and the IS_A that needs it.
    assert!(!concept_keys(&g).contains(&"capivara".to_owned()), "{g}");
    assert_eq!(rels(&g, "MENTIONS").len(), 3, "{g}");
    assert!(
        rels(&g, "HAS_TAGS").len() == 1,
        "user relation not repeated: {g}"
    );
    let anchor = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "Record")
        })
        .unwrap();
    assert!(
        anchor["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "Livro")
    );
    assert!(
        !anchor["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "notas")
    );
    assert_eq!(cypher_keys(&mut db, "IS_A"), ["lontra>mamifero"]);
    // NO AUTO turns the whole generated graph off.
    let off = db
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "N"}} NOTE '{EXAMPLE}' GRAPH $$ SET self:Livro $$ NO AUTO"#
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut db, "notas", &off);
    assert_eq!(g["relationships"].as_array().unwrap().len(), 0, "{g}");
}

// @id TEST-INT-kg-004 @fr FR-105 @type INTEGRATION
#[test]
fn note_update_recomputes_and_removes_orphan_concepts() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let id = db
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'"#
        ))
        .ids[0]
        .clone();
    assert!(concept_keys(&graph_of(&mut db, "notas", &id)).contains(&"capivara".to_owned()));
    db.run(&format!(
        "UPDATE notas ID '{id}' NOTE 'A lontra é um mustelideo.'"
    ));
    let g = graph_of(&mut db, "notas", &id);
    assert_eq!(concept_keys(&g), ["lontra", "mustelideo"], "{g}");
    assert_eq!(rels(&g, "IS_A").len(), 1, "{g}");
    let anchor = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "Record")
        })
        .unwrap();
    assert_eq!(anchor["properties"]["_graph_rules"], json!(2));
    let all = db.run("CYPHER 'MATCH (c:Concept) RETURN c.key AS k'").rows;
    let keys: Vec<&str> = all.iter().filter_map(|r| r["k"].as_str()).collect();
    assert!(
        !keys.contains(&"capivara") && !keys.contains(&"mamifero"),
        "{keys:?}"
    );
    // DOC update keeps the note graph and does not create duplicates.
    db.run(&format!("UPDATE notas ID '{id}' SET DOC.title = 'Outro'"));
    assert_eq!(
        concept_keys(&graph_of(&mut db, "notas", &id)),
        ["lontra", "mustelideo"]
    );
}

// @id TEST-INT-kg-005 @fr FR-106 @type INTEGRATION
#[test]
fn secret_values_and_quarantined_fields_never_become_nodes() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let fake = format!("ghp_{}", "a1B2".repeat(9));
    let note = format!(r#""{fake}" aparece no texto."#);
    let id = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "S"}, "n": note}),
            None,
        )
        .ids[0]
        .clone();
    let text = graph_of(&mut db, "notas", &id).to_string();
    assert!(!text.contains("ghp_"), "{text}");
    // Quarantine by field path: two credential writes close the path for the generated graph.
    let insert = |db: &mut TestDb, v: String, n: &str| {
        db.run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "Q", "editora": v}, "n": n}),
            None,
        )
        .ids[0]
            .clone()
    };
    insert(&mut db, fake.clone(), "Livro comum.");
    insert(&mut db, fake, "Livro comum.");
    let clean = insert(&mut db, "Editora Azul".into(), "Livro comum.");
    let g = graph_of(&mut db, "notas", &clean);
    assert!(rels(&g, "HAS_EDITORA").is_empty(), "{g}");
    assert!(
        !concept_keys(&g).contains(&"editora azul".to_owned()),
        "{g}"
    );
    let rows = db.run("SHOW SECRETS ON notas").rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "editora");
    assert!(!format!("{rows:?}").contains("ghp_"));
}

// @id TEST-INT-kg-006 @fr FR-103 @type INTEGRATION
#[test]
fn graph_write_never_alters_generated_note_elements_and_concept_is_reserved() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    db.run(&format!(
        r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'"#
    ));
    let before = cypher_keys(&mut db, "IS_A");
    assert_eq!(
        db.code("GRAPH WRITE $$ CREATE (:Concept {key: 'x'}) $$ EXPECT 1"),
        "4QL-VALUE"
    );
    assert_eq!(
        db.code("GRAPH WRITE $$ MATCH (c:Concept) DETACH DELETE c $$"),
        "GRF-FORBIDDEN"
    );
    assert_eq!(
        db.code(
            "GRAPH WRITE $$ MATCH (c:Concept {key: 'capivara'}) SET c.key = 'x' $$ EXPECT 1 FORCE"
        ),
        "GRF-FORBIDDEN"
    );
    assert_eq!(cypher_keys(&mut db, "IS_A"), before);
    assert_eq!(
        db.run("CYPHER 'MATCH (c:Concept) RETURN count(c) AS n'")
            .rows[0]["n"],
        4
    );
}

// @id TEST-INT-kg-008 @fr FR-133 @type INTEGRATION
#[test]
fn two_databases_produce_the_same_projected_graph() {
    fn project(db: &mut TestDb) -> Value {
        db.run("CREATE COLLECTION notas");
        let id = db
            .run(&format!(
                r#"INSERT INTO notas DOC {{"title": "Capivaras"}} NOTE '{EXAMPLE}'"#
            ))
            .ids[0]
            .clone();
        let g = graph_of(db, "notas", &id);
        let mut nodes: Vec<Value> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| json!({
                "labels": { "sort": n["labels"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_owned()).collect::<Vec<_>>() },
                "key": n["properties"]["key"],
                "kind": n["properties"]["kind"],
            }))
            .collect();
        nodes.sort_by_key(|v| v.to_string());
        let mut rels: Vec<Value> = g["relationships"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| json!({"type": r["type"], "props": r["properties"]}))
            .collect();
        rels.sort_by_key(|v| v.to_string());
        json!({"nodes": nodes, "rels": rels})
    }
    assert_eq!(project(&mut TestDb::new()), project(&mut TestDb::new()));
}

const ALIAS_WORDS: [(&str, &str); 9] = [
    ("Zebra", "Listra"),
    ("Mapa", "Atlas"),
    ("Livro", "Conto"),
    ("Pedra", "Rocha"),
    ("Nuvem", "Neblina"),
    ("Fogo", "Chama"),
    ("Terra", "Planeta"),
    ("Rio", "Corrente"),
    ("Sol", "Estrela"),
];

fn corpus_20() -> Vec<String> {
    let mut notes: Vec<String> = Vec::new();
    for (canonical, alias) in ALIAS_WORDS {
        notes.push(format!("O {canonical} also known as {alias}, aparece."));
    }
    for i in 1..=9 {
        notes.push(format!("O Filler{i} aparece."));
    }
    notes.push("O H0, H1, H2, H3, H4, H5, H6.".into());
    notes.push("O H0, H1, H2, H3, H4, H5, H6.".into());
    notes
}

fn mature_20(db: &mut TestDb) -> Vec<String> {
    db.run("CREATE COLLECTION notas");
    let ids = insert_many(db, "notas", &corpus_20());
    db.engine.derive_step(256).unwrap();
    ids
}

// @id TEST-INT-kg-007 @fr FR-135 @type INTEGRATION
#[test]
fn long_note_respects_every_cap_and_is_deterministic() {
    let mut db = TestDb::new();
    mature_20(&mut db);
    let mut note = String::new();
    for i in 0..17 {
        note.push_str(&format!("A h{i} é um topo. "));
    }
    note.push_str("O H0, H1, H2, H3, H4, H5, H6. O ");
    for (i, (canonical, _)) in ALIAS_WORDS.iter().enumerate() {
        if i > 0 {
            note.push_str(", ");
        }
        note.push_str(canonical);
    }
    note.push_str(" aparecem. ");
    for i in 1..=20 {
        if i > 1 {
            note.push_str(", ");
        }
        note.push_str(&format!("Extra{i:02}"));
    }
    note.push('.');
    let id = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "Longa"}, "n": note}),
            None,
        )
        .ids[0]
        .clone();
    let g = graph_of(&mut db, "notas", &id);
    assert_eq!(rels(&g, "MENTIONS").len(), 32, "mentions cap");
    assert_eq!(rels(&g, "IS_A").len(), 16, "IS_A cap");
    assert_eq!(rels(&g, "RELATED_TO").len(), 16, "RELATED_TO cap");
    assert_eq!(rels(&g, "ALIAS_OF").len(), 8, "ALIAS_OF cap");
    let before = project_graph(&g);
    // Rewriting applies the learned state to older records but leaves this record unchanged
    // (node and relationship ids may be reallocated; the graph itself is the same).
    db.run("REGENERATE GRAPH ON notas");
    assert_eq!(project_graph(&graph_of(&mut db, "notas", &id)), before);
    assert_eq!(db.run("REGENERATE GRAPH ON notas").counts["regenerated"], 0);
}

// @id TEST-INT-kg-010 @fr FR-136 @type INTEGRATION
#[test]
fn maturation_at_20_and_doubling_learns_patterns_cooccurrence_and_aliases() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let mut notes: Vec<String> = vec![
        "A capivara é um mamífero.".into(),
        "A capivara é um mamífero.".into(),
        "A lontra é um mustelideo.".into(),
        "A lontra é um mustelideo.".into(),
        "O Alfa e o Beta se encontram.".into(),
        "O Alfa e o Beta se encontram.".into(),
        "O Canonico also known as AliasUm aparece aqui.".into(),
        "O Canonico aparece.".into(),
    ];
    for i in 0..12 {
        notes.push(format!("O Preenchimento{i} aparece."));
    }
    insert_many(&mut db, "notas", &notes);
    let first = db
        .run("FIND IN notas WHERE DOC.title = 'R0' RETURN ID")
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = graph_of(&mut db, "notas", &first);
    assert_eq!(
        db.engine.derive_step(256).unwrap(),
        0,
        "empty queue still matures"
    );
    assert_eq!(
        graph_of(&mut db, "notas", &first),
        before,
        "maturation touches no record"
    );
    let probe = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "Probe"}, "n": "A arara é um psitacideo. O Alfa e o Beta se encontram. O AliasUm aparece."}),
            None,
        )
        .ids[0]
        .clone();
    let g = graph_of(&mut db, "notas", &probe);
    assert_eq!(rels(&g, "RELATED_TO").len(), 1, "{g}");
    assert_eq!(rels(&g, "ALIAS_OF").len(), 1, "{g}");
    let isa = &rels(&g, "IS_A")[0];
    assert!(
        isa["properties"]["pattern"]
            .as_str()
            .unwrap()
            .starts_with("boot:"),
        "{isa}"
    );
    let related = db
        .run("CYPHER 'MATCH (a:Concept)-[:RELATED_TO]->(b:Concept) RETURN a.key AS a, b.key AS b'")
        .rows;
    let pair = format!(
        "{}>{}",
        related[0]["a"].as_str().unwrap(),
        related[0]["b"].as_str().unwrap()
    );
    assert_eq!(pair, "alfa>beta");
    let alias = db
        .run("CYPHER 'MATCH (a:Concept)-[:ALIAS_OF]->(b:Concept) RETURN a.key AS a, b.key AS b'")
        .rows;
    assert_eq!(alias[0]["b"], "canonico", "{alias:?}");
    // Doubling: 20 more records triggers a second maturation with the new pair gama/delta.
    let mut more: Vec<String> = vec![
        "O Gama e o Delta se encontram.".into(),
        "O Gama e o Delta se encontram.".into(),
    ];
    for i in 0..17 {
        more.push(format!("O Extra{i} aparece."));
    }
    insert_many(&mut db, "notas", &more);
    db.engine.derive_step(256).unwrap();
    let probe2 = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "Probe2"}, "n": "O Gama e o Delta se encontram."}),
            None,
        )
        .ids[0]
        .clone();
    assert_eq!(
        rels(&graph_of(&mut db, "notas", &probe2), "RELATED_TO").len(),
        1
    );
}

// @id TEST-INT-kg-011 @fr FR-137 @type INTEGRATION
#[test]
fn derive_off_does_not_learn_suggest_learns_and_rebuild_rebuilds() {
    let mut off = TestDb::with_config(EngineConfig {
        workers: 2,
        derive: DeriveMode::Off,
        ..EngineConfig::default()
    });
    off.run("CREATE COLLECTION notas");
    let id = off
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "X"}} NOTE '{EXAMPLE}'"#
        ))
        .ids[0]
        .clone();
    let g = graph_of(&mut off, "notas", &id);
    assert!(
        rels(&g, "MENTIONS").is_empty(),
        "derive off disables kg::plan: {g}"
    );
    assert_eq!(off.engine.derive_step(10).unwrap(), 0);
    assert_eq!(off.code("DERIVE REBUILD notas"), "DRV-DISABLED");

    let mut db = TestDb::new();
    mature_20(&mut db);
    let probe = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "P"}, "n": "O H0, H1, H2, H3, H4, H5, H6."}),
            None,
        )
        .ids[0]
        .clone();
    assert!(!rels(&graph_of(&mut db, "notas", &probe), "RELATED_TO").is_empty());
    let leaves = db.run("EVIDENCE STATUS").counts["leaves"];
    let out = db.run("DERIVE REBUILD notas");
    assert_eq!(out.counts["rebuilt"], 1);
    assert_eq!(
        db.run("EVIDENCE STATUS").counts["leaves"],
        leaves,
        "cache only"
    );
    let probe2 = db
        .run_with(
            "INSERT INTO notas DOC $d NOTE $n",
            json!({"d": {"title": "P2"}, "n": "O H0, H1, H2, H3, H4, H5, H6."}),
            None,
        )
        .ids[0]
        .clone();
    assert_eq!(
        rels(&graph_of(&mut db, "notas", &probe2), "RELATED_TO").len(),
        16
    );
}

// @id TEST-INT-kg-012 @fr FR-135 @type INTEGRATION
#[test]
fn regenerate_graph_applies_learning_to_old_records_and_only_changes_those() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let notes = corpus_20();
    let ids = insert_many(&mut db, "notas", &notes);
    let old_alias_graph = graph_of(&mut db, "notas", &ids[0]);
    assert!(rels(&old_alias_graph, "ALIAS_OF").is_empty());
    db.engine.derive_step(256).unwrap();
    let first_regenerate = db.run("REGENERATE GRAPH ON notas");
    assert!(
        first_regenerate.counts["regenerated"] >= 18,
        "{first_regenerate:?}"
    );
    assert_eq!(db.run("REGENERATE GRAPH ON notas").counts["regenerated"], 0);
    let g = graph_of(&mut db, "notas", &ids[0]);
    assert_eq!(rels(&g, "ALIAS_OF").len(), 1, "{g}");
    // Co-occurrence records gained RELATED_TO; seed-free filler records did not.
    let related = db
        .run("CYPHER 'MATCH (a:Concept)-[:RELATED_TO]->(b:Concept) RETURN count(*) AS n'")
        .rows[0]["n"]
        .as_u64()
        .unwrap();
    assert!(related >= 16, "{related}");
    assert_eq!(db.run("EVIDENCE CHECK notas").counts["divergences"], 0);
}

// @id TEST-INT-kg-020 @fr FR-139 @type INTEGRATION
#[test]
fn check_graph_reports_metrics_violations_kinds_roles_languages_and_works_off() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let id = db
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'"#
        ))
        .ids[0]
        .clone();
    let leaves = db.run("EVIDENCE STATUS").counts["leaves"];
    let all = db.run("CHECK GRAPH ON notas");
    assert_eq!(all.columns[0], "id");
    assert_eq!(all.columns.len(), 11);
    let rows = &all.rows;
    assert!(
        rows.iter()
            .any(|r| r["kind"] == "metric" && r["subject"] == "nodes"),
        "{rows:?}"
    );
    let nodes = rows
        .iter()
        .find(|r| r["kind"] == "metric" && r["subject"] == "nodes")
        .unwrap();
    assert!(nodes["score"].as_f64().unwrap() >= 2.0);
    assert_eq!(all.counts["violations"], 0);
    // KIND and TOP narrow the rows.
    let metrics = db.run("CHECK GRAPH ON notas KIND metrics TOP 3");
    assert_eq!(metrics.rows.len(), 3);
    assert!(metrics.rows.iter().all(|r| r["kind"] == "metric"));
    assert_eq!(db.code("CHECK GRAPH ON notas KIND nope"), "4QL-VALUE");
    // Read role and both languages.
    db.session.role = Role::Read;
    db.session.language = Some("en-US".into());
    let en = db.run("CHECK GRAPH ON notas KIND metrics TOP 3");
    db.session.language = Some("pt-BR".into());
    let pt = db.run("CHECK GRAPH ON notas KIND metrics TOP 3");
    assert_eq!(en.rows.len(), pt.rows.len());
    for (a, b) in en.rows.iter().zip(&pt.rows) {
        assert_eq!(a["id"], b["id"]);
        assert_eq!(a["kind"], b["kind"]);
        assert_eq!(a["method"], "kg-check-v1");
        assert_ne!(
            a["explanation"], b["explanation"],
            "explanation is localized"
        );
    }
    db.session.role = Role::Admin;
    assert_eq!(
        db.run("EVIDENCE STATUS").counts["leaves"],
        leaves,
        "read-only"
    );
    // Planted stored-graph violation: rename a Concept key to duplicate another one.
    drop(db.engine);
    let path = db.dir.path().join("db.redb");
    let redb_db = redb::Database::open(&path).unwrap();
    {
        let tx = redb_db.begin_write().unwrap();
        {
            let mut table = tx
                .open_table(redb::TableDefinition::<&[u8], &[u8]>::new("graph_nodes"))
                .unwrap();
            let items: Vec<(Vec<u8>, Vec<u8>)> = table
                .iter()
                .unwrap()
                .filter_map(|r| {
                    r.ok()
                        .map(|(k, v)| (k.value().to_vec(), v.value().to_vec()))
                })
                .collect();
            for (k, v) in items {
                let mut n: Value = serde_json::from_slice(&v).unwrap();
                if n["props"]["key"] == json!("capivara") {
                    n["props"]["key"] = json!("mamifero");
                    table
                        .insert(k.as_slice(), serde_json::to_vec(&n).unwrap().as_slice())
                        .unwrap();
                }
            }
        }
        tx.commit().unwrap();
    }
    drop(redb_db);
    let engine = fouralldb_core::engine::Engine::open(
        db.dir.path(),
        EngineConfig {
            workers: 2,
            ..EngineConfig::default()
        },
    )
    .unwrap();
    let mut db = TestDb {
        dir: db.dir,
        engine,
        session: db.session,
    };
    let v = db.run("CHECK GRAPH ON notas KIND violations");
    assert_eq!(v.counts["violations"], 1);
    assert_eq!(v.rows[0]["state"], "KG-UNIQUE", "{:?}", v.rows);
    // Still works with derive = off (review is empty).
    let mut off = TestDb::with_config(EngineConfig {
        workers: 2,
        derive: DeriveMode::Off,
        ..EngineConfig::default()
    });
    off.run("CREATE COLLECTION notas");
    off.run(&format!(
        r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'"#
    ));
    let c = off.run("CHECK GRAPH ON notas");
    assert!(c.rows.iter().any(|r| r["kind"] == "metric"), "{:?}", c.rows);
    assert!(c.rows.iter().all(|r| r["kind"] != "review"));
    let _ = id;
}

// @id TEST-INT-kg-021 @fr FR-134 @type INTEGRATION
#[test]
fn show_ontology_has_stable_columns_order_and_version_and_fails_on_missing_collection() {
    let mut db = TestDb::new();
    db.books();
    let o = db.run("SHOW ONTOLOGY");
    assert_eq!(
        o.columns,
        [
            "kind",
            "name",
            "from",
            "to",
            "cardinality",
            "flags",
            "version"
        ]
    );
    assert_eq!(o.rows[0]["kind"], "class");
    assert_eq!(o.rows[0]["name"], "Record");
    let mentions = o.rows.iter().find(|r| r["name"] == "MENTIONS").unwrap();
    assert_eq!(mentions["from"], "Record");
    assert_eq!(mentions["to"], "Concept");
    assert_eq!(mentions["cardinality"], 32);
    assert_eq!(mentions["version"], 1);
    let on = db.run("SHOW ONTOLOGY ON books");
    assert_eq!(on.rows, o.rows);
    assert_eq!(db.code("SHOW ONTOLOGY ON nada"), "4QL-COLL-NOT-FOUND");
}

// @id TEST-INT-kg-022 @fr FR-134 @type INTEGRATION
#[test]
fn check_and_ontology_remain_valid_identifiers() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION check");
    db.run("CREATE COLLECTION ontology");
    db.run(r#"INSERT INTO check DOC {"title": "C"} NOTE "A capivara é um mamífero.""#);
    db.run(r#"INSERT INTO ontology DOC {"title": "O"} NOTE "A lontra é um mustelideo.""#);
    assert_eq!(db.run("FIND IN check").rows.len(), 1);
    assert_eq!(db.run("FIND IN ontology").rows.len(), 1);
    assert_eq!(
        db.run("SHOW ONTOLOGY ON ontology").rows.len() as u64,
        o_len()
    );
    let c = db.run("CHECK GRAPH ON check KIND violations");
    assert_eq!(c.counts["violations"], 0);
}

fn o_len() -> u64 {
    use fouralldb_core::engine::kg_len;
    kg_len()
}

// @id TEST-INT-kg-030 @fr FR-113 @type INTEGRATION
#[test]
fn prove_record_payload_has_note_graph_and_export_omits_it_while_import_regenerates() {
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION notas");
    let id = db
        .run(&format!(
            r#"INSERT INTO notas DOC {{"title": "C"}} NOTE '{EXAMPLE}'"#
        ))
        .ids[0]
        .clone();
    let o = db.run(&format!("PROVE RECORD FROM notas ID '{id}' WITH PAYLOAD"));
    let text = serde_json::to_string(&o.extra["evidence"]).unwrap();
    let bundle = fouralldb_evidence::bundle::parse(&text, 1 << 22).unwrap();
    let witness = bundle.proofs[0].witness.as_ref().unwrap();
    let g = witness.graph.to_string();
    assert!(g.contains("MENTIONS") && g.contains("IS_A"), "{g}");
    let dir = tempfile::tempdir().unwrap();
    db.run(&format!("EXPORT notas TO '{}'", dir.path().display()));
    let files: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(files.iter().any(|f| f.contains("records")), "{files:?}");
    for f in std::fs::read_dir(dir.path()).unwrap() {
        let p = f.unwrap().path();
        if p.is_file() {
            let t = std::fs::read_to_string(&p).unwrap_or_default();
            assert!(
                !t.contains("MENTIONS"),
                "export omits generated graph in {p:?}"
            );
            assert!(!t.contains("IS_A"), "export omits generated graph in {p:?}");
        }
    }
    let mut other = TestDb::new();
    other.run(&format!("IMPORT FROM '{}'", dir.path().display()));
    let rows = other.run("FIND IN notas RETURN ID").ids;
    assert_eq!(rows.len(), 1);
    let g = graph_of(&mut other, "notas", &rows[0]);
    assert_eq!(rels(&g, "MENTIONS").len(), 4, "{g}");
    assert_eq!(rels(&g, "IS_A").len(), 2, "{g}");
}
