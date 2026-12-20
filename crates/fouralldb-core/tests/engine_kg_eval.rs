// SPDX-License-Identifier: AGPL-3.0-only
//! Golden evaluation of the note graph (FR-140): precision/recall thresholds, hard checks,
//! determinism and the frozen snapshot.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

mod common;
use common::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

const CORPUS: &str = include_str!("data/kg_golden/corpus.json");
const EXPECTED: &str = include_str!("data/kg_golden/expected.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Metric {
    precision: f64,
    recall: f64,
    f1: f64,
    tp: u64,
    fp: u64,
    #[serde(rename = "fn")]
    fn_: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Report {
    version: u32,
    mentions: Metric,
    is_a: Metric,
    aliases: Metric,
    related: Metric,
    review: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct GraphDigest {
    nodes: Vec<String>,
    rels: Vec<String>,
}

struct Eval {
    report: Report,
    digest: GraphDigest,
    second_report: Report,
    second_digest: GraphDigest,
    violations: u64,
    forbidden_hits: Vec<String>,
    hub_related: Vec<String>,
    review_rows: Vec<Value>,
    graph_text: String,
}

fn norm_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.into(), b.into())
    } else {
        (b.into(), a.into())
    }
}

fn metric(tp: u64, fp: u64, fn_: u64) -> Metric {
    let p = if tp + fp == 0 {
        0.0
    } else {
        tp as f64 / (tp + fp) as f64
    };
    let r = if tp + fn_ == 0 {
        0.0
    } else {
        tp as f64 / (tp + fn_) as f64
    };
    let f1 = if p + r == 0.0 {
        0.0
    } else {
        2.0 * p * r / (p + r)
    };
    let r4 = |x: f64| (x * 10_000.0).round() / 10_000.0;
    Metric {
        precision: r4(p),
        recall: r4(r),
        f1: r4(f1),
        tp,
        fp,
        fn_,
    }
}

fn run_once(doc: &Value) -> Eval {
    let records = doc["records"].as_array().unwrap();
    let mut db = TestDb::new();
    db.run("CREATE COLLECTION kg_eval");
    let mut params = serde_json::Map::new();
    let mut parts = Vec::new();
    for (i, r) in records.iter().enumerate() {
        params.insert(
            format!("d{i}"),
            json!({"title": r["id"], "lang": r["lang"]}),
        );
        params.insert(format!("n{i}"), r["note"].clone());
        parts.push(format!("DOC $d{i} NOTE $n{i}"));
    }
    let q = format!("INSERT INTO kg_eval {}", parts.join(", "));
    let ids = db.run_with(&q, Value::Object(params), None).ids;
    let mut by_uuid: BTreeMap<String, String> = BTreeMap::new();
    for (r, id) in records.iter().zip(&ids) {
        by_uuid.insert(id.clone(), r["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(by_uuid.len(), records.len());
    db.run("DERIVE REBUILD kg_eval");
    db.run("REGENERATE GRAPH ON kg_eval");

    // System tables: node ids -> concept keys, relationships with owners.
    let nodes_out = db.run("FIND NODES");
    let mut key_of: BTreeMap<u64, String> = BTreeMap::new();
    let mut concept_keys: BTreeSet<String> = BTreeSet::new();
    let mut digest_nodes: Vec<String> = Vec::new();
    for row in &nodes_out.rows {
        let id = row["id"].as_u64().unwrap_or(0);
        let labels: Vec<String> = row["labels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if labels.iter().any(|l| l == "Concept")
            && let Some(k) = row["p"]["key"].as_str()
        {
            key_of.insert(id, k.to_owned());
            concept_keys.insert(k.to_owned());
        }
        let mut l = labels.clone();
        l.sort();
        let mut props = row["p"].clone();
        if let Some(o) = props.as_object_mut() {
            o.remove("_id");
            o.remove("collection");
            o.remove("_graph");
            o.remove("_graph_rules");
        }
        digest_nodes.push(format!("{l:?}:{props}"));
    }
    digest_nodes.sort();

    let rels_out = db.run("FIND RELATIONSHIPS");
    let mut dig_rels: Vec<String> = Vec::new();
    let mut pred_mentions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pred_is_a: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut pred_related: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut pred_aliases: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut hub_related = Vec::new();
    let hubs: BTreeSet<String> = records
        .iter()
        .filter_map(|r| r.get("hub").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for row in &rels_out.rows {
        let owner = row["owner"].as_str().and_then(|o| by_uuid.get(o).cloned());
        let from_id = row["from"].as_u64().unwrap_or(0);
        let to_id = row["to"].as_u64().unwrap_or(0);
        let from = key_of
            .get(&from_id)
            .cloned()
            .unwrap_or_else(|| format!("#{from_id}"));
        let to = key_of
            .get(&to_id)
            .cloned()
            .unwrap_or_else(|| format!("#{to_id}"));
        let typ = row["type"].as_str().unwrap_or("");
        let owner_label = owner.clone().unwrap_or_else(|| "?".into());
        dig_rels.push(format!("{typ}|{owner_label}|{from}|{to}|{}", row["p"]));
        let Some(owner) = owner else { continue };
        match typ {
            "MENTIONS" => {
                pred_mentions.entry(owner).or_default().insert(to.clone());
            }
            "IS_A" => {
                pred_is_a
                    .entry(owner)
                    .or_default()
                    .insert((from.clone(), to.clone()));
            }
            "RELATED_TO" => {
                let p = norm_pair(&from, &to);
                if hubs.contains(&p.0) || hubs.contains(&p.1) {
                    hub_related.push(format!("{}|{}", p.0, p.1));
                }
                pred_related.entry(owner).or_default().insert(p);
            }
            "ALIAS_OF" => {
                pred_aliases
                    .entry(owner)
                    .or_default()
                    .insert(norm_pair(&from, &to));
            }
            _ => {}
        }
    }
    dig_rels.sort();
    let digest = GraphDigest {
        nodes: digest_nodes,
        rels: dig_rels,
    };

    // Expected labels per record.
    let mut exp_mentions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut exp_is_a: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut exp_related: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut exp_aliases: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for r in records {
        let id = r["id"].as_str().unwrap().to_owned();
        exp_mentions.insert(
            id.clone(),
            r["mentions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect(),
        );
        let mut set = BTreeSet::new();
        for p in r["is_a"].as_array().unwrap() {
            let a = p[0].as_str().unwrap().to_owned();
            let b = p[1].as_str().unwrap().to_owned();
            set.insert((a, b));
        }
        exp_is_a.insert(id.clone(), set);
        let mut set = BTreeSet::new();
        for p in r["related"].as_array().unwrap() {
            let a = p[0].as_str().unwrap();
            let b = p[1].as_str().unwrap();
            set.insert(norm_pair(a, b));
        }
        exp_related.insert(id.clone(), set);
        let mut set = BTreeSet::new();
        for p in r["aliases"].as_array().unwrap() {
            let a = p[0].as_str().unwrap();
            let b = p[1].as_str().unwrap();
            set.insert(norm_pair(a, b));
        }
        exp_aliases.insert(id, set);
    }
    let counts = |pred: &BTreeMap<String, BTreeSet<String>>,
                  exp: &BTreeMap<String, BTreeSet<String>>|
     -> (u64, u64, u64) {
        let (mut tp, mut fp, mut fn_) = (0u64, 0u64, 0u64);
        let keys: BTreeSet<&String> = pred.keys().chain(exp.keys()).collect();
        for k in keys {
            let p = pred.get(k).cloned().unwrap_or_default();
            let e = exp.get(k).cloned().unwrap_or_default();
            tp += p.intersection(&e).count() as u64;
            fp += p.difference(&e).count() as u64;
            fn_ += e.difference(&p).count() as u64;
        }
        (tp, fp, fn_)
    };
    let counts_pairs = |pred: &BTreeMap<String, BTreeSet<(String, String)>>,
                        exp: &BTreeMap<String, BTreeSet<(String, String)>>|
     -> (u64, u64, u64) {
        let (mut tp, mut fp, mut fn_) = (0u64, 0u64, 0u64);
        let keys: BTreeSet<&String> = pred.keys().chain(exp.keys()).collect();
        for k in keys {
            let p = pred.get(k).cloned().unwrap_or_default();
            let e = exp.get(k).cloned().unwrap_or_default();
            tp += p.intersection(&e).count() as u64;
            fp += p.difference(&e).count() as u64;
            fn_ += e.difference(&p).count() as u64;
        }
        (tp, fp, fn_)
    };
    if std::env::var("KG_EVAL_DUMP").is_ok() {
        for (name, pred_m, exp_m) in [("MENTIONS", &pred_mentions, &exp_mentions)] {
            let keys: BTreeSet<&String> = pred_m.keys().chain(exp_m.keys()).collect();
            for k in keys {
                let p = pred_m.get(k).cloned().unwrap_or_default();
                let e = exp_m.get(k).cloned().unwrap_or_default();
                let fp: Vec<_> = p.difference(&e).collect();
                let fn_: Vec<_> = e.difference(&p).collect();
                if !fp.is_empty() || !fn_.is_empty() {
                    eprintln!("{name} {k} FP={fp:?} FN={fn_:?}");
                }
            }
        }
        for (name, pred_p, exp_p) in [
            ("ISA", &pred_is_a, &exp_is_a),
            ("ALIAS", &pred_aliases, &exp_aliases),
            ("REL", &pred_related, &exp_related),
        ] {
            let keys: BTreeSet<&String> = pred_p.keys().chain(exp_p.keys()).collect();
            for k in keys {
                let p = pred_p.get(k).cloned().unwrap_or_default();
                let e = exp_p.get(k).cloned().unwrap_or_default();
                let fp: Vec<_> = p.difference(&e).collect();
                let fn_: Vec<_> = e.difference(&p).collect();
                if !fp.is_empty() || !fn_.is_empty() {
                    eprintln!("{name} {k} FP={fp:?} FN={fn_:?}");
                }
            }
        }
    }
    let (m_tp, m_fp, m_fn) = counts(&pred_mentions, &exp_mentions);
    let (i_tp, i_fp, i_fn) = counts_pairs(&pred_is_a, &exp_is_a);
    let (a_tp, a_fp, a_fn) = counts_pairs(&pred_aliases, &exp_aliases);
    let (r_tp, r_fp, r_fn) = counts_pairs(&pred_related, &exp_related);
    let mut review: Vec<String> = BTreeSet::new().into_iter().collect();
    let review_rows: Vec<Value> = db
        .run("CHECK GRAPH ON kg_eval KIND review")
        .rows
        .into_iter()
        .map(Value::Object)
        .collect();
    for row in &review_rows {
        if let Some(s) = row["subject"].as_str() {
            review.push(s.to_owned());
        }
    }
    review.sort();
    let report = Report {
        version: 1,
        mentions: metric(m_tp, m_fp, m_fn),
        is_a: metric(i_tp, i_fp, i_fn),
        aliases: metric(a_tp, a_fp, a_fn),
        related: metric(r_tp, r_fp, r_fn),
        review,
    };
    let violations = db.run("CHECK GRAPH ON kg_eval KIND violations").counts["violations"];
    let mut forbidden_hits = Vec::new();
    let graph_text = format!("{nodes_out:?} {rels_out:?}");
    for r in records {
        for f in r["forbidden"].as_array().into_iter().flatten() {
            let f = f.as_str().unwrap();
            if concept_keys.contains(f) || pred_mentions.values().any(|s| s.contains(f)) {
                forbidden_hits.push(format!("key:{f}"));
            }
            if (f.len() >= 8
                && f.chars()
                    .any(|c| c.is_ascii_digit() || c == '-' || c == '_'))
                && graph_text.contains(f)
            {
                forbidden_hits.push(format!("value:{f}"));
            }
        }
    }
    Eval {
        report,
        digest,
        second_report: Report {
            version: 0,
            mentions: metric(0, 0, 0),
            is_a: metric(0, 0, 0),
            aliases: metric(0, 0, 0),
            related: metric(0, 0, 0),
            review: vec![],
        },
        second_digest: GraphDigest {
            nodes: vec![],
            rels: vec![],
        },
        violations,
        forbidden_hits,
        hub_related,
        review_rows,
        graph_text,
    }
}

fn eval() -> &'static Eval {
    static CELL: OnceLock<Eval> = OnceLock::new();
    CELL.get_or_init(|| {
        let doc: Value = serde_json::from_str(CORPUS).unwrap();
        let mut first = run_once(&doc);
        let second = run_once(&doc);
        first.second_report = second.report.clone();
        first.second_digest = second.digest.clone();
        if std::env::var("KG_EVAL_DUMP").is_ok() {
            eprintln!(
                "REPORT={}",
                serde_json::to_string_pretty(&first.report).unwrap()
            );
            eprintln!("DIGEST_EQUAL={}", first.digest == first.second_digest);
            eprintln!("FORBIDDEN={:?}", first.forbidden_hits);
            eprintln!("HUB={:?}", first.hub_related);
            eprintln!("VIOLATIONS={}", first.violations);
            eprintln!("REVIEW={:?}", first.review_rows);
        }
        first
    })
}

// @id TEST-EVAL-kg-001 @fr FR-140 @type EVAL
#[test]
fn mentions_precision_and_recall_meet_thresholds() {
    let m = &eval().report.mentions;
    assert!(m.precision >= 0.90, "{m:?}");
    assert!(m.recall >= 0.70, "{m:?}");
}

// @id TEST-EVAL-kg-002 @fr FR-140 @type EVAL
#[test]
fn is_a_precision_and_recall_meet_thresholds() {
    let m = &eval().report.is_a;
    assert!(m.precision >= 0.95, "{m:?}");
    assert!(m.recall >= 0.60, "{m:?}");
}

// @id TEST-EVAL-kg-003 @fr FR-140 @type EVAL
#[test]
fn aliases_meet_thresholds_and_difficult_pairs_go_to_review() {
    let m = &eval().report.aliases;
    assert!(m.precision >= 0.95, "{m:?}");
    assert!(m.recall >= 0.70, "{m:?}");
    let subjects: Vec<&str> = eval()
        .review_rows
        .iter()
        .filter_map(|r| r["subject"].as_str())
        .collect();
    assert!(
        subjects
            .iter()
            .any(|s| s.contains("x b") && s.contains("x c")),
        "{subjects:?}"
    );
}

// @id TEST-EVAL-kg-004 @fr FR-140 @type EVAL
#[test]
fn related_to_precision_meets_threshold_and_hub_pairs_are_absent() {
    let m = &eval().report.related;
    assert!(m.precision >= 0.85, "{m:?}");
    assert!(eval().hub_related.is_empty(), "{:?}", eval().hub_related);
}

// @id TEST-EVAL-kg-005 @fr FR-140 @type EVAL
#[test]
fn forbidden_keys_are_absent_and_ontology_has_zero_violations() {
    let e = eval();
    assert!(e.forbidden_hits.is_empty(), "{:?}", e.forbidden_hits);
    assert_eq!(e.violations, 0);
    assert!(
        !e.graph_text.contains("ghp_"),
        "secret leaked into the graph"
    );
}

// @id TEST-EVAL-kg-006 @fr FR-140 @type EVAL
#[test]
fn determinism_and_snapshot_match_expected_json() {
    let e = eval();
    assert_eq!(
        e.digest, e.second_digest,
        "two runs must project the same graph"
    );
    assert_eq!(
        e.report, e.second_report,
        "two runs must give the same metrics"
    );
    let expected: Report = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(e.report, expected, "expected.json snapshot changed");
}
