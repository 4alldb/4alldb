// SPDX-License-Identifier: AGPL-3.0-only
//! Near-duplicate binaries (ADR-0043, FR-109): `MinHash` over the chunk hashes the upload already
//! computed, banded (LSH) so only likely pairs are compared. Identical bytes are one stored
//! binary, so only different content that shares chunks shows up.

use super::discover::Insight;
use super::kv::{ATTACHMENTS, Kv};
use super::records::binary_chunks;
use super::{DbError, kv};
use crate::cypher::Uuid;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

const BANDS: usize = 16;
const ROWS: usize = 4;
/// Jaccard similarity of the chunk sets from which two binaries are reported.
const MIN_SIMILARITY: f64 = 0.5;
const MAX_REPORTED: usize = 20;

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
