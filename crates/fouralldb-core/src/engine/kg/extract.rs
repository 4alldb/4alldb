// SPDX-License-Identifier: AGPL-3.0-only
//! Mention extraction from the note (FR-135): gazetteer, Hearst noun phrases, quotes, acronyms
//! and capitalized phrases, with deterministic longest-match selection and provenance filters.

use super::KgState;
use super::hearst::{self, IsAEdge};
use super::ontology::{MAX_CONCEPT_CHARS, MAX_CONCEPT_WORDS};
use crate::cypher::Uuid;
use crate::embed::fold;
use crate::engine::autograph::ENTITY_FIELDS;
use crate::engine::lexical::Token;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use unicode_normalization::UnicodeNormalization;

/// Maximum mentions kept per record.
pub(crate) const MAX_CONCEPTS: usize = 32;
/// Internal lowercase connectors allowed inside a capitalized phrase.
const CONNECTORS: &[&str] = &["de", "do", "da", "dos", "das", "of", "the", "and", "e"];

/// Options for extracting mentions from one note.
pub(crate) struct ExtractOpts<'a> {
    /// Document of the record (the gazetteer includes its short entity fields).
    pub doc: Option<&'a Map<String, Value>>,
    /// Promoted paths of the collection (entity rules).
    pub promoted: &'a HashSet<String>,
    /// Fields closed as secret.
    pub secret: &'a HashSet<String>,
    /// Enable the built-in Hearst patterns.
    pub native_hearst: bool,
}

impl Default for ExtractOpts<'_> {
    fn default() -> Self {
        static EMPTY: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
        ExtractOpts {
            doc: None,
            promoted: EMPTY.get_or_init(HashSet::new),
            secret: EMPTY.get_or_init(HashSet::new),
            native_hearst: true,
        }
    }
}

/// One aggregated mention after longest-match selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MentionItem {
    /// Folded key (normalized spaces).
    pub key: String,
    /// Most frequent NFC surface form.
    pub surface: String,
    /// `term`, `phrase` or `acronym`.
    pub kind: &'static str,
    /// Number of occurrences selected.
    pub count: u32,
    /// Token index of the first occurrence.
    pub first: u32,
    /// Distinct sentence indices where the mention appears (sorted).
    pub sentences: Vec<u32>,
}

/// Result of extracting one note.
#[derive(Debug, Default)]
pub(crate) struct Extraction {
    /// Aggregated mentions ordered `(count desc, first asc, key asc)`, capped at 32.
    pub mentions: Vec<MentionItem>,
    /// Raw IS_A edges from Hearst/boot patterns (keys are pre-alias).
    pub is_a: Vec<IsAEdge>,
}

/// True when the surface is a 2..=8 ASCII-letter upper-case acronym token.
pub(crate) fn is_acronym(surface: &str) -> bool {
    let n = surface.chars().count();
    (2..=8).contains(&n) && surface.chars().all(|c| c.is_ascii_uppercase())
}

/// Kind of a mention from its surface: acronym, phrase or term.
pub(crate) fn kind_of(surface: &str) -> &'static str {
    if surface.chars().any(char::is_whitespace) {
        "phrase"
    } else if is_acronym(surface) {
        "acronym"
    } else {
        "term"
    }
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..].iter().all(u8::is_ascii_digit)
}

fn is_url(s: &str) -> bool {
    s.contains("://") || s.starts_with("www.")
}

fn key_filter(key: &str, surface: &str) -> bool {
    if key.is_empty()
        || key.chars().count() > MAX_CONCEPT_CHARS
        || key.split_whitespace().count() > MAX_CONCEPT_WORDS
        || !key.chars().any(char::is_alphabetic)
    {
        return false;
    }
    if crate::secrets::value_signal(surface).is_some()
        || crate::secrets::value_signal(key).is_some()
    {
        return false;
    }
    let trimmed = surface.trim();
    !(Uuid::parse_str(trimmed).is_ok() || is_date(trimmed) || is_url(trimmed))
}

/// Normalizes a short entity value into `(key, surface, kind)` or `None` when filtered.
pub(crate) fn key_from_value(value: &str) -> Option<(String, String, &'static str)> {
    let t = value.trim();
    if t.is_empty()
        || t.chars().count() > MAX_CONCEPT_CHARS
        || t.split_whitespace().count() > MAX_CONCEPT_WORDS
        || !t.chars().any(char::is_alphabetic)
        || crate::secrets::value_signal(t).is_some()
    {
        return None;
    }
    let toks = crate::engine::lexical::tokenize(t);
    if toks.is_empty() || toks[0].stop || toks[toks.len() - 1].stop {
        return None;
    }
    let key = toks
        .iter()
        .map(|x| x.folded.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let surface: String = t.nfc().collect();
    if !key_filter(&key, &surface) {
        return None;
    }
    let kind = kind_of(&surface);
    Some((key, surface, kind))
}

/// Normalizes a raw candidate span: trims leading/trailing function words and returns its key,
/// NFC surface and token bounds (indexes into `tokens`).
fn normalize_span(
    text: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
) -> Option<(usize, usize, String, String)> {
    if start >= end || tokens[start].stop || tokens[end - 1].stop {
        return None;
    }
    let key = tokens[start..end]
        .iter()
        .map(|t| t.folded.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let surface: String = text[tokens[start].start..tokens[end - 1].end]
        .nfc()
        .collect();
    if !key_filter(&key, &surface) {
        return None;
    }
    Some((start, end, key, surface))
}

/// Gazetteer keys: learned keys plus short entity values of the record's own document.
fn gazetteer_keys(state: &KgState, opts: &ExtractOpts<'_>, tokens: &[Token]) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = state.gazetteer.keys().cloned().collect();
    let Some(doc) = opts.doc else { return out };
    let mut keys: Vec<&String> = doc.keys().filter(|k| !k.starts_with('_')).collect();
    keys.sort();
    for k in keys {
        if opts.secret.contains(k) || crate::secrets::path_is_secret(k) {
            continue;
        }
        let named = ENTITY_FIELDS.contains(&fold(k).as_str()) || opts.promoted.contains(k);
        if !named {
            continue;
        }
        let values: Vec<&str> = match &doc[k] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) if (1..=20).contains(&a.len()) => {
                a.iter().filter_map(Value::as_str).collect()
            }
            _ => continue,
        };
        for s in values {
            if let Some((key, _, _)) = key_from_value(s) {
                out.insert(key);
            }
        }
    }
    let _ = tokens;
    out
}

#[derive(Debug, Clone)]
struct Cand {
    start: usize,
    end: usize,
    key: String,
    surface: String,
    priority: usize,
}

fn add_cand(
    out: &mut Vec<Cand>,
    text: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    priority: usize,
    secret_spans: &[(usize, usize)],
) {
    if let Some((start, end, key, surface)) = normalize_span(text, tokens, start, end) {
        let (a, b) = (tokens[start].start, tokens[end - 1].end);
        if secret_spans.iter().any(|&(x, y)| a < y && x < b) {
            return;
        }
        out.push(Cand {
            start,
            end,
            key,
            surface,
            priority,
        });
    }
}

/// Byte ranges of whitespace-separated chunks of the note that look like a credential.
fn secret_spans(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < text.len() {
        let c = text[i..].chars().next().unwrap_or('\0');
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        let start = i;
        while i < text.len() {
            let c = text[i..].chars().next().unwrap_or('\0');
            if c.is_whitespace() {
                break;
            }
            i += c.len_utf8();
        }
        let raw = &text[start..i];
        let trimmed = raw.trim_matches(|c: char| ",;:()[]{}\"'«»“”".contains(c));
        if crate::secrets::value_signal(trimmed).is_some() {
            out.push((start, i));
        }
    }
    out
}

/// Quote inner byte ranges using straight, curly and guillemet quotes.
fn quote_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let (close, extra) = match c {
            '"' => ('"', 0),
            '“' => ('”', 0),
            '«' => ('»', 0),
            _ => continue,
        };
        let start = i + c.len_utf8();
        let mut end = None;
        let mut prev = start;
        for (j, cj) in chars.by_ref() {
            let _ = prev;
            prev = j + cj.len_utf8();
            if cj == close {
                end = Some(j);
                // Consume the remainder of close char (single char delimiters).
                let _ = extra;
                break;
            }
        }
        if let Some(end) = end
            && end > start
        {
            out.push((start, end));
        }
    }
    out
}

/// Extracts mentions and raw IS_A edges from one note.
pub(crate) fn extract(
    text: &str,
    tokens: &[Token],
    state: &KgState,
    opts: &ExtractOpts<'_>,
) -> Extraction {
    let gaz = gazetteer_keys(state, opts, tokens);
    let secrets = secret_spans(text);
    let mut cands: Vec<Cand> = Vec::new();
    // 1. Gazetteer, longest match first.
    for i in 0..tokens.len() {
        let sentence = tokens[i].sentence;
        let mut max_end = i;
        while max_end < tokens.len()
            && max_end - i < MAX_CONCEPT_WORDS
            && tokens[max_end].sentence == sentence
        {
            if max_end > i
                && !text[tokens[max_end - 1].end..tokens[max_end].start]
                    .chars()
                    .all(char::is_whitespace)
            {
                break;
            }
            max_end += 1;
        }
        for end in (i + 1..=max_end).rev() {
            let key = tokens[i..end]
                .iter()
                .map(|t| t.folded.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if gaz.contains(&key) {
                add_cand(&mut cands, text, tokens, i, end, 0, &secrets);
                break;
            }
        }
    }
    // 2. Hearst noun phrases and IS_A edges.
    let h = hearst::extract(text, tokens, &state.patterns, opts.native_hearst);
    for np in &h.nps {
        add_cand(&mut cands, text, tokens, np.start, np.end, 1, &secrets);
    }
    // 3. Quotes.
    for (a, b) in quote_ranges(text) {
        let inside: Vec<usize> = tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| t.start >= a && t.end <= b)
            .map(|(i, _)| i)
            .collect();
        if (1..=MAX_CONCEPT_WORDS).contains(&inside.len()) {
            // The tokens must be consecutive in the global stream.
            if inside.windows(2).all(|w| w[1] == w[0] + 1) {
                add_cand(
                    &mut cands,
                    text,
                    tokens,
                    inside[0],
                    *inside.last().unwrap_or(&inside[0]) + 1,
                    2,
                    &secrets,
                );
            }
        }
    }
    // 4. Acronyms.
    for (i, t) in tokens.iter().enumerate() {
        let raw = &text[t.start..t.end];
        if is_acronym(raw) {
            add_cand(&mut cands, text, tokens, i, i + 1, 3, &secrets);
        }
    }
    // 5. Capitalized phrases.
    let mut first_of_sentence: BTreeMap<u32, usize> = BTreeMap::new();
    for (i, t) in tokens.iter().enumerate() {
        first_of_sentence.entry(t.sentence).or_insert(i);
    }
    let mut mid_cap: HashSet<String> = HashSet::new();
    for (i, t) in tokens.iter().enumerate() {
        let first = first_of_sentence
            .get(&t.sentence)
            .copied()
            .unwrap_or(usize::MAX);
        if t.capital && i != first {
            mid_cap.insert(t.folded.clone());
        }
    }
    let mut i = 0usize;
    while i < tokens.len() {
        let t = &tokens[i];
        if !(t.capital && !t.stop) {
            i += 1;
            continue;
        }
        let sentence = t.sentence;
        let start = i;
        let mut end = i + 1;
        while end < tokens.len() && end - start < MAX_CONCEPT_WORDS {
            let n = &tokens[end];
            if n.sentence != sentence {
                break;
            }
            let prev = &tokens[end - 1];
            if !text[prev.end..n.start].chars().all(char::is_whitespace) {
                break;
            }
            if !n.stop && n.capital {
                end += 1;
                continue;
            }
            // Internal lowercase connector followed by another capitalized content token.
            if n.stop && !n.capital && CONNECTORS.contains(&n.folded.as_str()) {
                let Some(next) = tokens.get(end + 1) else {
                    break;
                };
                if next.sentence == sentence
                    && !next.stop
                    && next.capital
                    && text[n.end..next.start].chars().all(char::is_whitespace)
                    && end + 1 - start < MAX_CONCEPT_WORDS
                {
                    end += 2;
                    continue;
                }
            }
            break;
        }
        // A single capitalized token at sentence start is dropped unless it is also capitalized
        // mid-sentence elsewhere in the note, or matches the gazetteer.
        let single = end == start + 1;
        let at_start = first_of_sentence.get(&sentence).copied() == Some(start);
        let key = tokens[start..end]
            .iter()
            .map(|x| x.folded.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if single && at_start && !mid_cap.contains(&tokens[start].folded) && !gaz.contains(&key) {
            i = end;
            continue;
        }
        add_cand(&mut cands, text, tokens, start, end, 4, &secrets);
        i = end;
    }
    // Longest match wins; equal length resolves by source priority, then position.
    cands.sort_by(|a, b| {
        (b.end - b.start)
            .cmp(&(a.end - a.start))
            .then(a.priority.cmp(&b.priority))
            .then(a.start.cmp(&b.start))
            .then(a.key.cmp(&b.key))
    });
    let mut occupied = vec![false; tokens.len()];
    let mut selected: Vec<Cand> = Vec::new();
    for c in cands {
        if occupied[c.start..c.end].iter().any(|o| *o) {
            continue;
        }
        for o in &mut occupied[c.start..c.end] {
            *o = true;
        }
        selected.push(c);
    }
    selected.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    // Aggregate occurrences by key.
    struct Agg {
        count: u32,
        first: u32,
        surfaces: BTreeMap<String, (u32, u32)>, // surface -> (count, first_start)
        sentences: BTreeSet<u32>,
    }
    let mut agg: BTreeMap<String, Agg> = BTreeMap::new();
    for c in &selected {
        let sentence = tokens[c.start].sentence;
        let e = agg.entry(c.key.clone()).or_insert_with(|| Agg {
            count: 0,
            first: c.start as u32,
            surfaces: BTreeMap::new(),
            sentences: BTreeSet::new(),
        });
        e.count += 1;
        e.first = e.first.min(c.start as u32);
        e.sentences.insert(sentence);
        let s = e
            .surfaces
            .entry(c.surface.clone())
            .or_insert((0, c.start as u32));
        s.0 += 1;
    }
    let mut mentions: Vec<MentionItem> = agg
        .into_iter()
        .map(|(key, a)| {
            let surface = a
                .surfaces
                .iter()
                .max_by(|(sa, (ca, fa)), (sb, (cb, fb))| {
                    ca.cmp(cb).then(fb.cmp(fa)).then(sb.cmp(sa))
                })
                .map(|(s, _)| s.clone())
                .unwrap_or_else(|| key.clone());
            let kind = kind_of(&surface);
            MentionItem {
                key,
                surface,
                kind,
                count: a.count,
                first: a.first,
                sentences: a.sentences.into_iter().collect(),
            }
        })
        .collect();
    mentions.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(a.first.cmp(&b.first))
            .then(a.key.cmp(&b.key))
    });
    mentions.truncate(MAX_CONCEPTS);
    Extraction {
        mentions,
        is_a: h.edges,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::engine::lexical::tokenize;

    fn state() -> KgState {
        KgState::default()
    }

    fn run(text: &str) -> Extraction {
        let tokens = tokenize(text);
        extract(text, &tokens, &state(), &ExtractOpts::default())
    }

    fn keys(text: &str) -> Vec<String> {
        run(text).mentions.into_iter().map(|m| m.key).collect()
    }

    // @id TEST-UNIT-kg-023 @fr FR-135 @type UNIT
    #[test]
    fn sources_cover_mid_sentence_capital_siglas_quotes_and_sentence_start_rule() {
        let e = run(
            r#"O projeto "Rede Azul" usa IA e processa dados na NASA. Projeto Azul avança. Azul."#,
        );
        let got: Vec<&str> = e.mentions.iter().map(|m| m.key.as_str()).collect();
        assert!(got.contains(&"rede azul"), "{got:?}");
        assert!(got.contains(&"ia"), "{got:?}");
        assert!(got.contains(&"nasa"), "{got:?}");
        assert!(got.contains(&"projeto azul"), "{got:?}");
        // "Projeto" alone at sentence start is dropped; "Azul" appears capitalized mid-sentence.
        assert!(!got.contains(&"projeto"), "{got:?}");
        let ia = e.mentions.iter().find(|m| m.key == "ia").unwrap();
        assert_eq!(ia.kind, "acronym");
        let rede = e.mentions.iter().find(|m| m.key == "rede azul").unwrap();
        assert_eq!(rede.kind, "phrase");
    }

    // @id TEST-UNIT-kg-024 @fr FR-135 @type UNIT
    #[test]
    fn gazetteer_matches_the_longest_document_and_learned_value() {
        let doc = serde_json::json!({"author": "Frank Herbert", "tags": ["Duna"]});
        let doc = doc.as_object().unwrap();
        let opts = ExtractOpts {
            doc: Some(doc),
            ..ExtractOpts::default()
        };
        let mut st = state();
        st.gazetteer.insert(
            "arrakis".into(),
            super::super::GazEntry {
                surface: "Arrakis".into(),
                kind: "term".into(),
            },
        );
        let text = "Frank Herbert escreveu sobre Duna, Arrakis fica longe.";
        let e = extract(text, &tokenize(text), &st, &opts);
        let got: Vec<&str> = e.mentions.iter().map(|m| m.key.as_str()).collect();
        assert!(got.contains(&"frank herbert"), "{got:?}");
        assert!(got.contains(&"duna"), "{got:?}");
        assert!(got.contains(&"arrakis"), "{got:?}");
    }

    // @id TEST-UNIT-kg-025 @fr FR-135 @type UNIT
    #[test]
    fn filters_reject_stopword_edges_long_keys_ids_urls_dates_numbers_and_secrets() {
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let text = format!(
            r#""the cat" e "a b c d e f" em 2020-01-01 visite https://example.org e 018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27 e {secret} e 12345."#
        );
        let got = keys(&text);
        assert!(got.is_empty(), "{got:?}");
        assert_eq!(keys("A capivara é um mamífero.").len(), 2);
    }

    // @id TEST-UNIT-kg-026 @fr FR-135 @type UNIT
    #[test]
    fn dedupe_surface_order_and_cap_are_deterministic() {
        let e = run("Capivara capivara CAPIVARA. Capivara.");
        let m = &e.mentions[0];
        assert_eq!(m.key, "capivara");
        assert_eq!(m.surface, "Capivara");
        assert_eq!(m.count, 3);
        assert_eq!(
            e.mentions,
            run("Capivara capivara CAPIVARA. Capivara.").mentions
        );
        // More than 32 distinct capitalized mid-sentence terms: the cap holds and is stable.
        let many = (0..40)
            .map(|i| format!("Termo{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let a = run(&many);
        let b = run(&many);
        assert!(a.mentions.len() <= MAX_CONCEPTS);
        assert_eq!(
            a.mentions.iter().map(|m| &m.key).collect::<Vec<_>>(),
            b.mentions.iter().map(|m| &m.key).collect::<Vec<_>>()
        );
    }
}
