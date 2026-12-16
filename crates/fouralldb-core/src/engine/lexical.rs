// SPDX-License-Identifier: AGPL-3.0-only
//! In-memory BM25 index over note passages (ADR-0024), one per collection.

use crate::cypher::Uuid;
use crate::embed::fold;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const K1: f32 = 1.2;
const B: f32 = 0.75;

/// Function words of en-US and pt-BR (accent-folded): they never score.
const PT_STOPWORDS: &str = "a o as os um uma uns umas de do da dos das em no na nos nas num numa por pelo pela pelos pelas para pra com sem sob que se e ou como mas mais menos muito ja nao sim depois antes quando onde ao aos ser sao foi era sera esta este esse isso isto aquele seu sua seus suas ele ela eles elas eu voce";
const EN_STOPWORDS: &str = "the an of to in on at by for from with without and or but not is are was were be been being it its this that these those how what when where which who why do does did after before into over under than then there their they them he she we you i my our your his her can will would should could may might has have had so if about also just only";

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

fn stopword(w: &str) -> bool {
    portuguese().contains(w) || english().contains(w)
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

/// Terms of a text: split on non-alphanumerics and camelCase humps, folded, without stopwords.
pub(crate) fn terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |w: &str| {
        let w = fold(w);
        if !w.is_empty() && !stopword(&w) {
            out.push(w);
        }
    };
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        let (mut start, mut prev_lower) = (0, false);
        for (i, c) in raw.char_indices() {
            if c.is_uppercase() && prev_lower {
                push(&raw[start..i]);
                start = i;
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        }
        push(&raw[start..]);
    }
    out
}

struct Doc {
    rec: Uuid,
    len: u32,
    terms: Vec<String>,
}

/// Postings of one collection.
#[derive(Default)]
pub(crate) struct Lexical {
    next: u32,
    total_len: u64,
    docs: HashMap<u32, Doc>,
    by_rec: HashMap<Uuid, Vec<u32>>,
    /// term → passage → occurrences
    postings: HashMap<String, HashMap<u32, u32>>,
}

impl Lexical {
    /// Indexes one passage of a record.
    pub fn add(&mut self, rec: Uuid, text: &str) {
        let id = self.next;
        self.next += 1;
        let all = terms(text);
        let len = all.len() as u32;
        let mut unique = Vec::new();
        for t in all {
            let n = self
                .postings
                .entry(t.clone())
                .or_default()
                .entry(id)
                .or_insert(0);
            if *n == 0 {
                unique.push(t);
            }
            *n += 1;
        }
        self.total_len += u64::from(len);
        self.docs.insert(
            id,
            Doc {
                rec,
                len,
                terms: unique,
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
            for (id, tf) in post.into_iter().flatten() {
                let len = self.docs.get(id).map_or(0, |d| d.len) as f32;
                let tf = *tf as f32;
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
}

#[cfg(test)]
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
}
