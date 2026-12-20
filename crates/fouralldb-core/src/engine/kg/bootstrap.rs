// SPDX-License-Identifier: AGPL-3.0-only
//! Controlled bootstrapping (DIPRE/Snowball, FR-136): learns connector patterns from seed IS_A
//! pairs, estimates their precision against the mention lexicon and keeps only precise ones.

use super::hearst::{self, IsAEdge, Np};
use super::{BootPattern, CorpusNote, KG_METHOD_VERSION, PatternsFile};
use crate::engine::lexical::Token;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum records read by one maturation pass.
pub(crate) const MAX_SCAN: usize = 50_000;
/// Maximum bootstrapping rounds.
pub(crate) const BOOT_ROUNDS: usize = 3;
/// Minimum distinct seed pairs supporting a pattern.
pub(crate) const BOOT_MIN_SUPPORT: u64 = 2;
/// Minimum estimated precision of a retained pattern.
pub(crate) const BOOT_MIN_PRECISION: f64 = 0.70;
/// Maximum retained patterns.
pub(crate) const MAX_PATTERNS: usize = 128;

/// Folded tokens allowed as literals in a learned connector; any other content token becomes `*`.
const CUES: &[&str] = &[
    "such",
    "as",
    "is",
    "a",
    "are",
    "an",
    "e",
    "um",
    "uma",
    "sao",
    "como",
    "tais",
    "incluindo",
    "inclui",
    "including",
    "like",
    "especialmente",
    "da",
    "do",
    "de",
    "of",
    "the",
    "para",
    "for",
    "in",
    "em",
    "com",
    "with",
    "ou",
    "or",
];

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Deterministic eight-hex id of a pattern.
pub(crate) fn id_for(direction: &str, between: &[String]) -> String {
    let h = blake3::hash(format!("{direction}\0{}", between.join("\0")).as_bytes());
    h.to_hex()[..8].to_owned()
}

fn clean_gap(text: &str, a: usize, b: usize) -> bool {
    a <= b && text[a..b].chars().all(char::is_whitespace)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowOcc {
    note: usize,
    pair: (String, String),
    direction: String,
    between: Vec<String>,
}

fn np_span(np: &Np) -> (usize, usize) {
    (np.start, np.end)
}

/// Generalizes the token window between two noun phrases of an IS_A edge.
fn generalize(text: &str, tokens: &[Token], edge: &IsAEdge) -> Option<(String, Vec<String>)> {
    let (h, r) = (np_span(&edge.hypo), np_span(&edge.hyper));
    if h.1 > r.0 && r.1 > h.0 {
        return None;
    }
    let (left, right, hypo_first) = if h.0 < r.0 {
        (h, r, true)
    } else {
        (r, h, false)
    };
    if left.1 > right.0 {
        return None;
    }
    let win = &tokens[left.1..right.0];
    if win.is_empty() || win.len() > 4 {
        return None;
    }
    for w in win.windows(2) {
        if !clean_gap(text, w[0].end, w[1].start) {
            return None;
        }
    }
    let mut between = Vec::with_capacity(win.len());
    for t in win {
        if CUES.contains(&t.folded.as_str()) {
            between.push(t.folded.clone());
        } else if !t.stop {
            between.push("*".to_owned());
        } else {
            return None;
        }
    }
    let direction = if hypo_first {
        "hypo_first"
    } else {
        "hyper_first"
    };
    Some((direction.to_owned(), between))
}

fn collect_edges(note: usize, note_ref: &CorpusNote) -> Vec<WindowOcc> {
    note_ref
        .is_a
        .iter()
        .filter_map(|e| {
            let (direction, between) = generalize(&note_ref.text, &note_ref.tokens, e)?;
            Some(WindowOcc {
                note,
                pair: (e.hypo.key.clone(), e.hyper.key.clone()),
                direction,
                between,
            })
        })
        .collect()
}

fn is_stopword_key(key: &str) -> bool {
    key.split_whitespace().all(crate::engine::lexical::stopword)
}

/// True when a pair is acceptable as a learned edge: no self-loop, no stopword key and no hub
/// (a key in more than 20% of the records).
fn pair_allowed(pair: &(String, String), df: &BTreeMap<String, u64>, total_records: u64) -> bool {
    if pair.0 == pair.1 || pair.0.is_empty() || pair.1.is_empty() {
        return false;
    }
    if is_stopword_key(&pair.0) || is_stopword_key(&pair.1) {
        return false;
    }
    if total_records == 0 {
        return true;
    }
    let total = total_records as f64;
    for k in [&pair.0, &pair.1] {
        let n = *df.get(k).unwrap_or(&0) as f64;
        if n / total > 0.20 {
            return false;
        }
    }
    true
}

/// Ranks candidate patterns `(pattern, raw precision)`: support desc, precision desc, id asc,
/// capped at [`MAX_PATTERNS`].
pub(crate) fn rank_patterns(mut list: Vec<(BootPattern, f64)>) -> Vec<(BootPattern, f64)> {
    list.sort_by(|(a, pa), (b, pb)| {
        b.support
            .cmp(&a.support)
            .then(pb.total_cmp(pa))
            .then(a.id.cmp(&b.id))
    });
    list.truncate(MAX_PATTERNS);
    list
}

/// Applies one boot pattern to the corpus, returning unique `(note, hypo, hyper)` matches and
/// their occurrence windows. Only pairs whose two keys are in the note's mention lexicon count.
/// `(note, (hypo, hyper))` matches.
type Matches = Vec<(usize, (String, String))>;
/// Generalized pattern `(head, tail)` → seed pairs that support it.
type Support = BTreeMap<(String, Vec<String>), BTreeSet<(String, String)>>;

fn apply_pattern(
    notes: &[CorpusNote],
    lexicon: &[BTreeSet<String>],
    pat: &BootPattern,
) -> (Matches, Vec<WindowOcc>) {
    let mut matches: BTreeMap<(usize, String, String), ()> = BTreeMap::new();
    let mut occs = Vec::new();
    for (i, note) in notes.iter().enumerate() {
        let r = hearst::extract(&note.text, &note.tokens, std::slice::from_ref(pat), false);
        for e in &r.edges {
            if !lexicon[i].contains(&e.hypo.key) || !lexicon[i].contains(&e.hyper.key) {
                continue;
            }
            let pair = (e.hypo.key.clone(), e.hyper.key.clone());
            matches.insert((i, pair.0.clone(), pair.1.clone()), ());
            if let Some((direction, between)) = generalize(&note.text, &note.tokens, e) {
                occs.push(WindowOcc {
                    note: i,
                    pair,
                    direction,
                    between,
                });
            }
        }
    }
    let list = matches
        .into_keys()
        .map(|(note, a, b)| (note, (a, b)))
        .collect();
    (list, occs)
}

/// Learns bootstrapping patterns from the corpus of a collection.
pub(crate) fn learn(notes: &[CorpusNote]) -> PatternsFile {
    let lexicon: Vec<BTreeSet<String>> = notes
        .iter()
        .map(|n| n.mentions.iter().map(|m| m.key.clone()).collect())
        .collect();
    let mut df: BTreeMap<String, u64> = BTreeMap::new();
    for set in &lexicon {
        for k in set {
            *df.entry(k.clone()).or_default() += 1;
        }
    }
    let total_records = notes.len() as u64;
    // Native seed pairs: at least two distinct records.
    let mut seed_notes: BTreeMap<(String, String), BTreeSet<usize>> = BTreeMap::new();
    let mut occs_by_pair: BTreeMap<(String, String), Vec<WindowOcc>> = BTreeMap::new();
    for (i, note) in notes.iter().enumerate() {
        for occ in collect_edges(i, note) {
            if occ.pair.0 == occ.pair.1 {
                continue;
            }
            seed_notes.entry(occ.pair.clone()).or_default().insert(i);
            occs_by_pair.entry(occ.pair.clone()).or_default().push(occ);
        }
    }
    let mut seed_pairs: BTreeSet<(String, String)> = seed_notes
        .into_iter()
        .filter(|(p, set)| {
            set.len() as u64 >= BOOT_MIN_SUPPORT && pair_allowed(p, &df, total_records)
        })
        .map(|(p, _)| p)
        .collect();
    let mut rounds = 0u64;
    let mut accumulated: BTreeMap<String, (BootPattern, f64)> = BTreeMap::new();
    for _ in 0..BOOT_ROUNDS {
        rounds += 1;
        // Candidate generalized patterns from occurrences of seed pairs.
        let mut cand_support: Support = BTreeMap::new();
        for (pair, list) in &occs_by_pair {
            if !seed_pairs.contains(pair) {
                continue;
            }
            for occ in list {
                cand_support
                    .entry((occ.direction.clone(), occ.between.clone()))
                    .or_default()
                    .insert(pair.clone());
            }
        }
        let mut evaluated = Vec::new();
        for ((direction, between), supported) in cand_support {
            let support = supported.len() as u64;
            if support < BOOT_MIN_SUPPORT {
                continue;
            }
            let id = id_for(&direction, &between);
            let probe = BootPattern {
                id: id.clone(),
                direction: direction.clone(),
                between: between.clone(),
                support,
                precision: 0.0,
            };
            let (matches, _) = apply_pattern(notes, &lexicon, &probe);
            let total = matches.len() as u64;
            if total == 0 {
                continue;
            }
            let seed_matches = matches
                .iter()
                .filter(|(_, p)| seed_pairs.contains(p))
                .count() as u64;
            let precision = seed_matches as f64 / total as f64;
            if precision < BOOT_MIN_PRECISION {
                continue;
            }
            evaluated.push((
                BootPattern {
                    id,
                    direction,
                    between,
                    support,
                    precision: round3(precision),
                },
                precision,
            ));
        }
        let retained = rank_patterns(evaluated);
        if retained.is_empty() {
            break;
        }
        let mut retained_patterns: Vec<BootPattern> = Vec::new();
        for (p, raw) in &retained {
            retained_patterns.push(p.clone());
            let replace = match accumulated.get(&p.id) {
                Some((old, old_raw)) => {
                    (p.support, *raw) > (old.support, *old_raw) || p.support > old.support
                }
                None => true,
            };
            if replace {
                accumulated.insert(p.id.clone(), (p.clone(), *raw));
            }
        }
        // Apply retained patterns to find new seed pairs and collect their occurrence windows.
        let mut new_support: BTreeMap<(String, String), BTreeSet<usize>> = BTreeMap::new();
        let mut new_occs: BTreeMap<(String, String), Vec<WindowOcc>> = BTreeMap::new();
        for pat in &retained_patterns {
            let (matches, occs) = apply_pattern(notes, &lexicon, pat);
            for (i, pair) in matches {
                new_support.entry(pair).or_default().insert(i);
            }
            for occ in occs {
                new_occs.entry(occ.pair.clone()).or_default().push(occ);
            }
        }
        let mut added = false;
        for (pair, set) in new_support {
            if seed_pairs.contains(&pair) {
                continue;
            }
            if set.len() as u64 >= BOOT_MIN_SUPPORT && pair_allowed(&pair, &df, total_records) {
                seed_pairs.insert(pair);
                added = true;
            }
        }
        for (pair, list) in new_occs {
            if seed_pairs.contains(&pair) {
                occs_by_pair.entry(pair).or_default().extend(list);
            }
        }
        if !added {
            break;
        }
    }
    let ranked: Vec<(BootPattern, f64)> = accumulated.into_values().collect();
    let mut patterns: Vec<BootPattern> = rank_patterns(ranked)
        .into_iter()
        .map(|(mut p, _)| {
            p.precision = round3(p.precision);
            p
        })
        .collect();
    patterns.sort_by(|a, b| a.id.cmp(&b.id));
    PatternsFile {
        version: KG_METHOD_VERSION,
        rounds,
        patterns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::kg::KgState;
    use crate::engine::kg::extract::{ExtractOpts, extract};
    use crate::engine::lexical::tokenize;

    fn corpus(texts: &[&str]) -> Vec<CorpusNote> {
        let state = KgState::default();
        texts
            .iter()
            .map(|t| {
                let tokens = tokenize(t);
                let ex = extract(t, &tokens, &state, &ExtractOpts::default());
                CorpusNote {
                    tokens,
                    mentions: ex.mentions,
                    is_a: ex.is_a,
                    text: (*t).to_owned(),
                }
            })
            .collect()
    }

    // @id TEST-UNIT-kg-030 @fr FR-136 @type UNIT
    #[test]
    fn bootstrap_learns_a_connector_from_two_seed_pairs_and_applies_it() {
        let notes = corpus(&[
            "A capivara é um mamífero.",
            "A capivara é um mamífero.",
            "A lontra é um mustelideo.",
            "A lontra é um mustelideo.",
            "Nota neutra.",
            "Texto livre.",
            "Outro texto.",
            "Mais texto.",
            "Sem padrao.",
            "Fim da nota.",
        ]);
        let file = learn(&notes);
        assert_eq!(file.rounds, 1, "{file:?}");
        assert_eq!(file.patterns.len(), 1, "{file:?}");
        let p = &file.patterns[0];
        assert_eq!(p.direction, "hypo_first");
        assert_eq!(p.between, vec!["e".to_owned(), "um".to_owned()]);
        assert_eq!(p.support, 2);
        assert!((p.precision - 1.0).abs() < 1e-9);
        // The learned pattern applies to a record the corpus never saw.
        let text = "A lontra é um animal.";
        let tokens = tokenize(text);
        let edges = hearst::extract(text, &tokens, &file.patterns, false).edges;
        assert!(
            edges.iter().any(|e| e.hypo.key == "lontra"
                && e.hyper.key == "animal"
                && e.pattern == format!("boot:{}", p.id)
                && (e.confidence - 1.0).abs() < 1e-9),
            "{edges:?}"
        );
    }

    // @id TEST-UNIT-kg-031 @fr FR-136 @type UNIT
    #[test]
    fn precision_guard_rejects_a_noisy_connector_and_bad_pairs_are_dropped() {
        let notes = corpus(&[
            "A gato é um felino.",
            "A gato é um felino.",
            "A cao é um lobo.",
            "A cao é um lobo.",
            "A rato é um roedor.",
            "A sapo é um anfibio.",
            "Nota neutra.",
            "Texto livre.",
            "Outro texto.",
            "Mais texto.",
        ]);
        let file = learn(&notes);
        assert!(
            file.patterns.is_empty(),
            "4 seeds out of 6 matches is below 0.70: {file:?}"
        );
        // Hub, stopword and self-loop pairs are never accepted.
        let mut df = BTreeMap::new();
        df.insert("hub".to_owned(), 10);
        df.insert("gato".to_owned(), 1);
        df.insert("felino".to_owned(), 1);
        assert!(!pair_allowed(
            &("gato".to_owned(), "gato".to_owned()),
            &df,
            10
        ));
        assert!(!pair_allowed(
            &("gato".to_owned(), "hub".to_owned()),
            &df,
            10
        ));
        assert!(!pair_allowed(
            &("the".to_owned(), "felino".to_owned()),
            &df,
            10
        ));
        assert!(pair_allowed(
            &("gato".to_owned(), "felino".to_owned()),
            &df,
            10
        ));
    }

    // @id TEST-UNIT-kg-032 @fr FR-136 @type UNIT
    #[test]
    fn rounds_ids_sorting_and_cap_are_bounded_and_deterministic() {
        let notes = corpus(&["A capivara é um mamífero.", "A capivara é um mamífero."]);
        let a = learn(&notes);
        let b = learn(&notes);
        assert_eq!(a, b);
        assert!(a.rounds <= BOOT_ROUNDS as u64);
        let id = id_for("hypo_first", &["e".into(), "um".into()]);
        assert_eq!(id.len(), 8);
        assert_eq!(id, id_for("hypo_first", &["e".into(), "um".into()]));
        // Sorting by id and cap 128 on synthetic candidates.
        let mut list = Vec::new();
        for i in 0..200u32 {
            let p = BootPattern {
                id: format!("{i:08x}"),
                direction: "hypo_first".into(),
                between: vec![format!("t{i}")],
                support: (i % 5) as u64 + 2,
                precision: 0.9,
            };
            list.push((p, 0.9));
        }
        let ranked = rank_patterns(list);
        assert_eq!(ranked.len(), MAX_PATTERNS);
        assert_eq!(ranked[0].0.support, 6);
    }
}
