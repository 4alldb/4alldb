// SPDX-License-Identifier: AGPL-3.0-only
//! Blocking + Fellegi–Sunter alias resolution (FR-138). Blocking proposes deterministic candidate
//! pairs; five boolean evidences weigh each pair; union-find canonicalizes aliases without cycles.

use super::{AliasEntry, AliasesFile, CorpusNote, KG_METHOD_VERSION, ReviewFile, ReviewPair};
use std::collections::{BTreeMap, BTreeSet};

/// Blocks with more keys than this are hubs and ignored.
pub(crate) const MAX_BLOCK: usize = 256;
/// Maximum candidate pairs evaluated in one maturation.
pub(crate) const MAX_CANDIDATE_PAIRS: usize = 100_000;
/// Maximum aliases stored.
pub(crate) const MAX_ALIASES_STORED: usize = 10_000;
/// Maximum review pairs stored.
pub(crate) const MAX_REVIEW: usize = 1_000;

/// Fellegi–Sunter upper threshold (`ln(19)`).
pub(crate) const T_UPPER: f64 = 2.944;
/// Operational lower threshold.
pub(crate) const T_LOWER: f64 = -1.0;

// [agree, disagree] per evidence: norm, tokset, acro, prefix, head.
const WEIGHTS: [[f64; 2]; 5] = [
    [4.094, -0.906],
    [3.778, -0.422],
    [6.215, -0.105],
    [1.322, -0.273],
    [1.705, -0.693],
];

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn acronym_of(key: &str) -> Option<String> {
    let tokens: Vec<&str> = key.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    Some(tokens.iter().filter_map(|t| t.chars().next()).collect())
}

/// The five boolean evidences of a pair: norm, tokset, acro, prefix, head.
pub(crate) fn evidence(a: &str, b: &str) -> [bool; 5] {
    let norm = {
        let max = a.chars().count().max(b.chars().count());
        if max == 0 {
            true
        } else {
            1.0 - levenshtein(a, b) as f64 / max as f64 >= 0.85
        }
    };
    let tokset = {
        let sa: BTreeSet<&str> = a.split_whitespace().collect();
        let sb: BTreeSet<&str> = b.split_whitespace().collect();
        let union: BTreeSet<&str> = sa.union(&sb).copied().collect();
        if union.is_empty() {
            false
        } else {
            let inter = sa.intersection(&sb).count() as f64;
            inter / union.len() as f64 >= 0.80
        }
    };
    let acro = acronym_of(a).as_deref() == Some(b) || acronym_of(b).as_deref() == Some(a);
    let prefix = {
        let pa: String = a.chars().take(3).collect();
        let pb: String = b.chars().take(3).collect();
        a.chars().count() >= 3 && b.chars().count() >= 3 && pa == pb
    };
    let head = a
        .split_whitespace()
        .next()
        .zip(b.split_whitespace().next())
        .is_some_and(|(x, y)| !x.is_empty() && x == y);
    [norm, tokset, acro, prefix, head]
}

/// Fellegi–Sunter score of a pair.
pub(crate) fn fs_score(a: &str, b: &str) -> f64 {
    evidence(a, b)
        .iter()
        .zip(WEIGHTS)
        .map(|(ok, w)| if *ok { w[0] } else { w[1] })
        .sum()
}

/// Decision for a score: `link`, `review` or `reject`.
pub(crate) fn decide(w: f64) -> &'static str {
    if w >= T_UPPER {
        "link"
    } else if w <= T_LOWER {
        "reject"
    } else {
        "review"
    }
}

fn is_stopword_key(key: &str) -> bool {
    key.split_whitespace().all(crate::engine::lexical::stopword)
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.chars().count() <= 64
        && key.split_whitespace().count() <= 5
        && key.chars().any(char::is_alphabetic)
        && !is_stopword_key(key)
}

fn prefix4(s: &str) -> String {
    s.chars().take(4).collect()
}

fn token_prefix_signature(key: &str) -> String {
    let mut parts: Vec<String> = key
        .split_whitespace()
        .map(|t| t.chars().take(4).collect())
        .collect();
    parts.sort();
    parts.join(" ")
}

fn token_signature(key: &str) -> String {
    let mut parts: Vec<&str> = key.split_whitespace().collect();
    parts.sort_unstable();
    parts.join(" ")
}

fn acronym_signature(key: &str) -> String {
    let tokens: Vec<&str> = key.split_whitespace().collect();
    if tokens.len() >= 2 {
        tokens.iter().filter_map(|t| t.chars().next()).collect()
    } else {
        key.to_owned()
    }
}

fn head_of(key: &str) -> String {
    key.split_whitespace().next().unwrap_or_default().to_owned()
}

fn add_block(map: &mut BTreeMap<String, BTreeSet<String>>, sig: String, key: &str) {
    if !sig.is_empty() {
        map.entry(sig).or_default().insert(key.to_owned());
    }
}

fn pairs_from_blocks(
    blocks: &BTreeMap<String, BTreeSet<String>>,
    out: &mut BTreeSet<(String, String)>,
) {
    for set in blocks.values() {
        if set.len() > MAX_BLOCK || set.len() < 2 {
            continue;
        }
        let keys: Vec<&String> = set.iter().collect();
        for i in 0..keys.len() {
            for j in i + 1..keys.len() {
                let (a, b) = (keys[i], keys[j]);
                let pair = if a <= b {
                    (a.clone(), b.clone())
                } else {
                    (b.clone(), a.clone())
                };
                out.insert(pair);
            }
        }
    }
}

/// Multi-pass blocking over the universe keys. Short keys and stopwords are ignored; blocks
/// larger than [`MAX_BLOCK`] are hubs; the result is sorted and capped at
/// [`MAX_CANDIDATE_PAIRS`].
pub(crate) fn blocking_candidates(keys: &BTreeSet<String>) -> Vec<(String, String)> {
    let mut pass_prefix4: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pass_tokens: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pass_prefixes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pass_acronym: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pass_head: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for key in keys {
        if key.chars().count() < 3 || is_stopword_key(key) {
            continue;
        }
        if key.chars().count() >= 4 {
            add_block(&mut pass_prefix4, prefix4(key), key);
        }
        if key.split_whitespace().count() >= 2 {
            add_block(&mut pass_tokens, token_signature(key), key);
        }
        add_block(&mut pass_prefixes, token_prefix_signature(key), key);
        add_block(&mut pass_acronym, acronym_signature(key), key);
        add_block(&mut pass_head, head_of(key), key);
    }
    let mut out = BTreeSet::new();
    pairs_from_blocks(&pass_prefix4, &mut out);
    pairs_from_blocks(&pass_tokens, &mut out);
    pairs_from_blocks(&pass_prefixes, &mut out);
    pairs_from_blocks(&pass_acronym, &mut out);
    pairs_from_blocks(&pass_head, &mut out);
    out.into_iter().take(MAX_CANDIDATE_PAIRS).collect()
}

fn find(parent: &mut BTreeMap<String, String>, x: &str) -> String {
    let mut root = x.to_owned();
    while let Some(p) = parent.get(&root) {
        if p == &root {
            break;
        }
        root = p.clone();
    }
    let mut cur = x.to_owned();
    while cur != root {
        let next = parent.get(&cur).cloned().unwrap_or_else(|| cur.clone());
        parent.insert(cur, root.clone());
        cur = next;
    }
    root
}

fn union(parent: &mut BTreeMap<String, String>, a: &str, b: &str) {
    let ra = find(parent, a);
    let rb = find(parent, b);
    if ra != rb {
        // Deterministic: the lexicographically smaller root absorbs the other.
        if ra <= rb {
            parent.insert(rb, ra);
        } else {
            parent.insert(ra, rb);
        }
    }
}

/// Canonicalizes alias components: union-find over the links, then canonical = member with the
/// highest df (tie: smallest key in byte order); every other member is an alias of it.
pub(crate) fn canonicalize(
    df: &BTreeMap<String, u64>,
    links: &[(String, String)],
) -> BTreeMap<String, AliasEntry> {
    let mut parent: BTreeMap<String, String> = BTreeMap::new();
    for k in df.keys() {
        parent.insert(k.clone(), k.clone());
    }
    for (a, b) in links {
        parent.entry(a.clone()).or_insert_with(|| a.clone());
        parent.entry(b.clone()).or_insert_with(|| b.clone());
        union(&mut parent, a, b);
    }
    let mut comps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let all_keys: Vec<String> = parent.keys().cloned().collect();
    for k in all_keys {
        let r = find(&mut parent, &k);
        comps.entry(r).or_default().push(k);
    }
    let mut out = BTreeMap::new();
    for mut members in comps.into_values() {
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|a, b| {
            let da = *df.get(a).unwrap_or(&0);
            let db = *df.get(b).unwrap_or(&0);
            db.cmp(&da).then(a.cmp(b))
        });
        let canonical = members[0].clone();
        for alias in &members[1..] {
            out.insert(
                alias.clone(),
                AliasEntry {
                    canonical: canonical.clone(),
                    score: round3(fs_score(alias, &canonical)),
                },
            );
        }
    }
    out
}

/// Result of the worker alias pass.
pub(crate) struct ResolveResult {
    pub aliases: AliasesFile,
    pub review: ReviewFile,
}

/// Learns aliases and the review queue from the corpus.
pub(crate) fn learn(
    notes: &[CorpusNote],
    gazetteer_keys: impl IntoIterator<Item = String>,
) -> ResolveResult {
    let total = notes.len() as u64;
    let mut lexicon: Vec<BTreeSet<String>> = Vec::with_capacity(notes.len());
    let mut df: BTreeMap<String, u64> = BTreeMap::new();
    for note in notes {
        let set: BTreeSet<String> = note.mentions.iter().map(|m| m.key.clone()).collect();
        for k in &set {
            *df.entry(k.clone()).or_default() += 1;
        }
        lexicon.push(set);
    }
    let mut universe: BTreeSet<String> = df.keys().cloned().collect();
    universe.extend(gazetteer_keys);
    let is_hub = |k: &str| total > 0 && (*df.get(k).unwrap_or(&0) as f64) / total as f64 > 0.20;
    // Synonymy cues are automatic links.
    let mut seed_links: BTreeSet<(String, String)> = BTreeSet::new();
    for (i, note) in notes.iter().enumerate() {
        for (l, r) in super::hearst::synonym_pairs(&note.text, &note.tokens) {
            let (a, b) = (l.key, r.key);
            if a == b || !valid_key(&a) || !valid_key(&b) {
                continue;
            }
            if is_hub(&a) || is_hub(&b) {
                continue;
            }
            let _ = i;
            let _ = &lexicon;
            let pair = if a <= b { (a, b) } else { (b, a) };
            seed_links.insert(pair);
        }
    }
    let candidates = blocking_candidates(&universe);
    let mut auto_links: BTreeSet<(String, String)> = seed_links.clone();
    let mut review: Vec<ReviewPair> = Vec::new();
    for (a, b) in candidates {
        let w = fs_score(&a, &b);
        match decide(w) {
            "link" => {
                auto_links.insert((a, b));
            }
            "review" if !seed_links.contains(&(a.clone(), b.clone())) => {
                review.push(ReviewPair {
                    a,
                    b,
                    score: round3(w),
                });
            }
            _ => {}
        }
    }
    review.sort_by(|x, y| {
        y.score
            .total_cmp(&x.score)
            .then(x.a.cmp(&y.a))
            .then(x.b.cmp(&y.b))
    });
    review.truncate(MAX_REVIEW);
    let links: Vec<(String, String)> = auto_links.into_iter().collect();
    for (a, b) in &links {
        if !df.contains_key(a) {
            df.insert(a.clone(), 0);
        }
        if !df.contains_key(b) {
            df.insert(b.clone(), 0);
        }
    }
    let aliases = canonicalize(&df, &links);
    let mut alias_list: Vec<(String, String, f64)> = aliases
        .iter()
        .map(|(a, e)| (a.clone(), e.canonical.clone(), round3(e.score)))
        .collect();
    alias_list.sort_by(|x, y| x.0.cmp(&y.0));
    alias_list.truncate(MAX_ALIASES_STORED);
    ResolveResult {
        aliases: AliasesFile {
            version: KG_METHOD_VERSION,
            aliases: alias_list,
        },
        review: ReviewFile {
            version: KG_METHOD_VERSION,
            pairs: review.into_iter().map(|r| (r.a, r.b, r.score)).collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-kg-050 @fr FR-138 @type UNIT
    #[test]
    fn blocking_is_multipass_deterministic_and_skips_hubs_and_short_keys() {
        let keys: BTreeSet<String> = [
            "inteligencia artificial",
            "inteligencia artifical",
            "unb",
            "universidade nacional brasilia",
            "alpha",
            "alphabet",
            "xy",
            "the",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let got = blocking_candidates(&keys);
        assert!(
            got.contains(&("alpha".to_owned(), "alphabet".to_owned())),
            "{got:?}"
        );
        assert!(got.contains(&(
            "inteligencia artifical".to_owned(),
            "inteligencia artificial".to_owned()
        )));
        assert!(got.contains(&(
            "unb".to_owned(),
            "universidade nacional brasilia".to_owned()
        )));
        assert!(
            got.iter()
                .all(|(a, b)| a != "xy" && b != "xy" && a != "the" && b != "the")
        );
        assert_eq!(got, blocking_candidates(&keys));
        // A block larger than MAX_BLOCK is a hub and yields no pair.
        let big: BTreeSet<String> = (0..(MAX_BLOCK + 1))
            .map(|i| format!("same{i:04}"))
            .collect();
        assert!(blocking_candidates(&big).is_empty());
    }

    // @id TEST-UNIT-kg-051 @fr FR-138 @type UNIT
    #[test]
    fn five_evidences_are_extracted_for_known_pairs() {
        assert_eq!(
            evidence("inteligencia artificial", "inteligencia artifical"),
            [true, false, false, true, true]
        );
        assert_eq!(
            evidence("ia", "inteligencia artificial"),
            [false, false, true, false, false]
        );
        assert_eq!(
            evidence("alpha", "omega"),
            [false, false, false, false, false]
        );
        // Only head in common (short head makes prefix differ).
        assert_eq!(evidence("a b", "a c"), [false, false, false, false, true]);
    }

    // @id TEST-UNIT-kg-052 @fr FR-138 @type UNIT
    #[test]
    fn fellegi_sunter_scores_and_thresholds_match_the_numeric_examples() {
        let cases = [
            (
                "inteligencia artificial",
                "inteligencia artifical",
                6.594,
                "link",
            ),
            ("ia", "inteligencia artificial", 3.921, "link"),
            ("alpha", "omega", -2.399, "reject"),
            ("a b", "a c", -0.001, "review"),
        ];
        for (a, b, want, decision) in cases {
            let got = fs_score(a, b);
            assert!(
                (got - want).abs() < 0.0011,
                "{a} x {b}: got {got}, want {want}"
            );
            assert_eq!(decide(got), decision, "{a} x {b}");
        }
        assert_eq!(decide(1.0), "review");
        assert_eq!(decide(T_UPPER), "link");
        assert_eq!(decide(T_LOWER), "reject");
    }

    // @id TEST-UNIT-kg-053 @fr FR-138 @type UNIT
    #[test]
    fn union_find_canonicalizes_by_df_then_key_without_cycles() {
        let mut df = BTreeMap::new();
        df.insert("a".to_owned(), 5u64);
        df.insert("b".to_owned(), 5u64);
        df.insert("c".to_owned(), 2u64);
        let aliases = canonicalize(
            &df,
            &[
                ("c".to_owned(), "b".to_owned()),
                ("b".to_owned(), "a".to_owned()),
            ],
        );
        // b and a tie on df: the smallest key (a) is canonical.
        assert_eq!(aliases["b"].canonical, "a");
        assert_eq!(aliases["c"].canonical, "a");
        // Direct mapping to the root: no chain and no cycle.
        assert!(aliases.values().all(|e| e.canonical == "a"));
        assert_eq!(aliases.len(), 2);
    }
}
