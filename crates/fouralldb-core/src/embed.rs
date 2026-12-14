// SPDX-License-Identifier: AGPL-3.0-only
//! Built-in embedding model (FR-12, ADR-0005): static token table + hashed character n-grams.

use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

static TABLE_BYTES: &[u8] = include_bytes!("../assets/potion-base-8M.i8.bin");
static TABLE: OnceLock<Option<Table>> = OnceLock::new();
static MULTI_BYTES: &[u8] = include_bytes!("../assets/potion-multilingual.i8.bin");
static MULTI: OnceLock<Option<Table>> = OnceLock::new();

const HASH_DIMS: usize = 512;
const NGRAM_WEIGHT: f32 = 0.5;

/// Static token table (int8 rows with one scale per row).
#[derive(Debug)]
struct Table {
    dims: usize,
    index: HashMap<String, u32>,
    scales: Vec<f32>,
    rows: &'static [u8],
    mean_norm: f32,
}

impl Table {
    fn parse(b: &'static [u8]) -> Option<Table> {
        let rest = b.strip_prefix(b"4AEMB1")?;
        let dims = u16::from_le_bytes(rest.get(0..2)?.try_into().ok()?) as usize;
        let vocab = u32::from_le_bytes(rest.get(2..6)?.try_into().ok()?) as usize;
        let mut pos = 6;
        let mut index = HashMap::with_capacity(vocab);
        for i in 0..vocab {
            let len = *rest.get(pos)? as usize;
            let word = std::str::from_utf8(rest.get(pos + 1..pos + 1 + len)?).ok()?;
            index.insert(word.to_owned(), i as u32);
            pos += 1 + len;
        }
        let scales: Vec<f32> = rest
            .get(pos..pos + 4 * vocab)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        pos += 4 * vocab;
        let rows = rest.get(pos..pos + vocab * dims)?;
        let mut t = Table {
            dims,
            index,
            scales,
            rows,
            mean_norm: 1.0,
        };
        let sample = vocab.min(2000);
        let total: f32 = (0..sample).map(|i| norm(&t.row(i as u32))).sum();
        t.mean_norm = if sample > 0 {
            total / sample as f32
        } else {
            1.0
        };
        Some(t)
    }

    fn row(&self, i: u32) -> Vec<f32> {
        let i = i as usize;
        let s = self.scales[i];
        self.rows[i * self.dims..(i + 1) * self.dims]
            .iter()
            .map(|&q| (q as i8) as f32 * s)
            .collect()
    }

    /// Greedy longest-match WordPiece; `None` when the word cannot be segmented.
    fn wordpiece(&self, word: &str) -> Option<Vec<u32>> {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() > 100 {
            return None;
        }
        let mut out = Vec::new();
        let mut start = 0;
        while start < chars.len() {
            let mut end = chars.len();
            let mut found = None;
            while start < end {
                let piece: String = chars[start..end].iter().collect();
                let key = if start > 0 {
                    format!("##{piece}")
                } else {
                    piece
                };
                if let Some(&id) = self.index.get(&key) {
                    found = Some(id);
                    break;
                }
                end -= 1;
            }
            out.push(found?);
            start = end;
        }
        Some(out)
    }
}

fn table() -> Option<&'static Table> {
    TABLE.get_or_init(|| Table::parse(TABLE_BYTES)).as_ref()
}

fn multi_table() -> Option<&'static Table> {
    MULTI.get_or_init(|| Table::parse(MULTI_BYTES)).as_ref()
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Table,
    Multilingual,
    Hashing,
}

/// A text embedding model that runs on the CPU without network access.
#[derive(Debug, Clone)]
pub struct EmbeddingModel {
    name: String,
    version: u32,
    dims: usize,
    kind: Kind,
}

impl EmbeddingModel {
    /// The default model shipped inside the executable (multilingual, version 2).
    pub fn builtin() -> Self {
        Self::multilingual()
    }

    /// The English-only model of version 1 (ADR-0005), kept as the evaluation baseline.
    pub fn english() -> Self {
        match table() {
            Some(t) => EmbeddingModel {
                name: "potion-base-8M-i8+ngram".into(),
                version: 1,
                dims: t.dims,
                kind: Kind::Table,
            },
            None => Self::hashing(),
        }
    }

    /// Multilingual model (pruned potion-multilingual-128M, ADR-0019); falls back to hashing if unreadable.
    pub fn multilingual() -> Self {
        match multi_table() {
            Some(t) => EmbeddingModel {
                name: "potion-multilingual-i8+ngram".into(),
                version: 2,
                dims: t.dims,
                kind: Kind::Multilingual,
            },
            None => Self::hashing(),
        }
    }

    /// The pure hashing fallback model (512 dimensions, no synonyms).
    pub fn hashing() -> Self {
        EmbeddingModel {
            name: "hash-512".into(),
            version: 1,
            dims: HASH_DIMS,
            kind: Kind::Hashing,
        }
    }

    /// Model name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Model version; vectors of different versions are never compared (FR-15).
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Vector dimension.
    pub fn dims(&self) -> usize {
        self.dims
    }

    /// Embeds `text` into a unit-length vector (a zero vector only for text without any token).
    pub fn embed(&self, text: &str) -> Vec<f32> {
        let words = pre_tokenize(text);
        let mut acc = vec![0f32; self.dims];
        let tab = match self.kind {
            Kind::Table => table(),
            Kind::Multilingual => multi_table(),
            Kind::Hashing => None,
        };
        match (self.kind, tab) {
            (Kind::Table | Kind::Multilingual, Some(t)) => {
                for w in &words {
                    let whole = t.index.get(w.as_str()).copied();
                    match whole {
                        Some(id) => add(&mut acc, &t.row(id), 1.0),
                        None => {
                            if let Some(ids) = t.wordpiece(w) {
                                let k = 1.0 / ids.len() as f32;
                                for id in ids {
                                    add(&mut acc, &t.row(id), k);
                                }
                            }
                            let g = ngram_vector(w, self.dims);
                            add(&mut acc, &g, NGRAM_WEIGHT * t.mean_norm);
                        }
                    }
                }
            }
            _ => {
                for w in &words {
                    hash_feature(&mut acc, w, 1.0);
                    let g = ngram_vector(w, self.dims);
                    add(&mut acc, &g, 0.5);
                }
                for pair in words.windows(2) {
                    hash_feature(&mut acc, &format!("{} {}", pair[0], pair[1]), 0.7);
                }
            }
        }
        normalize(&mut acc);
        if acc.iter().all(|&x| x == 0.0) && !words.is_empty() {
            hash_feature(&mut acc, &words[0], 1.0);
            normalize(&mut acc);
        }
        acc
    }
}

/// Lowercase without accents.
pub(crate) fn fold(text: &str) -> String {
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// BERT-style normalization: lowercase, strip accents, split on whitespace and punctuation.
fn pre_tokenize(text: &str) -> Vec<String> {
    let clean = fold(text);
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in clean.chars() {
        if c.is_whitespace() || c.is_control() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace()) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(c.to_string());
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn fnv1a(s: &str, seed: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn hash_feature(acc: &mut [f32], feature: &str, weight: f32) {
    let h = fnv1a(feature, 0x9e37);
    let i = (h % acc.len() as u64) as usize;
    let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
    acc[i] += sign * weight;
}

/// Unit vector from hashed character n-grams (3 to 5) of a word with boundary markers.
fn ngram_vector(word: &str, dims: usize) -> Vec<f32> {
    let marked: Vec<char> = format!("<{word}>").chars().collect();
    let mut v = vec![0f32; dims];
    for n in 3..=5 {
        for gram in marked.windows(n) {
            let g: String = gram.iter().collect();
            for seed in 0..4u64 {
                let h = fnv1a(&g, seed * 7919 + 1);
                let i = (h % dims as u64) as usize;
                v[i] += if (h >> 63) == 0 { 1.0 } else { -1.0 };
            }
        }
    }
    normalize(&mut v);
    v
}

fn add(acc: &mut [f32], v: &[f32], k: f32) {
    for (a, b) in acc.iter_mut().zip(v) {
        *a += b * k;
    }
}

fn norm(v: &[f32]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

fn normalize(v: &mut [f32]) {
    let n = norm(v);
    if n > 0.0 {
        for x in v.iter_mut() {
            *x /= n;
        }
    }
}

/// Cosine similarity of two vectors of the same length (0 when either is zero).
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (na, nb) = (norm(a), norm(b));
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (na * nb)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(v: &[f32]) -> f32 {
        v.iter().map(|x| x * x).sum::<f32>().sqrt()
    }

    // @id TEST-UNIT-emb-013 @fr FR-12 @type UNIT
    #[test]
    fn embeddings_are_unit_length_deterministic_and_have_model_dimension() {
        for model in [EmbeddingModel::builtin(), EmbeddingModel::hashing()] {
            for text in [
                "A novel about a desert planet.",
                "Um romance sobre um planeta deserto.",
                "x",
            ] {
                let a = model.embed(text);
                assert_eq!(a.len(), model.dims(), "{}", model.name());
                assert!(
                    (norm(&a) - 1.0).abs() < 1e-4,
                    "{} norm {}",
                    model.name(),
                    norm(&a)
                );
                assert_eq!(a, model.embed(text), "deterministic");
            }
        }
        assert_eq!(EmbeddingModel::hashing().dims(), 512);
        assert_eq!(EmbeddingModel::builtin().dims(), 256);
    }

    // @id TEST-UNIT-emb-014 @fr FR-12 @type UNIT
    #[test]
    fn related_texts_score_clearly_higher_than_unrelated_ones() {
        let m = EmbeddingModel::builtin();
        let q = m.embed("desert planet politics");
        let related = m.embed("politics on a desert world");
        let unrelated = m.embed("chocolate cake recipe with butter");
        assert!(cosine(&q, &related) > cosine(&q, &unrelated) + 0.2);
        let q_pt = m.embed("política em um planeta deserto");
        let rel_pt = m.embed("planeta desértico e suas disputas políticas");
        let unrel_pt = m.embed("receita de bolo de chocolate");
        assert!(cosine(&q_pt, &rel_pt) > cosine(&q_pt, &unrel_pt) + 0.1);
    }

    // @id TEST-UNIT-emb-015 @fr FR-12 @type UNIT
    #[test]
    fn unknown_tokens_still_produce_a_vector_from_character_ngrams() {
        let m = EmbeddingModel::builtin();
        let a = m.embed("zxqwvbk");
        assert!((norm(&a) - 1.0).abs() < 1e-4);
        let b = m.embed("zxqwvbkk");
        let c = m.embed("plmokn");
        assert!(
            cosine(&a, &b) > cosine(&a, &c),
            "shared n-grams raise similarity"
        );
        let empty = m.embed("   ");
        assert_eq!(empty.len(), m.dims());
    }

    #[test]
    fn cosine_of_identical_and_opposite_vectors() {
        let v = [0.6f32, 0.8];
        assert!((cosine(&v, &v) - 1.0).abs() < 1e-6);
        assert!((cosine(&v, &[-0.6, -0.8]) + 1.0).abs() < 1e-6);
        assert_eq!(cosine(&v, &[0.0, 0.0]), 0.0);
    }
}
