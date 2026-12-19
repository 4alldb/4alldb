// SPDX-License-Identifier: AGPL-3.0-only
//! Lexico-syntactic Hearst patterns and synonymy cues over tokens (FR-135). No regex: the rules
//! are token sequences and the noun phrases are bounded spans of content tokens.

use crate::engine::lexical::Token;
use std::collections::BTreeMap;

/// Conjunctions that may continue a list of noun phrases.
const CONJUNCTIONS: &[&str] = &["e", "ou", "and", "or"];

/// A noun phrase span (token indices, exclusive end) with its folded key and original surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Np {
    /// First token index.
    pub start: usize,
    /// Exclusive end token index.
    pub end: usize,
    /// Folded tokens joined by single spaces.
    pub key: String,
    /// Original text slice (NFC normalized by the caller when stored).
    pub surface: String,
}

/// A hypernym/hyponym pair extracted by a pattern.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IsAEdge {
    /// Hyponym noun phrase.
    pub hypo: Np,
    /// Hypernym noun phrase.
    pub hyper: Np,
    /// Pattern id (`hearst.*` or `boot:<id>`).
    pub pattern: String,
    /// Pattern confidence (or learned precision).
    pub confidence: f64,
}

/// Noun phrases and IS_A edges found in one note.
#[derive(Debug, Default)]
pub(crate) struct HearstResult {
    /// Every noun phrase touched by a matched pattern.
    pub nps: Vec<Np>,
    /// Deduplicated, capped IS_A edges.
    pub edges: Vec<IsAEdge>,
}

struct NativePattern {
    id: &'static str,
    connectors: &'static [&'static [&'static str]],
    /// True when the hypernym is the left side (such as / including / como).
    hyper_left: bool,
    confidence: f64,
}

const NATIVE: &[NativePattern] = &[
    NativePattern {
        id: "hearst.en.such-as",
        connectors: &[&["such", "as"]],
        hyper_left: true,
        confidence: 0.92,
    },
    NativePattern {
        id: "hearst.en.is-a",
        connectors: &[
            &["is", "a"],
            &["is", "an"],
            &["are"],
            &["are", "a"],
            &["are", "an"],
        ],
        hyper_left: false,
        confidence: 0.95,
    },
    NativePattern {
        id: "hearst.en.including",
        connectors: &[&["including"]],
        hyper_left: true,
        confidence: 0.85,
    },
    NativePattern {
        id: "hearst.en.like",
        connectors: &[&["like"]],
        hyper_left: true,
        confidence: 0.70,
    },
    NativePattern {
        id: "hearst.pt.e-um",
        connectors: &[
            &["e", "um"],
            &["e", "uma"],
            &["sao"],
            &["sao", "um"],
            &["sao", "uma"],
        ],
        hyper_left: false,
        confidence: 0.95,
    },
    NativePattern {
        id: "hearst.pt.como",
        connectors: &[&["como"], &["tais", "como"]],
        hyper_left: true,
        confidence: 0.85,
    },
    NativePattern {
        id: "hearst.pt.incluindo",
        connectors: &[&["incluindo"], &["inclui"]],
        hyper_left: true,
        confidence: 0.85,
    },
    NativePattern {
        id: "hearst.pt.especialmente",
        connectors: &[&["especialmente"]],
        hyper_left: true,
        confidence: 0.70,
    },
];

const SYNONYMS: &[&[&str]] = &[
    &["also", "known", "as"],
    &["a", "k", "a"],
    &["aka"],
    &["or"],
    &["tambem", "conhecido", "como"],
    &["tambem", "conhecida", "como"],
    &["conhecido", "como"],
    &["conhecida", "como"],
    &["ou"],
];

fn clean_gap(text: &str, a: usize, b: usize) -> bool {
    a <= b && text[a..b].chars().all(char::is_whitespace)
}

fn list_gap(text: &str, a: usize, b: usize) -> bool {
    a <= b
        && text[a..b]
            .chars()
            .all(|c| c.is_whitespace() || c == ',')
}

fn np_from(tokens: &[Token], text: &str, start: usize, end: usize) -> Np {
    let key = tokens[start..end]
        .iter()
        .map(|t| t.folded.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let surface = text[tokens[start].start..tokens[end - 1].end].to_owned();
    Np {
        start,
        end,
        key,
        surface,
    }
}

/// Collects a content NP starting at content token `start` (up to 5 content tokens, no
/// punctuation inside).
fn right_np_at(tokens: &[Token], text: &str, start: usize, sentence: u32) -> Option<Np> {
    let t = tokens.get(start)?;
    if t.stop || t.sentence != sentence {
        return None;
    }
    let mut end = start + 1;
    while end < tokens.len() && end - start < 5 {
        let n = &tokens[end];
        if n.stop || n.sentence != sentence {
            break;
        }
        if !clean_gap(text, tokens[end - 1].end, n.start) {
            break;
        }
        end += 1;
    }
    Some(np_from(tokens, text, start, end))
}

/// Finds the right NP after a connector ending at token `boundary` (exclusive index), skipping
/// leading function words of the phrase slot.
fn right_np(tokens: &[Token], text: &str, boundary: usize, sentence: u32) -> Option<Np> {
    let mut prev_end = tokens.get(boundary.wrapping_sub(1)).map_or(0, |t| t.end);
    let mut pos = boundary;
    while pos < tokens.len() {
        let t = &tokens[pos];
        if t.sentence != sentence || !list_gap(text, prev_end, t.start) {
            return None;
        }
        if t.stop {
            prev_end = t.end;
            pos += 1;
            continue;
        }
        break;
    }
    right_np_at(tokens, text, pos, sentence)
}

/// Finds the left NP before a connector starting at token `boundary`, skipping leading function
/// words of the phrase slot.
fn left_np(tokens: &[Token], text: &str, boundary: usize, sentence: u32) -> Option<Np> {
    let mut next_start = tokens.get(boundary).map_or(text.len(), |t| t.start);
    let mut pos = boundary as isize - 1;
    while pos >= 0 {
        let t = &tokens[pos as usize];
        if t.sentence != sentence || !list_gap(text, t.end, next_start) {
            return None;
        }
        if t.stop {
            next_start = t.start;
            pos -= 1;
            continue;
        }
        break;
    }
    if pos < 0 {
        return None;
    }
    let end = pos as usize + 1;
    let mut first = end - 1;
    while first > 0 && end - first < 5 {
        let t = &tokens[first - 1];
        if t.stop || t.sentence != sentence {
            break;
        }
        if !clean_gap(text, t.end, tokens[first].start) {
            break;
        }
        first -= 1;
    }
    Some(np_from(tokens, text, first, end))
}

/// Continues a list to the right: an item only follows when a conjunction separates it from the
/// previous item (commas around the conjunction are tolerated).
fn right_list(tokens: &[Token], text: &str, first: Np, sentence: u32) -> Vec<Np> {
    let mut items = vec![first];
    let mut prev_end = tokens[items[0].end - 1].end;
    let mut pos = items[0].end;
    loop {
        let mut seen_conj = false;
        let mut p = pos;
        let mut found = None;
        while p < tokens.len() {
            let t = &tokens[p];
            if t.sentence != sentence || !list_gap(text, prev_end, t.start) {
                break;
            }
            if t.stop {
                if CONJUNCTIONS.contains(&t.folded.as_str()) {
                    seen_conj = true;
                }
                prev_end = t.end;
                p += 1;
                continue;
            }
            if seen_conj {
                found = right_np_at(tokens, text, p, sentence);
            }
            break;
        }
        let Some(np) = found else { break };
        prev_end = tokens[np.end - 1].end;
        pos = np.end;
        items.push(np);
    }
    items
}

/// Continues a list to the left (symmetric to [`right_list`]).
fn left_list(tokens: &[Token], text: &str, first: Np, sentence: u32) -> Vec<Np> {
    let mut items = vec![first];
    let mut next_start = tokens[items[0].start].start;
    let mut pos = items[0].start as isize - 1;
    loop {
        let mut seen_conj = false;
        let mut p = pos;
        let mut found = None;
        while p >= 0 {
            let t = &tokens[p as usize];
            if t.sentence != sentence || !list_gap(text, t.end, next_start) {
                break;
            }
            if t.stop {
                if CONJUNCTIONS.contains(&t.folded.as_str()) {
                    seen_conj = true;
                }
                next_start = t.start;
                p -= 1;
                continue;
            }
            if seen_conj {
                let end = p as usize + 1;
                let mut start = p as usize;
                while start > 0 && end - start < 5 {
                    let prev = &tokens[start - 1];
                    if prev.stop || prev.sentence != sentence {
                        break;
                    }
                    if !clean_gap(text, prev.end, tokens[start].start) {
                        break;
                    }
                    start -= 1;
                }
                found = Some(np_from(tokens, text, start, end));
            }
            break;
        }
        let Some(np) = found else { break };
        next_start = tokens[np.start].start;
        pos = np.start as isize - 1;
        items.push(np);
    }
    items
}

struct ConnectorHit {
    end: usize,
    pattern: String,
    left_hyper: bool,
    confidence: f64,
}

fn match_native(
    text: &str,
    tokens: &[Token],
    i: usize,
    used: &[bool],
) -> Option<ConnectorHit> {
    let sentence = tokens[i].sentence;
    for p in NATIVE {
        for connector in p.connectors {
            if used_overlap(used, i, connector.len()) || i + connector.len() > tokens.len() {
                continue;
            }
            let mut ok = true;
            for (k, want) in connector.iter().enumerate() {
                let t = &tokens[i + k];
                if t.folded != *want || t.sentence != sentence {
                    ok = false;
                    break;
                }
                if k > 0 && !clean_gap(text, tokens[i + k - 1].end, t.start) {
                    ok = false;
                    break;
                }
            }
            // `conhecido como` / `known as` are synonymy cues, never a hypernym connector.
            if ok
                && connector.len() == 1
                && connector[0] == "como"
                && i > 0
                && matches!(
                    tokens[i - 1].folded.as_str(),
                    "conhecido" | "conhecida" | "known"
                )
            {
                ok = false;
            }
            if ok {
                return Some(ConnectorHit {
                    end: i + connector.len(),
                    pattern: p.id.to_owned(),
                    left_hyper: p.hyper_left,
                    confidence: p.confidence,
                });
            }
        }
    }
    None
}

fn used_overlap(used: &[bool], at: usize, len: usize) -> bool {
    used.iter().skip(at).take(len).any(|u| *u)
}

fn match_boot(
    text: &str,
    tokens: &[Token],
    i: usize,
    used: &[bool],
    boot: &[super::BootPattern],
) -> Option<ConnectorHit> {
    let sentence = tokens[i].sentence;
    for p in boot {
        let len = p.between.len();
        if len == 0 || len > 4 || used_overlap(used, i, len) || i + len > tokens.len() {
            continue;
        }
        let mut ok = true;
        for (k, pat) in p.between.iter().enumerate() {
            let t = &tokens[i + k];
            if t.sentence != sentence {
                ok = false;
                break;
            }
            if k > 0 && !clean_gap(text, tokens[i + k - 1].end, t.start) {
                ok = false;
                break;
            }
            if pat == "*" {
                if t.stop {
                    ok = false;
                    break;
                }
            } else if t.folded != *pat {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(ConnectorHit {
                end: i + len,
                pattern: format!("boot:{}", p.id),
                left_hyper: p.direction == "hyper_first",
                confidence: (p.precision * 1000.0).round() / 1000.0,
            });
        }
    }
    None
}

/// Extracts noun phrases and IS_A edges from the tokens of one note. `native` enables the built-in
/// EN/PT Hearst patterns; `boot` adds learned connector patterns.
pub(crate) fn extract(
    text: &str,
    tokens: &[Token],
    boot: &[super::BootPattern],
    native: bool,
) -> HearstResult {
    let mut used = vec![false; tokens.len()];
    let mut nps = Vec::new();
    let mut raw_edges = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if used[i] {
            i += 1;
            continue;
        }
        let native_hit = if native {
            match_native(text, tokens, i, &used)
        } else {
            None
        };
        let boot_hit = match_boot(text, tokens, i, &used, boot);
        let hit = match (native_hit, boot_hit) {
            (Some(n), Some(b)) => {
                if b.confidence > n.confidence
                    || (b.confidence == n.confidence && b.pattern < n.pattern)
                {
                    Some(b)
                } else {
                    Some(n)
                }
            }
            (Some(n), None) => Some(n),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(hit) = hit else {
            i += 1;
            continue;
        };
        let sentence = tokens[i].sentence;
        for u in &mut used[i..hit.end] {
            *u = true;
        }
        let left = left_np(tokens, text, i, sentence).map(|np| left_list(tokens, text, np, sentence));
        let right =
            right_np(tokens, text, hit.end, sentence).map(|np| right_list(tokens, text, np, sentence));
        if let (Some(left), Some(right)) = (left, right) {
            for np in left.iter().chain(&right) {
                nps.push(np.clone());
            }
            for l in &left {
                for r in &right {
                    let (hypo, hyper) = if hit.left_hyper { (r, l) } else { (l, r) };
                    if hypo.key == hyper.key {
                        continue;
                    }
                    raw_edges.push(IsAEdge {
                        hypo: hypo.clone(),
                        hyper: hyper.clone(),
                        pattern: hit.pattern.clone(),
                        confidence: hit.confidence,
                    });
                }
            }
        }
        i = hit.end;
    }
    // Dedupe by (hypo, hyper): highest confidence wins, tie by pattern id.
    let mut best: BTreeMap<(String, String), IsAEdge> = BTreeMap::new();
    for e in raw_edges {
        let key = (e.hypo.key.clone(), e.hyper.key.clone());
        match best.get(&key) {
            Some(old)
                if old.confidence > e.confidence
                    || (old.confidence == e.confidence && old.pattern <= e.pattern) => {}
            _ => {
                best.insert(key, e);
            }
        }
    }
    let mut edges: Vec<IsAEdge> = best.into_values().collect();
    edges.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then(a.hypo.key.cmp(&b.hypo.key))
            .then(a.hyper.key.cmp(&b.hyper.key))
            .then(a.pattern.cmp(&b.pattern))
    });
    edges.truncate(super::ontology::MAX_IS_A);
    HearstResult { nps, edges }
}

/// Synonymy seeds between two noun phrases (worker only; never an edge in the insert).
pub(crate) fn synonym_pairs(text: &str, tokens: &[Token]) -> Vec<(Np, Np)> {
    let mut out = Vec::new();
    let mut used = vec![false; tokens.len()];
    let mut i = 0;
    while i < tokens.len() {
        if used[i] {
            i += 1;
            continue;
        }
        let sentence = tokens[i].sentence;
        let mut hit: Option<usize> = None;
        let mut matched_len = 0usize;
        for cue in SYNONYMS {
            let len = cue.len();
            if i + len > tokens.len() || used_overlap(&used, i, len) {
                continue;
            }
            if tokens[i..i + len]
                .iter()
                .zip(*cue)
                .all(|(t, w)| t.folded == *w && t.sentence == sentence)
                && hit.is_none_or(|h| len > h)
            {
                hit = Some(len);
                matched_len = len;
            }
        }
        let Some(len) = hit else {
            i += 1;
            continue;
        };
        let _ = matched_len;
        for u in &mut used[i..i + len] {
            *u = true;
        }
        if let (Some(l), Some(r)) = (
            left_np(tokens, text, i, sentence),
            right_np(tokens, text, i + len, sentence),
        ) && l.key != r.key
        {
            out.push((l, r));
        }
        i += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::lexical::{Token, tokenize};

    fn toks(text: &str) -> Vec<Token> {
        tokenize(text)
    }

    fn edges(text: &str) -> Vec<(String, String, String, f64)> {
        extract(text, &toks(text), &[], true)
            .edges
            .into_iter()
            .map(|e| (e.hypo.key, e.hyper.key, e.pattern, e.confidence))
            .collect()
    }

    fn find(es: &[(String, String, String, f64)], hypo: &str, hyper: &str) -> String {
        es.iter()
            .find(|(h, r, _, _)| h == hypo && r == hyper)
            .map(|(_, _, p, c)| format!("{p}:{c}"))
            .unwrap_or_default()
    }

    // @id TEST-UNIT-kg-020 @fr FR-135 @type UNIT
    #[test]
    fn hearst_en_patterns_have_the_right_direction_and_confidence() {
        let cases = [
            (
                "Fruit such as apple.",
                "apple",
                "fruit",
                "hearst.en.such-as:0.92",
            ),
            (
                "A capybara is a mammal.",
                "capybara",
                "mammal",
                "hearst.en.is-a:0.95",
            ),
            (
                "Tools including hammer.",
                "hammer",
                "tools",
                "hearst.en.including:0.85",
            ),
            (
                "Birds like parrot.",
                "parrot",
                "birds",
                "hearst.en.like:0.7",
            ),
        ];
        for (text, hypo, hyper, expect) in cases {
            let es = edges(text);
            assert_eq!(find(&es, hypo, hyper), expect, "{text}: {es:?}");
        }
    }

    // @id TEST-UNIT-kg-021 @fr FR-135 @type UNIT
    #[test]
    fn hearst_pt_patterns_have_the_right_direction_and_confidence() {
        let cases = [
            (
                "A capivara é um mamífero.",
                "capivara",
                "mamifero",
                "hearst.pt.e-um:0.95",
            ),
            (
                "Os mamíferos, como a capivara e a lontra, vivem aqui.",
                "lontra",
                "mamiferos",
                "hearst.pt.como:0.85",
            ),
            (
                "Ferramentas incluindo martelo.",
                "martelo",
                "ferramentas",
                "hearst.pt.incluindo:0.85",
            ),
            (
                "Aves especialmente papagaios.",
                "papagaios",
                "aves",
                "hearst.pt.especialmente:0.7",
            ),
        ];
        for (text, hypo, hyper, expect) in cases {
            let es = edges(text);
            assert_eq!(find(&es, hypo, hyper), expect, "{text}: {es:?}");
        }
    }

    // @id TEST-UNIT-kg-022 @fr FR-135 @type UNIT
    #[test]
    fn lists_continue_only_with_conjunction_and_punctuation_breaks_the_np() {
        let es = edges("Mamíferos, como a capivara e a lontra, vivem aqui.");
        assert_eq!(find(&es, "capivara", "mamiferos"), "hearst.pt.como:0.85");
        assert_eq!(find(&es, "lontra", "mamiferos"), "hearst.pt.como:0.85");
        // Comma without conjunction does not continue the list.
        let es = edges("Mamíferos, como capivara, lontra, vivem aqui.");
        assert!(es.iter().all(|(h, _, _, _)| h != "lontra"), "{es:?}");
        // A connector longer than 4 tokens never matches: here a 2-token connector does.
        let es = edges("A capivara é um mamífero");
        assert_eq!(find(&es, "capivara", "mamifero"), "hearst.pt.e-um:0.95");
        // Clause punctuation ends the right NP.
        let es = edges("A capivara é um mamífero. A lontra nada.");
        assert!(es.iter().all(|(h, _, _, _)| h != "lontra"), "{es:?}");
    }
}
