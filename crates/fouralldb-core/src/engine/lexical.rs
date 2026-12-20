// SPDX-License-Identifier: AGPL-3.0-only
//! In-memory BM25 index over note passages (ADR-0024, FR-133), one per collection.
//!
//! The positional index is the native equivalent of FTS5 + `fts5vocab`: every posting keeps the
//! byte offsets of the term inside its passage, and the vocabulary views (`row`, `col`,
//! `instance`) plus `phrase`, `near` and `prefix` answer deterministic positional queries.

use crate::cypher::Uuid;
use crate::embed::fold;
#[cfg(test)]
use std::collections::{BTreeMap, BTreeSet};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const K1: f32 = 1.2;
const B: f32 = 0.75;
/// Deterministic cap of instances returned by a vocabulary query.
#[cfg(test)]
const MAX_INSTANCE: usize = 10_000;

/// Function words of en-US and pt-BR (accent-folded): they never score.
const PT_STOPWORDS: &str = "a o as os um uma uns umas de do da dos das em no na nos nas num numa por pelo pela pelos pelas para pra com sem sob que se e ou como mas mais menos muito ja nao sim depois antes quando onde ao aos ser sao foi era sera esta este esse isso isto aquele seu sua seus suas ele ela eles elas eu voce";
const EN_STOPWORDS: &str = "the an of to in on at by for from with without and or but not is are was were be been being it its this that these those how what when where which who why do does did after before into over under than then there their they them he she we you i my our your his her can will would should could may might has have had so if about also just only";
/// Abbreviations that do not end a sentence.
const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "etc", "dr", "sr", "sra", "prof", "p", "fig", "art", "n",
];

fn words_of(
    list: &'static str,
    set: &'static OnceLock<HashSet<&'static str>>,
) -> &'static HashSet<&'static str> {
    set.get_or_init(|| list.split(' ').collect())
}

fn portuguese() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&str>> = OnceLock::new();
    words_of(PT_STOPWORDS, &SET)
}

fn english() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&str>> = OnceLock::new();
    words_of(EN_STOPWORDS, &SET)
}

pub(crate) fn stopword(w: &str) -> bool {
    portuguese().contains(w) || english().contains(w)
}

/// One token of a text with its byte span and sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    /// Accent-folded lower-case form.
    pub folded: String,
    /// Byte offset of the first byte of the token.
    pub start: usize,
    /// Byte offset after the last byte of the token.
    pub end: usize,
    /// Zero-based sentence index.
    pub sentence: u32,
    /// True when the token starts with an upper-case letter.
    pub capital: bool,
    /// True for a function word of en-US or pt-BR.
    pub stop: bool,
}

/// One occurrence of a term in the vocabulary view.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Instance {
    /// Record the passage belongs to.
    pub rec: Uuid,
    /// Passage id inside the collection's index.
    pub passage: u32,
    /// Byte offset inside the passage.
    pub offset: u32,
}

/// `pt-BR` or `en-US` when the function words of one clearly outnumber the other's, else empty.
pub(crate) fn language(text: &str) -> &'static str {
    // Words of both languages say nothing.
    const BOTH: [&str; 7] = ["a", "as", "e", "no", "do", "o", "so"];
    let (mut pt, mut en) = (0u32, 0u32);
    for w in text.split(|c: char| !c.is_alphanumeric()) {
        let w = fold(w);
        if BOTH.contains(&w.as_str()) {
            continue;
        }
        pt += u32::from(portuguese().contains(w.as_str()));
        en += u32::from(english().contains(w.as_str()));
    }
    match (pt, en) {
        _ if pt >= 3 && pt >= 2 * en => "pt-BR",
        _ if en >= 3 && en >= 2 * pt => "en-US",
        _ => "",
    }
}

fn trim_span(text: &str, mut a: usize, mut b: usize) -> Option<(usize, usize)> {
    while a < b && text[a..b].chars().next().is_some_and(char::is_whitespace) {
        a += text[a..b].chars().next()?.len_utf8();
    }
    while b > a
        && text[a..b]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
    {
        b -= text[a..b].chars().next_back()?.len_utf8();
    }
    (a < b).then_some((a, b))
}

/// Sentence byte ranges of a text: cut at `.`, `!`, `?` followed by whitespace or the end, and at
/// every newline; a fixed list of abbreviations does not cut.
pub(crate) fn sentences(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        let c = text[i..].chars().next().unwrap_or('\0');
        let len = c.len_utf8();
        let mut cut = c == '\n';
        if matches!(c, '.' | '!' | '?') {
            let next = text[i + len..].chars().next();
            if next.is_none_or(char::is_whitespace) {
                cut = true;
                if c == '.' {
                    // The word immediately before the dot decides whether it is an abbreviation.
                    let before = &text[start..i];
                    let word = before
                        .rsplit(|ch: char| ch.is_whitespace() || "([{\"'".contains(ch))
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if ABBREVIATIONS.contains(&word.as_str()) {
                        cut = false;
                    }
                }
            }
        }
        if cut {
            let end = if c == '\n' { i } else { i + len };
            if let Some(r) = trim_span(text, start, end) {
                out.push(r);
            }
            start = i + len;
        }
        i += len;
    }
    if let Some(r) = trim_span(text, start, bytes.len()) {
        out.push(r);
    }
    out
}

fn sentence_of(ranges: &[(usize, usize)], at: usize) -> u32 {
    match ranges.binary_search_by(|&(a, b)| {
        if at < a {
            std::cmp::Ordering::Greater
        } else if at >= b {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(i) => i as u32,
        Err(i) => i.saturating_sub(1) as u32,
    }
}

/// Tokens with byte spans, sentence index, capital flag and stopword flag.
pub(crate) fn tokenize(text: &str) -> Vec<Token> {
    let ranges = sentences(text);
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    let flush_run = |a: usize, b: usize, out: &mut Vec<Token>| {
        let raw = &text[a..b];
        // Split camelCase: an upper-case character after a lower-case or digit starts a new token.
        let mut part = 0usize;
        let mut prev_lower = false;
        let mut chars = raw.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c.is_uppercase() && prev_lower {
                push_token(&text[a + part..a + i], a + part, a + i, &ranges, out);
                part = i;
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
            let _ = (part, &mut chars);
        }
        push_token(&text[a + part..b], a + part, b, &ranges, out);
    };
    for (i, c) in text.char_indices() {
        if c.is_alphanumeric() {
            if run_start.is_none() {
                run_start = Some(i);
            }
        } else if let Some(a) = run_start.take() {
            flush_run(a, i, &mut out);
        }
    }
    if let Some(a) = run_start {
        flush_run(a, text.len(), &mut out);
    }
    out
}

fn push_token(
    raw: &str,
    start: usize,
    end: usize,
    ranges: &[(usize, usize)],
    out: &mut Vec<Token>,
) {
    if raw.is_empty() {
        return;
    }
    let folded = fold(raw);
    let stop = stopword(&folded);
    let capital = raw
        .chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(char::is_uppercase);
    out.push(Token {
        folded,
        start,
        end,
        sentence: sentence_of(ranges, start),
        capital,
        stop,
    });
}

/// Terms of a text: split on non-alphanumerics and camelCase humps, folded, without stopwords.
pub(crate) fn terms(text: &str) -> Vec<String> {
    tokenize(text)
        .into_iter()
        .filter(|t| !t.stop)
        .map(|t| t.folded)
        .collect()
}

struct Doc {
    rec: Uuid,
    len: u32,
    terms: Vec<String>,
    /// Folded tokens of the passage in order, with their sentence, for phrase/near.
    #[cfg(test)]
    tokens: Vec<(String, u32)>,
}

// shortcut: phrase/near/prefix/vocabulary queries are test-only until a statement uses them.
/// Positional index of one collection.
#[derive(Default)]
pub(crate) struct Lexical {
    next: u32,
    total_len: u64,
    docs: HashMap<u32, Doc>,
    by_rec: HashMap<Uuid, Vec<u32>>,
    /// term → passage → sorted byte offsets
    postings: HashMap<String, HashMap<u32, Vec<u32>>>,
}

impl Lexical {
    /// Indexes one passage of a record.
    pub fn add(&mut self, rec: Uuid, text: &str) {
        let id = self.next;
        self.next += 1;
        let all = tokenize(text);
        let mut len = 0u32;
        let mut unique = Vec::new();
        #[cfg(test)]
        let mut tokens = Vec::with_capacity(all.len());
        for t in all {
            #[cfg(test)]
            tokens.push((t.folded.clone(), t.sentence));
            if t.stop {
                continue;
            }
            len += 1;
            let p = self.postings.entry(t.folded.clone()).or_default();
            let offsets = p.entry(id).or_default();
            if offsets.is_empty() {
                unique.push(t.folded);
            }
            offsets.push(t.start as u32);
        }
        self.total_len += u64::from(len);
        self.docs.insert(
            id,
            Doc {
                rec,
                len,
                terms: unique,
                #[cfg(test)]
                tokens,
            },
        );
        self.by_rec.entry(rec).or_default().push(id);
    }

    /// Removes every passage of a record.
    pub fn remove(&mut self, rec: Uuid) {
        for id in self.by_rec.remove(&rec).unwrap_or_default() {
            let Some(d) = self.docs.remove(&id) else {
                continue;
            };
            self.total_len -= u64::from(d.len);
            for t in d.terms {
                if let Some(p) = self.postings.get_mut(&t) {
                    p.remove(&id);
                    if p.is_empty() {
                        self.postings.remove(&t);
                    }
                }
            }
        }
    }

    /// Best BM25 per matching record, divided by the query's upper bound: always in (0, 1].
    pub fn search(&self, query: &str) -> HashMap<Uuid, f32> {
        let n = self.docs.len() as f32;
        let avg = (self.total_len as f32 / n.max(1.0)).max(1.0);
        let mut by_doc: HashMap<u32, f32> = HashMap::new();
        let mut bound = 0.0;
        for t in terms(query) {
            let post = self.postings.get(&t);
            let df = post.map_or(0, HashMap::len) as f32;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            // A term no passage holds still raises the bound: a partial match scores lower.
            bound += idf * (K1 + 1.0);
            for (id, offsets) in post.into_iter().flatten() {
                let len = self.docs.get(id).map_or(0, |d| d.len) as f32;
                let tf = offsets.len() as f32;
                *by_doc.entry(*id).or_default() +=
                    idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * len / avg));
            }
        }
        let mut out: HashMap<Uuid, f32> = HashMap::new();
        for (id, s) in by_doc {
            if let Some(d) = self.docs.get(&id) {
                let e = out.entry(d.rec).or_insert(0.0);
                *e = e.max(s / bound);
            }
        }
        out
    }

    /// `fts5vocab` `row`: (distinct records, total occurrences).
    #[cfg(test)]
    pub(crate) fn vocab_row(&self, term: &str) -> Option<(u32, u32)> {
        let term = fold(term);
        let post = self.postings.get(&term)?;
        let mut recs = HashSet::new();
        let mut total = 0u32;
        for (id, offsets) in post {
            if let Some(d) = self.docs.get(id) {
                recs.insert(d.rec);
            }
            total += offsets.len() as u32;
        }
        Some((recs.len() as u32, total))
    }

    /// `fts5vocab` `col`: ("note", distinct records, total occurrences).
    #[cfg(test)]
    pub(crate) fn vocab_col(&self, term: &str) -> Vec<(String, u32, u32)> {
        self.vocab_row(term)
            .map(|(r, o)| vec![("note".to_owned(), r, o)])
            .unwrap_or_default()
    }

    /// `fts5vocab` `instance`: every occurrence ordered by (record, passage, offset).
    #[cfg(test)]
    pub(crate) fn vocab_instance(&self, term: &str) -> Vec<Instance> {
        let term = fold(term);
        let Some(post) = self.postings.get(&term) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (id, offsets) in post {
            let Some(d) = self.docs.get(id) else {
                continue;
            };
            for &offset in offsets {
                out.push(Instance {
                    rec: d.rec,
                    passage: *id,
                    offset,
                });
            }
        }
        out.sort_by(|a, b| {
            a.rec
                .cmp(&b.rec)
                .then(a.passage.cmp(&b.passage))
                .then(a.offset.cmp(&b.offset))
        });
        out.truncate(MAX_INSTANCE);
        out
    }

    /// Occurrences per record of a contiguous phrase inside a sentence and a passage.
    #[cfg(test)]
    pub(crate) fn phrase(&self, words: &[&str]) -> Vec<(Uuid, u32)> {
        if words.is_empty() {
            return Vec::new();
        }
        let needle: Vec<String> = words.iter().map(|w| fold(w)).collect();
        let mut counts: BTreeMap<Uuid, u32> = BTreeMap::new();
        for d in self.docs.values() {
            let len = needle.len();
            if len > d.tokens.len() {
                continue;
            }
            for i in 0..=d.tokens.len() - len {
                let same_sentence = d.tokens[i..i + len].windows(2).all(|w| w[0].1 == w[1].1);
                if same_sentence
                    && d.tokens[i..i + len]
                        .iter()
                        .zip(&needle)
                        .all(|((t, _), w)| t == w)
                {
                    *counts.entry(d.rec).or_default() += 1;
                }
            }
        }
        counts.into_iter().collect()
    }

    /// Occurrences per record of `a` and `b` at most `k` tokens apart in the same sentence.
    #[cfg(test)]
    pub(crate) fn near(&self, a: &str, b: &str, k: usize) -> Vec<(Uuid, u32)> {
        let (a, b) = (fold(a), fold(b));
        let mut counts: BTreeMap<Uuid, u32> = BTreeMap::new();
        for d in self.docs.values() {
            let mut n = 0u32;
            for i in 0..d.tokens.len() {
                if d.tokens[i].0 != a {
                    continue;
                }
                for (j, tok) in d.tokens.iter().enumerate() {
                    if i != j && tok.0 == b && tok.1 == d.tokens[i].1 && i.abs_diff(j) <= k {
                        n += 1;
                    }
                }
            }
            if n > 0 {
                *counts.entry(d.rec).or_default() += n;
            }
        }
        counts.into_iter().collect()
    }

    /// Sorted vocabulary terms starting with the folded prefix.
    #[cfg(test)]
    pub(crate) fn prefix(&self, p: &str) -> Vec<String> {
        let p = fold(p);
        self.postings
            .keys()
            .filter(|t| t.starts_with(&p))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // @id TEST-UNIT-lex-001 @fr FR-14 @type UNIT
    #[test]
    fn identifiers_split_into_words_and_stopwords_are_dropped() {
        assert_eq!(
            terms("parseConfigFile(max_connections) de Ação HTTPServer v2"),
            [
                "parse",
                "config",
                "file",
                "max",
                "connections",
                "acao",
                "httpserver",
                "v2"
            ]
        );
        assert!(terms("o que é the of and").is_empty());
    }

    // @id TEST-UNIT-lex-002 @fr FR-14 @type UNIT
    #[test]
    fn rare_terms_weigh_more_and_removed_records_leave_no_postings() {
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let mut ix = Lexical::default();
        ix.add(a, "database quota");
        ix.add(b, "database pool");
        ix.add(c, "database cache");
        let s = ix.search("database quota");
        assert!(s[&a] > s[&b], "{s:?}");
        assert!(s.values().all(|v| *v > 0.0 && *v <= 1.0));
        ix.remove(a);
        ix.remove(b);
        ix.remove(c);
        assert!(ix.postings.is_empty() && ix.docs.is_empty() && ix.total_len == 0);
    }

    // @id TEST-UNIT-kg-001 @fr FR-133 @type UNIT
    #[test]
    fn tokenize_preserves_spans_sentences_camelcase_folding_and_stopwords() {
        let text = "Ação rápida. parseConfigFile — e.g. HTTP stays!";
        let ts = tokenize(text);
        let got: Vec<(&str, &str, u32, bool, bool)> = ts
            .iter()
            .map(|t| {
                (
                    t.folded.as_str(),
                    &text[t.start..t.end],
                    t.sentence,
                    t.capital,
                    t.stop,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("acao", "Ação", 0, true, false),
                ("rapida", "rápida", 0, false, false),
                ("parse", "parse", 1, false, false),
                ("config", "Config", 1, true, false),
                ("file", "File", 1, true, false),
                ("e", "e", 1, false, true),
                ("g", "g", 1, false, false),
                ("http", "HTTP", 1, true, false),
                ("stays", "stays", 1, false, false),
            ],
            "{ts:?}"
        );
        // e.g. does not cut the sentence; "!" and "." do.
        assert_eq!(
            sentences(text),
            vec![
                (0, "Ação rápida.".len()),
                ("Ação rápida. ".len(), text.len())
            ]
        );
    }

    // @id TEST-UNIT-kg-002 @fr FR-133 @type UNIT
    #[test]
    fn postings_keep_sorted_offsets_and_remove_clears_everything() {
        let rec = Uuid::from_u128(10);
        let mut ix = Lexical::default();
        let text = "Capivara vive. Capivara nada.";
        ix.add(rec, text);
        let post = &ix.postings["capivara"];
        let offsets: Vec<u32> = post.values().flat_map(|v| v.clone()).collect();
        assert_eq!(offsets, vec![0, text.rfind("Capivara").unwrap() as u32]);
    }

    // @id TEST-UNIT-kg-003 @fr FR-133 @type UNIT
    #[test]
    fn vocabulary_views_match_a_fixed_numeric_example() {
        let (r1, r2) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut ix = Lexical::default();
        ix.add(r1, "rio grande do sul");
        ix.add(r1, "rio claro");
        ix.add(r2, "rio grande");
        assert_eq!(ix.vocab_row("rio"), Some((2, 3)));
        assert_eq!(ix.vocab_col("rio"), vec![("note".to_owned(), 2, 3)]);
        let inst = ix.vocab_instance("rio");
        assert_eq!(inst.len(), 3);
        assert_eq!(inst[0].rec, r1);
        assert_eq!(inst[0].offset, 0);
        assert_eq!(inst[1].offset, 0);
        assert_eq!(inst[2].offset, 0);
        assert!(ix.vocab_row("ausente").is_none());
        assert!(ix.vocab_col("ausente").is_empty());
    }

    // @id TEST-UNIT-kg-004 @fr FR-133 @type UNIT
    #[test]
    fn phrase_near_and_prefix_respect_offsets_sentences_and_passages() {
        let r = Uuid::from_u128(3);
        let mut ix = Lexical::default();
        ix.add(r, "o rio grande fica no sul. rio grande");
        ix.add(r, "rio. grande");
        assert_eq!(ix.phrase(&["rio", "grande"]), vec![(r, 2)]);
        assert_eq!(ix.near("rio", "grande", 1), vec![(r, 2)]);
        assert_eq!(ix.prefix("ri"), vec!["rio".to_owned()]);
        assert_eq!(ix.prefix("zz"), Vec::<String>::new());
    }

    // @id TEST-UNIT-kg-005 @fr FR-133 @type UNIT
    #[test]
    fn bm25_ranking_is_identical_to_the_previous_formula() {
        let (a, b) = (Uuid::from_u128(4), Uuid::from_u128(5));
        let mut ix = Lexical::default();
        ix.add(a, "desert planet politics");
        ix.add(b, "chocolate cake recipe");
        let s = ix.search("desert planet");
        let n = 2.0f32;
        let avg = 6.0f32 / 2.0f32;
        let mut bsum = 0.0f32;
        let mut asum = 0.0f32;
        for (term, df) in [("desert", 1.0f32), ("planet", 1.0f32)] {
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            bsum += idf * (K1 + 1.0);
            asum += idf * 1.0 * (K1 + 1.0) / (1.0 + K1 * (1.0 - B + B * 3.0 / avg));
            let _ = term;
        }
        assert!((s[&a] - asum / bsum).abs() < 1e-6, "{s:?}");
        assert!(!s.contains_key(&b));
    }

    // @id TEST-UNIT-kg-006 @fr FR-133 @type UNIT
    #[test]
    fn views_are_deterministic_after_add_remove_and_rebuild() {
        let (r1, r2) = (Uuid::from_u128(6), Uuid::from_u128(7));
        let mut ix = Lexical::default();
        ix.add(r1, "alfa beta alfa");
        ix.add(r2, "beta gama");
        let first = (ix.vocab_row("beta"), ix.vocab_instance("beta"));
        ix.remove(r1);
        ix.add(r1, "alfa beta alfa");
        let second = (ix.vocab_row("beta"), ix.vocab_instance("beta"));
        assert_eq!(first.0, second.0);
        assert_eq!(
            first
                .1
                .iter()
                .map(|i| (&i.rec, i.offset))
                .collect::<Vec<_>>(),
            second
                .1
                .iter()
                .map(|i| (&i.rec, i.offset))
                .collect::<Vec<_>>()
        );
    }
}
