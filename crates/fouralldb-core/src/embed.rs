// SPDX-License-Identifier: AGPL-3.0-only
//! Built-in embedding model (FR-12, ADR-0033): a static table of Unigram pieces whose mean is the
//! text vector. `hash-512` (hashed words and character n-grams) is the fallback.

use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

static TABLE_BYTES: &[u8] = include_bytes!("../assets/potion-multilingual-latin.i8.bin");
static TABLE: OnceLock<Option<Table>> = OnceLock::new();

const HASH_DIMS: usize = 512;

/// The table as it sits in the executable (format `4AEMB2`, `tools/build_embedding.py`): pieces
/// and rows stay there; only the small prefix index is built on the heap, on first use.
#[derive(Debug)]
struct Table {
    dims: usize,
    vocab: usize,
    /// Where each piece starts in `pieces`, which is sorted by bytes.
    offsets: &'static [[u8; 4]],
    pieces: &'static [u8],
    /// Unigram log-probability of each piece.
    scores: &'static [[u8; 4]],
    scales: &'static [[u8; 4]],
    rows: &'static [u8],
    /// Log-probability of a character no piece covers.
    unknown: f32,
    longest: usize,
    /// Which pieces start with each prefix of up to `HEADS` characters, so that the binary
    /// search never runs over the whole table.
    heads: HashMap<&'static [u8], (u32, u32)>,
}

/// Characters of a piece's start that are indexed (the word marker counts as one).
const HEADS: usize = 3;

impl Table {
    fn parse(b: &'static [u8]) -> Option<Table> {
        let rest = b.strip_prefix(b"4AEMB2")?;
        let dims = u16::from_le_bytes(rest.get(0..2)?.try_into().ok()?) as usize;
        let vocab = u32::from_le_bytes(rest.get(2..6)?.try_into().ok()?) as usize;
        let (offsets, rest) = rest.get(6..)?.split_at_checked(4 * (vocab + 1))?;
        let offsets = offsets.as_chunks::<4>().0;
        let (pieces, rest) = rest.split_at_checked(u32::from_le_bytes(offsets[vocab]) as usize)?;
        let (scores, rest) = rest.split_at_checked(4 * vocab)?;
        let (scales, rows) = rest.split_at_checked(4 * vocab)?;
        if rows.len() != vocab * dims {
            return None;
        }
        let mut t = Table {
            dims,
            vocab,
            offsets,
            pieces,
            scores: scores.as_chunks::<4>().0,
            scales: scales.as_chunks::<4>().0,
            rows,
            unknown: 0.0,
            longest: 0,
            heads: HashMap::new(),
        };
        let mut lowest = 0f32;
        for i in 0..vocab {
            lowest = lowest.min(t.score(i));
            let piece = t.piece(i);
            t.longest = t.longest.max(piece.len());
            let text = std::str::from_utf8(piece).ok()?;
            let at = u32::try_from(i).ok()?;
            for (start, c) in text.char_indices().take(HEADS) {
                let head = &piece[..start + c.len_utf8()];
                t.heads.entry(head).or_insert((at, at)).1 = at + 1;
            }
        }
        t.unknown = lowest - 10.0;
        Some(t)
    }

    fn piece(&self, i: usize) -> &'static [u8] {
        let at = |i: usize| u32::from_le_bytes(self.offsets[i]) as usize;
        &self.pieces[at(i)..at(i + 1)]
    }

    fn score(&self, i: usize) -> f32 {
        f32::from_le_bytes(self.scores[i])
    }

    /// Adds row `i` of the matrix to `acc`.
    fn add_row(&self, acc: &mut [f32], i: usize) {
        let s = f32::from_le_bytes(self.scales[i]);
        let row = &self.rows[i * self.dims..(i + 1) * self.dims];
        for (a, &q) in acc.iter_mut().zip(row) {
            *a += f32::from(q as i8) * s;
        }
    }

    /// First index in `lo..hi` whose piece fails `before` (the pieces are sorted).
    fn split(&self, mut lo: usize, mut hi: usize, before: impl Fn(&[u8]) -> bool) -> usize {
        while lo < hi {
            let mid = lo.midpoint(hi);
            if before(self.piece(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The most probable split of `text` into pieces (Viterbi). Uncovered characters are dropped.
    fn segment(&self, text: &str) -> Vec<usize> {
        let bytes = text.as_bytes();
        let n = bytes.len();
        // Per byte position: best score so far, where its last piece starts and which it is.
        let mut best = vec![(f32::NEG_INFINITY, 0usize, self.vocab); n + 1];
        if let Some(first) = best.first_mut() {
            first.0 = 0.0;
        }
        for (start, c) in text.char_indices() {
            let so_far = best[start].0;
            if so_far == f32::NEG_INFINITY {
                continue;
            }
            let (mut lo, mut hi, mut single) = (0, self.vocab, false);
            let ends = text[start..]
                .char_indices()
                .map(|(i, c)| start + i + c.len_utf8());
            let mut prev = start;
            for (chars, end) in ends.take_while(|e| e - start <= self.longest).enumerate() {
                let prefix = &bytes[start..end];
                let last = end - std::mem::replace(&mut prev, end);
                if chars < HEADS {
                    let Some(&(from, to)) = self.heads.get(prefix) else {
                        break;
                    };
                    (lo, hi) = (from as usize, to as usize);
                } else {
                    // Every piece in `lo..hi` already starts with the prefix one character
                    // shorter, so only the new character is compared (no `memcmp` for ASCII).
                    let known = end - start - last;
                    if let [.., b] = *prefix
                        && last == 1
                    {
                        lo = self.split(lo, hi, |p| p.get(known).is_none_or(|&x| x < b));
                        hi = self.split(lo, hi, |p| p.get(known) == Some(&b));
                    } else {
                        let tail = &prefix[known..];
                        lo = self.split(lo, hi, |p| &p[known.min(p.len())..] < tail);
                        hi = self.split(lo, hi, |p| p[known.min(p.len())..].starts_with(tail));
                    }
                    if lo == hi {
                        break;
                    }
                }
                // The first piece of the range is the prefix itself when it is no longer.
                if self.piece(lo).len() == prefix.len() {
                    single |= end == start + c.len_utf8();
                    let score = so_far + self.score(lo);
                    if score > best[end].0 {
                        best[end] = (score, start, lo);
                    }
                }
            }
            if !single {
                let end = start + c.len_utf8();
                if so_far + self.unknown > best[end].0 {
                    best[end] = (so_far + self.unknown, start, self.vocab);
                }
            }
        }
        let mut out = Vec::new();
        let mut at = n;
        while at > 0 {
            let (_, start, id) = best[at];
            if id < self.vocab {
                out.push(id);
            }
            at = start;
        }
        out.reverse();
        out
    }
}

fn table() -> Option<&'static Table> {
    TABLE.get_or_init(|| Table::parse(TABLE_BYTES)).as_ref()
}

/// Dimensions read from the table header alone: building the piece index takes about 1 s, too
/// long for the startup budget (NFR-01), so it happens on first use.
fn table_dims() -> Option<usize> {
    let rest = TABLE_BYTES.strip_prefix(b"4AEMB2")?;
    Some(u16::from_le_bytes(rest.get(0..2)?.try_into().ok()?) as usize)
}

/// The text as the model's tokenizer sees it: compatibility forms unified, ASCII punctuation
/// set apart and every word opened by `▁`. Case and accents are kept.
fn marked(text: &str) -> String {
    let mut spaced = String::with_capacity(text.len());
    let mut space = |c: char| {
        if c.is_ascii_punctuation() {
            spaced.extend([' ', c, ' ']);
        } else if c.is_whitespace() || c.is_control() {
            spaced.push(' ');
        } else {
            spaced.push(c);
        }
    };
    // NFKC leaves ASCII as it is.
    if text.is_ascii() {
        text.chars().for_each(&mut space);
    } else {
        text.nfkc().for_each(&mut space);
    }
    let mut out = String::with_capacity(spaced.len() * 2);
    for word in spaced.split_whitespace() {
        out.push('▁');
        out.push_str(word);
    }
    out
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Table,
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
    /// The default model shipped inside the executable (potion-multilingual-128M, Latin pieces).
    /// Falls back to hashing if unreadable.
    pub fn builtin() -> Self {
        match table_dims() {
            Some(dims) => EmbeddingModel {
                name: "potion-multilingual-latin-i8".into(),
                version: 3,
                dims,
                kind: Kind::Table,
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

    /// The pieces the built-in table splits `text` into (empty for the hashing model).
    pub fn pieces(&self, text: &str) -> Vec<String> {
        match (self.kind, table()) {
            (Kind::Table, Some(t)) => t
                .segment(&marked(text))
                .into_iter()
                .map(|i| String::from_utf8_lossy(t.piece(i)).into_owned())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Embeds `text` into a unit-length vector (a zero vector only for text without any token).
    pub fn embed(&self, text: &str) -> Vec<f32> {
        let mut acc = vec![0f32; self.dims];
        match (self.kind, table()) {
            (Kind::Table, Some(t)) => {
                for i in t.segment(&marked(text)) {
                    t.add_row(&mut acc, i);
                }
                // Words of scripts the table has no pieces for count by their characters.
                // ASCII text has none, so it is not tokenized a second time.
                let words = if text.is_ascii() {
                    Vec::new()
                } else {
                    pre_tokenize(text)
                };
                let other: Vec<&String> = words
                    .iter()
                    .filter(|w| {
                        w.chars().any(char::is_alphabetic)
                            && !w.chars().any(|c| c.is_ascii_alphabetic())
                    })
                    .collect();
                if !other.is_empty() {
                    normalize(&mut acc);
                    let mut hashed = vec![0f32; self.dims];
                    for w in &other {
                        hash_feature(&mut hashed, w, 1.0);
                        add(&mut hashed, &ngram_vector(w, self.dims), 0.5);
                    }
                    normalize(&mut hashed);
                    add(&mut acc, &hashed, other.len() as f32 / words.len() as f32);
                }
            }
            _ => {
                let words = pre_tokenize(text);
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
        if acc.iter().all(|&x| x == 0.0)
            && let Some(first) = pre_tokenize(text).first()
        {
            hash_feature(&mut acc, first, 1.0);
            normalize(&mut acc);
        }
        acc
    }
}

/// Lowercase without accents.
pub(crate) fn fold(text: &str) -> String {
    // ASCII has no accents and decomposes to itself; almost every word of a write is ASCII.
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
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

    // @id TEST-UNIT-emb-020 @fr FR-15 @fr NFR-01 @type UNIT
    // Por quê: builtin() reads only the header; a header that disagreed with the full table would
    // label vectors with dimensions the model never produces, or fall back silently.
    #[test]
    fn the_header_read_at_startup_matches_the_fully_parsed_table() {
        let m = EmbeddingModel::builtin();
        assert!(matches!(m.kind, Kind::Table));
        assert_eq!(table().map(|t| t.dims), Some(m.dims()));
        assert_eq!(m.embed("planeta deserto").len(), m.dims());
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

    // @id TEST-UNIT-emb-102 @fr FR-12 @type UNIT
    // Scripts the table has no pieces for still match by the words and characters they share.
    #[test]
    fn text_in_an_uncovered_script_matches_by_shared_words() {
        let m = EmbeddingModel::builtin();
        let q = m.embed("Отчёт комиссии о бюджете");
        let same_words = m.embed("Новый бюджет одобрен, отчёт готов");
        let other = m.embed("Отчёт о погоде в горах");
        let unrelated = m.embed("Кошка спит на окне");
        assert!(cosine(&q, &same_words) > cosine(&q, &unrelated) + 0.1);
        assert!(cosine(&q, &other) > cosine(&q, &unrelated) + 0.1);
    }

    #[test]
    fn cosine_of_identical_and_opposite_vectors() {
        let v = [0.6f32, 0.8];
        assert!((cosine(&v, &v) - 1.0).abs() < 1e-6);
        assert!((cosine(&v, &[-0.6, -0.8]) + 1.0).abs() < 1e-6);
        assert_eq!(cosine(&v, &[0.0, 0.0]), 0.0);
    }
}
