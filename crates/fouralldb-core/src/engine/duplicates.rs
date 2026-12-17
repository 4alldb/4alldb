// SPDX-License-Identifier: AGPL-3.0-only
//! Near-duplicate binaries (ADR-0043, FR-109): `MinHash` over the chunk hashes the upload already
//! computed, banded (LSH) so only likely pairs are compared. Identical bytes are one stored
//! binary, so only different content that shares chunks shows up.

use super::discover::Insight;
use super::kv::{ATTACHMENTS, Kv, NOTES};
use super::records::{binary_chunks, load_doc};
use super::{DbError, kv};
use crate::cypher::Uuid;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

const BANDS: usize = 16;
const ROWS: usize = 4;
/// Jaccard similarity of the chunk sets from which two binaries are reported.
const MIN_SIMILARITY: f64 = 0.5;
const MAX_REPORTED: usize = 20;

/// Text near-duplicates (FR-124): word shingles, MinHash and the same banded LSH.
const TEXT_BANDS: usize = 16;
const TEXT_ROWS: usize = 4;
const TEXT_HASHES: usize = TEXT_BANDS * TEXT_ROWS;
const SHINGLE: usize = 5;
const TEXT_MIN_SHINGLES: usize = 10;
const TEXT_MAX_TOKENS: usize = 20_000;
const TEXT_MIN_SIMILARITY: f64 = 0.5;
const TEXT_METHOD: &str = "minhash-text-v1";
const PAGE_METHOD: &str = "exact-text-v1";

/// Smallest value of each of `BANDS * ROWS` hash functions over the chunk hashes. A chunk hash
/// is already uniform, so two of its words combine into each function.
fn sketch(chunks: &HashSet<[u8; 32]>) -> [u64; BANDS * ROWS] {
    let mut min = [u64::MAX; BANDS * ROWS];
    let word = |c: &[u8; 32], at: usize| {
        let mut w = [0u8; 8];
        w.copy_from_slice(&c[at..at + 8]);
        u64::from_le_bytes(w)
    };
    for c in chunks {
        let (a, b) = (word(c, 0), word(c, 8) | 1);
        for (i, m) in min.iter_mut().enumerate() {
            *m = (*m).min(a.wrapping_add((i as u64).wrapping_mul(b)));
        }
    }
    min
}

/// Folded words, with CJK characters split one by one so a run of them still makes shingles.
fn text_tokens(text: &str) -> Vec<String> {
    let folded = crate::embed::fold(text);
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    for c in folded.chars() {
        if !c.is_alphanumeric() {
            flush(&mut cur, &mut out);
        } else if is_cjk(c) {
            flush(&mut cur, &mut out);
            out.push(c.to_string());
        } else {
            cur.push(c);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Set of 64-bit hashes of word shingles; `None` when the text is too short to compare.
fn text_shingles(text: &str) -> Option<HashSet<u64>> {
    let tokens = text_tokens(text);
    if tokens.len() < SHINGLE + TEXT_MIN_SHINGLES - 1 {
        return None;
    }
    let take = tokens.len().min(TEXT_MAX_TOKENS);
    let mut out = HashSet::new();
    for window in tokens[..take].windows(SHINGLE) {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for w in window {
            h ^= fnv1a(w.as_bytes());
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out.insert(h);
    }
    (out.len() >= TEXT_MIN_SHINGLES).then_some(out)
}

fn text_sketch(shingles: &HashSet<u64>) -> [u64; TEXT_HASHES] {
    let mut min = [u64::MAX; TEXT_HASHES];
    for &h in shingles {
        let (a, b) = (h, h.rotate_left(17) | 1);
        for (i, m) in min.iter_mut().enumerate() {
            *m = (*m).min(a.wrapping_add((i as u64).wrapping_mul(b)));
        }
    }
    min
}

fn note_of(kv: &dyn Kv, id: Uuid) -> Result<Option<String>, DbError> {
    Ok(kv
        .get(NOTES, &id.into_bytes())?
        .map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// A readable label for an insight: `source.name` (plus page) when safe, else the short ID.
fn label_of(kv: &dyn Kv, coll: &str, id: Uuid) -> Result<String, DbError> {
    let fallback = id.to_string();
    let short: String = fallback.chars().take(12).collect();
    let Some(d) = load_doc(kv, coll, id)? else {
        return Ok(short);
    };
    let name = d
        .get("source")
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .filter(|n| crate::secrets::value_signal(n).is_none() && !n.contains('@'));
    let page = d.get("page").and_then(Value::as_u64);
    Ok(match (name, page) {
        (Some(n), Some(p)) => format!("{n}:{p}"),
        (Some(n), None) => n.to_owned(),
        _ => short,
    })
}

/// Near-duplicate notes/pages from word shingles (FR-124).
pub(crate) fn text_insights(
    kv: &dyn Kv,
    coll: &str,
    ids: &[Uuid],
) -> Result<Vec<Insight>, DbError> {
    let mut files: Vec<(String, HashSet<u64>)> = Vec::new();
    for &id in ids {
        let Some(note) = note_of(kv, id)? else {
            continue;
        };
        if crate::secrets::value_signal(&note).is_some() {
            continue;
        }
        let Some(shingles) = text_shingles(&note) else {
            continue;
        };
        let label = label_of(kv, coll, id)?;
        files.push((label, shingles));
    }
    let mut buckets: HashMap<(usize, [u64; TEXT_ROWS]), Vec<usize>> = HashMap::new();
    for (i, (_, shingles)) in files.iter().enumerate() {
        for (band, rows) in text_sketch(shingles)
            .as_chunks::<TEXT_ROWS>()
            .0
            .iter()
            .enumerate()
        {
            buckets.entry((band, *rows)).or_default().push(i);
        }
    }
    let pairs: HashSet<(usize, usize)> = buckets
        .values()
        .flat_map(|b| {
            b.iter()
                .enumerate()
                .flat_map(|(n, a)| b[n + 1..].iter().map(|b| (*a, *b)))
        })
        .collect();
    let mut out: Vec<Insight> = pairs
        .into_iter()
        .filter_map(|(a, b)| {
            let ((na, sa), (nb, sb)) = (&files[a], &files[b]);
            let shared = sa.intersection(sb).count();
            let score = shared as f64 / (sa.len() + sb.len() - shared).max(1) as f64;
            let (x, y) = if na <= nb { (na, nb) } else { (nb, na) };
            (score >= TEXT_MIN_SIMILARITY).then(|| Insight {
                kind: "duplicate_text",
                subject: format!("{x} ~ {y}"),
                score: (score * 1000.0).round() / 1000.0,
                support: shared as u64,
                state: None,
                method: TEXT_METHOD,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.subject.cmp(&b.subject)));
    out.truncate(MAX_REPORTED);
    Ok(out)
}

/// Exact duplicate pages/notes (FR-124): `DOC.ingest.text_hash` when present, else the folded note.
pub(crate) fn page_insights(
    kv: &dyn Kv,
    coll: &str,
    ids: &[Uuid],
) -> Result<Vec<Insight>, DbError> {
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for &id in ids {
        let Some(note) = note_of(kv, id)? else {
            continue;
        };
        if note.trim().is_empty() || crate::secrets::value_signal(&note).is_some() {
            continue;
        }
        let tokens = text_tokens(&note);
        let doc = load_doc(kv, coll, id)?;
        let declared = doc
            .as_ref()
            .and_then(|d| d.get("ingest"))
            .and_then(|i| i.get("text_hash"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if declared.is_none() && tokens.len() < 5 {
            continue;
        }
        let key = match declared {
            Some(h) => format!("declared:{h}"),
            None => {
                let folded = tokens.join(" ");
                format!("note:{}", blake3::hash(folded.as_bytes()).to_hex())
            }
        };
        groups.entry(key).or_default().push(label_of(kv, coll, id)?);
    }
    let mut out: Vec<Insight> = groups
        .into_values()
        .filter(|labels| labels.len() >= 2)
        .map(|mut labels| {
            labels.sort();
            labels.dedup();
            Insight {
                kind: "duplicate_page",
                subject: labels.join(" ~ "),
                score: 1.0,
                support: labels.len() as u64,
                state: None,
                method: PAGE_METHOD,
            }
        })
        .collect();
    out.sort_by(|a, b| b.support.cmp(&a.support).then(a.subject.cmp(&b.subject)));
    out.truncate(MAX_REPORTED);
    Ok(out)
}

pub(crate) fn insights(kv: &dyn Kv, ids: &[Uuid]) -> Result<Vec<Insight>, DbError> {
    // One entry per stored binary, keyed by hash.
    let mut found: BTreeMap<String, (String, HashSet<[u8; 32]>)> = BTreeMap::new();
    for id in ids {
        let Some(hash) = kv::json_get::<Value>(kv, ATTACHMENTS, &id.into_bytes())?
            .and_then(|a| a["hash"].as_str().map(str::to_owned))
        else {
            continue;
        };
        if found.contains_key(&hash) {
            continue;
        }
        let Some((meta, chunks)) = binary_chunks(kv, &hash)? else {
            continue;
        };
        let name = meta
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| crate::secrets::value_signal(n).is_none())
            .map_or_else(|| hash.chars().take(12).collect(), str::to_owned);
        found.insert(hash, (name, chunks.into_iter().map(|(h, _)| h).collect()));
    }
    let files: Vec<_> = found.into_values().collect();
    let mut buckets: HashMap<(usize, [u64; ROWS]), Vec<usize>> = HashMap::new();
    for (i, (_, chunks)) in files.iter().enumerate() {
        for (band, rows) in sketch(chunks).as_chunks::<ROWS>().0.iter().enumerate() {
            buckets.entry((band, *rows)).or_default().push(i);
        }
    }
    let pairs: HashSet<(usize, usize)> = buckets
        .values()
        .flat_map(|b| {
            b.iter()
                .enumerate()
                .flat_map(|(n, a)| b[n + 1..].iter().map(|b| (*a, *b)))
        })
        .collect();
    let mut out: Vec<Insight> = pairs
        .into_iter()
        .filter_map(|(a, b)| {
            let ((na, ca), (nb, cb)) = (&files[a], &files[b]);
            let shared = ca.intersection(cb).count();
            let score = shared as f64 / (ca.len() + cb.len() - shared).max(1) as f64;
            let (x, y) = if na <= nb { (na, nb) } else { (nb, na) };
            (score >= MIN_SIMILARITY).then(|| Insight {
                kind: "duplicate",
                subject: format!("{x} ~ {y}"),
                score: (score * 1000.0).round() / 1000.0,
                support: shared as u64,
                state: None,
                method: "minhash-v1",
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.subject.cmp(&b.subject)));
    out.truncate(MAX_REPORTED);
    Ok(out)
}
