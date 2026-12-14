// SPDX-License-Identifier: AGPL-3.0-only
//! Elaboration prototype: embedding quality and speed (vision §10.2, NFR-02). Run with
//! `cargo test -p fouralldb-core --release --test embed_eval -- --ignored --nocapture`.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_core::embed::{EmbeddingModel, cosine};
use std::time::Instant;

fn recall_at(model: &EmbeddingModel, k: usize) -> (f32, f32) {
    let data: serde_json::Value =
        serde_json::from_str(include_str!("data/embed_eval.json")).unwrap();
    let notes: Vec<(String, Vec<f32>)> = data["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n[0].as_str().unwrap().to_owned(),
                model.embed(n[1].as_str().unwrap()),
            )
        })
        .collect();
    let queries = data["queries"].as_array().unwrap();
    let (mut hits, mut rr) = (0usize, 0f32);
    for q in queries {
        let qv = model.embed(q[0].as_str().unwrap());
        let mut scored: Vec<(f32, &str)> = notes
            .iter()
            .map(|(id, v)| (cosine(&qv, v), id.as_str()))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        // An expected id matches the note id or its translated twin (cross-language pairs share topic).
        let want = q[1].as_str().unwrap();
        if let Some(pos) = scored.iter().position(|(_, id)| *id == want) {
            if pos < k {
                hits += 1;
            }
            rr += 1.0 / (pos as f32 + 1.0);
        }
    }
    (
        hits as f32 / queries.len() as f32,
        rr / queries.len() as f32,
    )
}

// @id TEST-PERF-quality-018 @type PERF
// @id TEST-PERF-embed-006 @fr NFR-02 @type PERF
#[test]
#[ignore = "prototype measurement; run explicitly"]
fn embedding_quality_and_speed_report() {
    let passage =
        "word ".repeat(150) + &"politics desert planet water ecology religion ".repeat(10);
    for model in [EmbeddingModel::builtin(), EmbeddingModel::hashing()] {
        let (r5, mrr) = recall_at(&model, 5);
        let (r1, _) = recall_at(&model, 1);
        let n = 2000;
        let t = Instant::now();
        for _ in 0..n {
            std::hint::black_box(model.embed(&passage));
        }
        let per = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!(
            "model={} dims={} recall@1={r1:.3} recall@5={r5:.3} mrr={mrr:.3} embed_200_words_us={per:.1}",
            model.name(),
            model.dims()
        );
    }
    assert!(
        recall_at(&EmbeddingModel::builtin(), 5).0 >= 0.8,
        "ADR-0005 target recall@5 >= 0.8"
    );
}

fn multi_report(model: &EmbeddingModel) -> Vec<(String, f32, f32)> {
    let data: serde_json::Value =
        serde_json::from_str(include_str!("data/embed_eval_multi.json")).unwrap();
    let notes: Vec<(String, Vec<f32>)> = data["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n[0].as_str().unwrap().to_owned(),
                model.embed(n[1].as_str().unwrap()),
            )
        })
        .collect();
    let mut per: std::collections::BTreeMap<String, (usize, usize, f32)> = Default::default();
    for q in data["queries"].as_array().unwrap() {
        let qv = model.embed(q["q"].as_str().unwrap());
        // Corpus language = language of the wanted note: en→pt ranks among the pt notes only.
        let lang = &q["want"].as_str().unwrap()[4..];
        let mut scored: Vec<(f32, &str)> = notes
            .iter()
            .filter(|(id, _)| id.ends_with(lang))
            .map(|(id, v)| (cosine(&qv, v), id.as_str()))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let pos = scored
            .iter()
            .position(|(_, id)| *id == q["want"].as_str().unwrap())
            .unwrap();
        let e = per
            .entry(q["kind"].as_str().unwrap().to_owned())
            .or_default();
        e.0 += 1;
        e.1 += usize::from(pos == 0);
        e.2 += 1.0 / (pos as f32 + 1.0);
    }
    per.into_iter()
        .map(|(k, (n, h, rr))| (k, h as f32 / n as f32, rr / n as f32))
        .collect()
}

// @id TEST-PERF-multi-001 @fr FR-12 @type PERF
#[test]
#[ignore = "prototype measurement; run explicitly"]
fn multilingual_pairs_report() {
    for (name, m) in [
        ("base-8M", EmbeddingModel::english()),
        ("multilingual", EmbeddingModel::multilingual()),
    ] {
        for (kind, r1, mrr) in multi_report(&m) {
            println!("{name:13} {kind}: recall@1 {r1:.2} MRR {mrr:.3}");
        }
    }
}

// @id TEST-PERF-multi-002 @fr FR-12 @fr FR-15 @type INTEGRATION
// Why: ADR-0019 acceptance — cross-language retrieval MRR >= 0.6 (English-only v1 measured 0.65–0.70
// on this set, the multilingual model 1.0) and no English regression.
#[test]
fn default_model_retrieves_across_pt_and_en_and_keeps_english_quality() {
    let m = EmbeddingModel::builtin();
    assert_eq!(m.version(), 2);
    for (kind, _, mrr) in multi_report(&m) {
        let floor = if kind == "en-en" { 0.95 } else { 0.9 };
        assert!(mrr >= floor, "{kind}: MRR {mrr:.3} below {floor}");
    }
}
