// SPDX-License-Identifier: AGPL-3.0-only
//! PMI/PPMI co-occurrence of mentions in the same sentence (FR-137), learned in the worker and
//! looked up by the insert.

use super::{CoocFile, CorpusNote, KG_METHOD_VERSION, normalize_pair};
use std::collections::{BTreeMap, BTreeSet};

/// Minimum co-occurrence support.
pub(crate) const MIN_SUPPORT: u64 = 2;
/// Minimum positive PMI.
pub(crate) const MIN_PPMI: f64 = 1.0;
/// A key present in more than this share of sentences is a hub and pairs with nothing.
pub(crate) const HUB_CAP: f64 = 0.20;
/// Maximum pairs stored per collection.
pub(crate) const MAX_PAIRS: usize = 20_000;

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Computes PPMI pairs from sentence counts. Comparisons use unrounded f64 values; the caller
/// rounds only when storing. Result is ordered and capped at [`MAX_PAIRS`].
pub(crate) fn analyze(
    sentences: u64,
    c_a: &BTreeMap<String, u64>,
    c_pairs: &BTreeMap<(String, String), u64>,
) -> Vec<(String, String, f64, u64)> {
    if sentences == 0 {
        return Vec::new();
    }
    let n = sentences as f64;
    let mut out = Vec::new();
    for ((a, b), &cab) in c_pairs {
        if cab < MIN_SUPPORT {
            continue;
        }
        let ca = *c_a.get(a).unwrap_or(&0) as f64;
        let cb = *c_a.get(b).unwrap_or(&0) as f64;
        if ca <= 0.0 || cb <= 0.0 {
            continue;
        }
        if ca / n > HUB_CAP || cb / n > HUB_CAP {
            continue;
        }
        let pmi = ((cab as f64) * n / (ca * cb)).ln();
        let ppmi = pmi.max(0.0);
        if ppmi < MIN_PPMI {
            continue;
        }
        out.push((a.clone(), b.clone(), ppmi, cab));
    }
    out.sort_by(|x, y| {
        y.2.total_cmp(&x.2)
            .then(y.3.cmp(&x.3))
            .then(x.0.cmp(&y.0))
            .then(x.1.cmp(&y.1))
    });
    out.truncate(MAX_PAIRS);
    out
}

/// Learns the co-occurrence cache from the collection corpus.
pub(crate) fn learn(notes: &[CorpusNote]) -> CoocFile {
    let mut sentences = 0u64;
    let mut c_a: BTreeMap<String, u64> = BTreeMap::new();
    let mut c_pairs: BTreeMap<(String, String), u64> = BTreeMap::new();
    for note in notes {
        let mut by_sentence: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
        for m in &note.mentions {
            for s in &m.sentences {
                by_sentence.entry(*s).or_default().insert(m.key.clone());
            }
        }
        for set in by_sentence.values() {
            if set.is_empty() {
                continue;
            }
            sentences += 1;
            let keys: Vec<&String> = set.iter().collect();
            for k in &keys {
                *c_a.entry((*k).clone()).or_default() += 1;
            }
            for i in 0..keys.len() {
                for j in i + 1..keys.len() {
                    let (a, b) = normalize_pair(keys[i], keys[j]);
                    *c_pairs.entry((a, b)).or_default() += 1;
                }
            }
        }
    }
    let ranked = analyze(sentences, &c_a, &c_pairs);
    CoocFile {
        version: KG_METHOD_VERSION,
        sentences,
        pairs: ranked
            .into_iter()
            .map(|(a, b, pmi, support)| (a, b, round3(pmi), support))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::kg::extract::MentionItem;

    fn note_mentions(sentences: &[&[&str]]) -> CorpusNote {
        let mut mentions: BTreeMap<String, MentionItem> = BTreeMap::new();
        for (s, keys) in sentences.iter().enumerate() {
            for k in *keys {
                let e = mentions.entry((*k).to_owned()).or_insert_with(|| MentionItem {
                    key: (*k).to_owned(),
                    surface: (*k).to_owned(),
                    kind: "term",
                    count: 0,
                    first: 0,
                    sentences: Vec::new(),
                });
                e.count += 1;
                if !e.sentences.contains(&(s as u32)) {
                    e.sentences.push(s as u32);
                }
            }
        }
        for m in mentions.values_mut() {
            m.sentences.sort_unstable();
        }
        CorpusNote {
            tokens: Vec::new(),
            mentions: mentions.into_values().collect(),
            is_a: Vec::new(),
            text: String::new(),
        }
    }

    // @id TEST-UNIT-kg-040 @fr FR-137 @type UNIT
    #[test]
    fn pmi_ppmi_match_fixed_counts_and_thresholds() {
        let mut ca = BTreeMap::new();
        ca.insert("a".to_owned(), 10u64);
        ca.insert("b".to_owned(), 5u64);
        ca.insert("hub".to_owned(), 21u64);
        let mut pairs = BTreeMap::new();
        pairs.insert(("a".to_owned(), "b".to_owned()), 4u64);
        pairs.insert(("a".to_owned(), "hub".to_owned()), 4u64);
        pairs.insert(("a".to_owned(), "low".to_owned()), 1u64);
        ca.insert("low".to_owned(), 5u64);
        let got = analyze(100, &ca, &pairs);
        assert_eq!(got.len(), 1, "{got:?}");
        let (a, b, pmi, support) = &got[0];
        assert_eq!((a.as_str(), b.as_str(), *support), ("a", "b", 4));
        assert!((pmi - 8.0f64.ln()).abs() < 1e-9);
        assert_eq!(round3(*pmi), 2.079);
        // Below MIN_PPMI (ratio = 1 -> PMI = 0) is discarded.
        let mut p2 = BTreeMap::new();
        p2.insert(("a".to_owned(), "c".to_owned()), 2u64);
        ca.insert("c".to_owned(), 100u64);
        assert!(analyze(100, &ca, &p2).is_empty());
    }

    // @id TEST-UNIT-kg-041 @fr FR-137 @type UNIT
    #[test]
    fn counting_is_per_sentence_distinct_and_empty_corpora_are_safe() {
        assert!(learn(&[]).pairs.is_empty());
        assert_eq!(learn(&[]).sentences, 0);
        let n = note_mentions(&[
            &["a", "a", "b"],
            &["a", "b"],
            &["b"],
        ]);
        let f = learn(&[n]);
        assert_eq!(f.sentences, 3);
        assert!(f.pairs.is_empty(), "a appears in all sentences (hub)");
        // a and b in 2/2 sentences: c_a=c_b=2, c_ab=2, N=2 -> PMI=ln(1)=0
        let n2 = note_mentions(&[&["a", "b"], &["a", "b"]]);
        assert!(learn(&[n2]).pairs.is_empty());
    }

    // @id TEST-UNIT-kg-042 @fr FR-137 @type UNIT
    #[test]
    fn top_pairs_are_capped_ordered_and_pair_lookup_normalizes_order() {
        let mut ca = BTreeMap::new();
        let mut pairs = BTreeMap::new();
        let n = 1_000_000u64;
        for i in 0..(MAX_PAIRS + 5) {
            let a = format!("k{i:05}");
            let b = format!("z{i:05}");
            ca.insert(a.clone(), 100);
            ca.insert(b.clone(), 100);
            pairs.insert((a.clone(), b.clone()), 2);
        }
        let got = analyze(n, &ca, &pairs);
        assert_eq!(got.len(), MAX_PAIRS);
        assert_eq!(got[0].0, "k00000");
        assert_eq!(
            normalize_pair("z", "a"),
            ("a".to_owned(), "z".to_owned())
        );
        // Determinism.
        assert_eq!(got, analyze(n, &ca, &pairs));
    }
}
