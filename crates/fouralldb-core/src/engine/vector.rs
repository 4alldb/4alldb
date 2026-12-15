// SPDX-License-Identifier: AGPL-3.0-only
//! In-memory vector index per collection (FR-13, FR-15). Exact search; HNSW above the threshold.

use super::DbError;
use super::hnsw::{Hnsw, HnswParams};
use super::kv::{self, Kv, PASSAGES, RECORDS, key, split};
use super::lexical::Lexical;
use crate::cypher::Uuid;
use crate::fql::NearMode;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::RwLock;

/// Source of a passage vector.
pub(crate) const SOURCE_USER: u8 = 0;
pub(crate) const SOURCE_AUTO: u8 = 1;

/// The hybrid score (ADR-0033). It ranks by `cosine + 2·words²`: a weak word match barely counts
/// and a strong one dominates. Up to 0.5 that sum is the score, so without shared words it reads as
/// the cosine; above, it is bent to stay below 1 without changing the order.
fn hybrid(cosine: f32, words: f32) -> f32 {
    let s = cosine + 2.0 * words * words;
    if s <= 0.5 { s } else { 1.0 - 0.25 / s }
}

/// One stored passage.
#[derive(Debug, Clone)]
pub(crate) struct Passage {
    pub source: u8,
    pub lang: String,
    pub position: u32,
    pub text: String,
    pub model: String,
    pub version: u32,
    pub vector: Vec<f32>,
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

pub(crate) fn passage_key(rec: Uuid, source: u8, lang: &str, pos: u32) -> Vec<u8> {
    key(&[
        &rec.into_bytes(),
        &[source],
        lang.as_bytes(),
        &pos.to_be_bytes(),
    ])
}

pub(crate) fn encode(p: &Passage) -> Vec<u8> {
    let head =
        serde_json::json!({"text": p.text, "model": p.model, "version": p.version}).to_string();
    let mut out = Vec::with_capacity(4 + head.len() + p.vector.len() * 4);
    out.extend_from_slice(&(head.len() as u32).to_le_bytes());
    out.extend_from_slice(head.as_bytes());
    for x in &p.vector {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub(crate) fn decode(k: &[u8], v: &[u8]) -> Option<Passage> {
    let parts = split(k);
    let source = *parts.get(1)?.first()?;
    let lang = String::from_utf8(parts.get(2)?.to_vec()).ok()?;
    let position = u32::from_be_bytes((*parts.get(3)?).try_into().ok()?);
    let n = u32::from_le_bytes(v.get(0..4)?.try_into().ok()?) as usize;
    let head: serde_json::Value = serde_json::from_slice(v.get(4..4 + n)?).ok()?;
    let vector = v
        .get(4 + n..)?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    Some(Passage {
        source,
        lang,
        position,
        text: head["text"].as_str()?.to_owned(),
        model: head["model"].as_str()?.to_owned(),
        version: head["version"].as_u64()? as u32,
        vector,
    })
}

/// Passages of one record.
pub(crate) fn passages_of(kv: &dyn Kv, rec: Uuid) -> Result<Vec<Passage>, DbError> {
    Ok(kv
        .scan(PASSAGES, &key(&[&rec.into_bytes()]))?
        .iter()
        .filter_map(|(k, v)| decode(k, v))
        .collect())
}

/// KV key of a collection's vector epoch (bumped by every write that changes its vectors).
pub(crate) fn epoch_key(coll: &str) -> Vec<u8> {
    format!("vec_epoch:{coll}").into_bytes()
}

pub(crate) fn read_epoch(kv: &dyn Kv, coll: &str) -> Result<u64, DbError> {
    Ok(kv
        .get(kv::META, &epoch_key(coll))?
        .and_then(|b| b.as_slice().try_into().ok())
        .map_or(0, u64::from_be_bytes))
}

/// Increments the epoch inside a write transaction; returns the new value.
pub(crate) fn bump_epoch(tx: &redb::WriteTransaction, coll: &str) -> Result<u64, DbError> {
    let e = read_epoch(tx, coll)? + 1;
    kv::put(tx, kv::META, &epoch_key(coll), &e.to_be_bytes())?;
    Ok(e)
}

struct CollVectors {
    recs: Vec<Uuid>,
    alive: Vec<bool>,
    /// Vectors while in exact mode (dropped once the HNSW graph holds them).
    vecs: Vec<Vec<f32>>,
    hnsw: Option<Hnsw>,
    epoch: u64,
    status: &'static str,
    /// Passages skipped at load time: another model version (FR-15).
    stale: usize,
    /// Words of the same passages (ADR-0024).
    lex: Lexical,
}

/// Vector index for all collections: exact below the threshold, HNSW above (vision §5.3).
pub(crate) struct VectorIndex {
    model: String,
    version: u32,
    threshold: usize,
    dir: PathBuf,
    colls: RwLock<HashMap<String, CollVectors>>,
}

impl VectorIndex {
    pub fn new(model: &str, version: u32, threshold: usize, dir: PathBuf) -> Self {
        VectorIndex {
            model: model.to_owned(),
            version,
            threshold: threshold.max(1),
            dir,
            colls: RwLock::new(HashMap::new()),
        }
    }

    fn file(&self, coll: &str) -> PathBuf {
        self.dir.join(format!("{coll}.hnsw"))
    }

    fn load(&self, coll: &str, kv: &dyn Kv) -> Result<(), DbError> {
        if self
            .colls
            .read()
            .map_err(|_| kv::storage("lock"))?
            .contains_key(coll)
        {
            return Ok(());
        }
        let epoch = read_epoch(kv, coll)?;
        let saved = self.load_file(coll, epoch);
        let build = saved.is_none();
        let mut cv = saved.unwrap_or_else(|| CollVectors {
            recs: Vec::new(),
            alive: Vec::new(),
            vecs: Vec::new(),
            hnsw: None,
            epoch,
            status: "exact",
            stale: 0,
            lex: Lexical::default(),
        });
        let mut stale = 0usize;
        // The saved HNSW graph holds no text, so passages are always read for the word index.
        for (k, _) in kv.scan(RECORDS, &key(&[coll.as_bytes()]))? {
            let Some(rec) = split(&k)
                .get(1)
                .and_then(|b| <[u8; 16]>::try_from(*b).ok())
                .map(Uuid::from_bytes)
            else {
                continue;
            };
            for p in passages_of(kv, rec)? {
                // FR-15: vectors of another model version are never compared.
                if p.model == self.model && p.version == self.version {
                    cv.lex.add(rec, &p.text);
                    if build {
                        cv.recs.push(rec);
                        cv.alive.push(true);
                        cv.vecs.push(p.vector);
                    }
                } else {
                    stale += 1;
                }
            }
        }
        cv.stale = stale;
        if !build {
            self.colls
                .write()
                .map_err(|_| kv::storage("lock"))?
                .entry(coll.to_owned())
                .or_insert(cv);
            return Ok(());
        }
        let stale_file = self.file(coll).exists();
        self.promote(&mut cv);
        if cv.hnsw.is_some() && stale_file {
            // The saved graph is older than the data (OR-07): rebuilt from the stored vectors.
            cv.status = "hnsw-rebuilt";
        }
        self.colls
            .write()
            .map_err(|_| kv::storage("lock"))?
            .entry(coll.to_owned())
            .or_insert(cv);
        Ok(())
    }

    fn load_file(&self, coll: &str, epoch: u64) -> Option<CollVectors> {
        let b = std::fs::read(self.file(coll)).ok()?;
        let n = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as usize;
        let (h, file_epoch) = Hnsw::from_bytes(b.get(8..8 + n)?)?;
        if file_epoch != epoch {
            return None;
        }
        let ids = b.get(8 + n..)?;
        if ids.len() != h.len() * 17 {
            return None;
        }
        let mut recs = Vec::with_capacity(h.len());
        let mut alive = Vec::with_capacity(h.len());
        for c in ids.as_chunks::<17>().0 {
            recs.push(Uuid::from_bytes(c[..16].try_into().ok()?));
            alive.push(c[16] == 1);
        }
        Some(CollVectors {
            recs,
            alive,
            vecs: Vec::new(),
            hnsw: Some(h),
            epoch,
            status: "hnsw-loaded",
            stale: 0,
            lex: Lexical::default(),
        })
    }

    /// Switches a collection to HNSW once it holds enough live vectors.
    fn promote(&self, cv: &mut CollVectors) {
        let live = cv.alive.iter().filter(|a| **a).count();
        if cv.hnsw.is_some() || live < self.threshold || cv.vecs.is_empty() {
            return;
        }
        let dims = cv.vecs[0].len();
        let (mut recs, mut vecs) = (Vec::with_capacity(live), Vec::with_capacity(live));
        for ((r, a), v) in cv.recs.iter().zip(&cv.alive).zip(&cv.vecs) {
            if *a && v.len() == dims {
                vecs.push(v.as_slice());
                recs.push(*r);
            }
        }
        // F3.4: the graph is built on every core; the result does not depend on how many.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let h = Hnsw::build(dims, HnswParams::default(), &vecs, threads);
        let alive = vec![true; recs.len()];
        cv.recs = recs;
        cv.alive = alive;
        cv.vecs = Vec::new();
        cv.hnsw = Some(h);
        cv.status = "hnsw";
    }

    /// Adds committed vectors (no-op for a collection not loaded yet: it loads from disk later).
    pub fn add(&self, coll: &str, rec: Uuid, passages: &[(Vec<f32>, String)], epoch: u64) {
        if let Ok(mut m) = self.colls.write()
            && let Some(cv) = m.get_mut(coll)
        {
            for (v, text) in passages {
                cv.lex.add(rec, text);
                cv.recs.push(rec);
                cv.alive.push(true);
                match cv.hnsw.as_mut() {
                    Some(h) => {
                        h.insert(v);
                    }
                    None => cv.vecs.push(v.clone()),
                }
            }
            cv.epoch = epoch;
            self.promote(cv);
        }
    }

    /// Removes the vectors of records.
    pub fn remove(&self, coll: &str, recs: &[Uuid], epoch: u64) {
        if let Ok(mut m) = self.colls.write()
            && let Some(cv) = m.get_mut(coll)
        {
            let gone: HashSet<&Uuid> = recs.iter().collect();
            for i in 0..cv.recs.len() {
                if cv.alive[i] && gone.contains(&cv.recs[i]) {
                    cv.alive[i] = false;
                    if let Some(h) = cv.hnsw.as_mut() {
                        h.delete(i as u32);
                    }
                }
            }
            if cv.hnsw.is_none() {
                let mut i = 0;
                while i < cv.recs.len() {
                    if cv.alive[i] {
                        i += 1;
                    } else {
                        cv.recs.swap_remove(i);
                        cv.alive.swap_remove(i);
                        cv.vecs.swap_remove(i);
                    }
                }
            }
            for rec in recs {
                cv.lex.remove(*rec);
            }
            cv.epoch = epoch;
        }
    }

    /// Forgets a collection (drop, reindex) and its saved file.
    pub fn forget(&self, coll: &str) {
        if let Ok(mut m) = self.colls.write() {
            m.remove(coll);
        }
        if let Err(e) = std::fs::remove_file(self.file(coll))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(collection = coll, error = %e, "could not remove the vector file");
        }
    }

    /// Best score per record, highest first; at most `k` records with score ≥ `min`.
    /// The score is the cosine of the best passage, the word match (0..1], or their mix.
    #[allow(clippy::too_many_arguments, reason = "one internal caller")]
    pub fn search(
        &self,
        coll: &str,
        kv: &dyn Kv,
        mode: NearMode,
        query: &str,
        q: &[f32],
        k: usize,
        min: f32,
        allow: Option<&HashSet<Uuid>>,
    ) -> Result<Vec<(Uuid, f32)>, DbError> {
        self.load(coll, kv)?;
        let m = self.colls.read().map_err(|_| kv::storage("lock"))?;
        let Some(cv) = m.get(coll) else {
            return Ok(Vec::new());
        };
        // `allow` is applied before the cut to `k`: a selective filter loses nothing.
        let words = || {
            let mut lex = cv.lex.search(query);
            if let Some(a) = allow {
                lex.retain(|rec, _| a.contains(rec));
            }
            lex
        };
        let mut scores = match mode {
            NearMode::Lexical => words(),
            NearMode::Vector => self.nearest(cv, kv, q, k, allow)?,
            NearMode::Hybrid => {
                let lex = words();
                let mut vec = self.nearest(cv, kv, q, k, allow)?;
                // Word matches the vector search left out still need their cosine.
                let mut matched: Vec<(&Uuid, &f32)> = lex.iter().collect();
                matched.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
                for (rec, _) in matched.into_iter().take(k) {
                    if !vec.contains_key(rec) {
                        let best = self.best_passage(kv, *rec, q)?;
                        vec.insert(*rec, best.map_or(0.0, |s| s.max(0.0)));
                    }
                }
                vec.into_iter()
                    .map(|(rec, v)| {
                        let l = lex.get(&rec).copied().unwrap_or(0.0);
                        (rec, hybrid(v, l))
                    })
                    .collect()
            }
        };
        scores.retain(|_, s| *s >= min);
        let mut out: Vec<(Uuid, f32)> = scores.into_iter().collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out.truncate(k);
        Ok(out)
    }

    /// Cosine of the record's best passage of the current model.
    fn best_passage(&self, kv: &dyn Kv, rec: Uuid, q: &[f32]) -> Result<Option<f32>, DbError> {
        Ok(passages_of(kv, rec)?
            .iter()
            .filter(|p| p.model == self.model && p.version == self.version)
            .map(|p| dot(&p.vector, q))
            .reduce(f32::max))
    }

    /// Best cosine per allowed record: every one in exact mode, the neighbours in HNSW mode.
    fn nearest(
        &self,
        cv: &CollVectors,
        kv: &dyn Kv,
        q: &[f32],
        k: usize,
        allow: Option<&HashSet<Uuid>>,
    ) -> Result<HashMap<Uuid, f32>, DbError> {
        let allowed = |rec: &Uuid| allow.is_none_or(|a| a.contains(rec));
        let mut best: HashMap<Uuid, f32> = HashMap::new();
        let mut keep = |rec: Uuid, s: f32| {
            let e = best.entry(rec).or_insert(f32::MIN);
            if s > *e {
                *e = s;
            }
        };
        match (&cv.hnsw, allow) {
            // Few records: scoring them all is exact and cheaper than walking the graph.
            (Some(_), Some(a)) if a.len() <= self.threshold => {
                for rec in a {
                    if let Some(s) = self.best_passage(kv, *rec, q)? {
                        keep(*rec, s);
                    }
                }
            }
            (Some(h), _) => {
                // Passages, not records, are indexed: ask for extra neighbours so k records remain.
                let mut want = k.saturating_mul(4).max(32);
                loop {
                    let hits = h.search(q, want);
                    let mut found = HashSet::new();
                    for (id, s) in &hits {
                        let rec = cv.recs[*id as usize];
                        if allowed(&rec) {
                            found.insert(rec);
                            keep(rec, *s);
                        }
                    }
                    if allow.is_none() || found.len() >= k || want >= cv.recs.len() {
                        break;
                    }
                    want = want.saturating_mul(4);
                }
            }
            (None, _) => {
                for ((rec, v), a) in cv.recs.iter().zip(&cv.vecs).zip(&cv.alive) {
                    if *a && v.len() == q.len() && allowed(rec) {
                        keep(*rec, dot(v, q));
                    }
                }
            }
        }
        Ok(best)
    }

    /// How a collection is indexed: `exact`, `hnsw` (built from stored vectors), `hnsw-loaded`
    /// (saved graph reused) or `hnsw-rebuilt` (saved graph was stale).
    pub fn status(&self, coll: &str) -> Option<&'static str> {
        self.colls.read().ok()?.get(coll).map(|c| c.status)
    }

    /// How many stored passages were skipped at load time: another model
    /// version (FR-15/FR-77). 0 while the collection is not loaded.
    pub fn stale_count(&self, coll: &str) -> usize {
        self.colls
            .read()
            .ok()
            .and_then(|m| m.get(coll).map(|cv| cv.stale))
            .unwrap_or(0)
    }

    /// Saves every HNSW graph with its epoch (temp file + rename); returns how many were saved.
    pub fn save(&self) -> Result<usize, DbError> {
        std::fs::create_dir_all(&self.dir).map_err(kv::storage)?;
        let m = self.colls.read().map_err(|_| kv::storage("lock"))?;
        let mut n = 0;
        for (coll, cv) in m.iter() {
            let Some(h) = &cv.hnsw else { continue };
            let graph = h.to_bytes(cv.epoch);
            let mut b = Vec::with_capacity(8 + graph.len() + cv.recs.len() * 17);
            b.extend_from_slice(&(graph.len() as u64).to_le_bytes());
            b.extend_from_slice(&graph);
            for (r, a) in cv.recs.iter().zip(&cv.alive) {
                b.extend_from_slice(&r.into_bytes());
                b.push(u8::from(*a));
            }
            let tmp = self.dir.join(format!("{coll}.hnsw.tmp"));
            std::fs::write(&tmp, &b).map_err(kv::storage)?;
            std::fs::File::open(&tmp)
                .and_then(|f| f.sync_all())
                .map_err(kv::storage)?;
            std::fs::rename(&tmp, self.file(coll)).map_err(kv::storage)?;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    // @id TEST-UNIT-emb-016 @fr FR-15 @type UNIT
    #[test]
    fn vectors_of_another_model_version_are_never_compared() {
        let dir = tempfile::tempdir().unwrap();
        let db = redb::Database::create(dir.path().join("db.redb")).unwrap();
        kv::create_all(&db).unwrap();
        let tx = db.begin_write().unwrap();
        let (r_old, r_new) = (crate::id::new_id(), crate::id::new_id());
        for (r, version) in [(r_old, 1u32), (r_new, 2u32)] {
            kv::put(&tx, RECORDS, &key(&[b"c", &r.into_bytes()]), b"{}").unwrap();
            let p = Passage {
                source: SOURCE_USER,
                lang: String::new(),
                position: 0,
                text: "x".into(),
                model: "m".into(),
                version,
                vector: vec![1.0, 0.0],
            };
            kv::put(
                &tx,
                kv::PASSAGES,
                &passage_key(r, SOURCE_USER, "", 0),
                &encode(&p),
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let read = kv::read(&db).unwrap();
        let v2 = VectorIndex::new("m", 2, 1000, dir.path().join("index"));
        let hits = v2
            .search(
                "c",
                &read,
                NearMode::Vector,
                "",
                &[1.0, 0.0],
                10,
                f32::MIN,
                None,
            )
            .unwrap();
        assert_eq!(
            hits,
            vec![(r_new, 1.0)],
            "only the current version is searched"
        );
        let other = VectorIndex::new("other-model", 2, 1000, dir.path().join("index"));
        assert!(
            other
                .search(
                    "c",
                    &read,
                    NearMode::Vector,
                    "",
                    &[1.0, 0.0],
                    10,
                    f32::MIN,
                    None
                )
                .unwrap()
                .is_empty()
        );
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
mod stale_tests {
    use super::*;
    use crate::engine::records::rec_key;

    // @fr FR-15 @fr FR-77 @id TEST-UNIT-vec-stale-095 @type UNIT
    #[test]
    fn load_skips_and_counts_passages_of_another_model_version() {
        let dir = tempfile::tempdir().unwrap();
        let db = redb::Database::create(dir.path().join("t.redb")).unwrap();
        let ix = VectorIndex::new("m", 7, usize::MAX, dir.path().to_path_buf());
        let r1 = crate::id::new_id();
        let r2 = crate::id::new_id();
        {
            let tx = db.begin_write().unwrap();
            tx.open_table(kv::META).unwrap();
            kv::put(&tx, RECORDS, &rec_key("c", r1), b"{}").unwrap();
            kv::put(&tx, RECORDS, &rec_key("c", r2), b"{}").unwrap();
            let p = |text: &str, model: &str, version: u32| {
                encode(&Passage {
                    source: 0,
                    lang: "en-US".into(),
                    position: 0,
                    text: text.into(),
                    model: model.into(),
                    version,
                    vector: vec![1.0, 0.0],
                })
            };
            kv::put(
                &tx,
                PASSAGES,
                &passage_key(r1, 0, "en-US", 0),
                &p("cur", "m", 7),
            )
            .unwrap();
            kv::put(
                &tx,
                PASSAGES,
                &passage_key(r1, 0, "en-US", 1),
                &p("old", "old-model", 1),
            )
            .unwrap();
            kv::put(
                &tx,
                PASSAGES,
                &passage_key(r2, 0, "en-US", 0),
                &p("cur2", "m", 7),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let kv = kv::read(&db).unwrap();
        let hits = ix
            .search(
                "c",
                &kv,
                NearMode::Vector,
                "",
                &[1.0, 0.0],
                10,
                f32::MIN,
                None,
            )
            .unwrap();
        assert_eq!(hits.len(), 2, "old-model passage excluded: {hits:?}");
        assert!(hits.iter().all(|(r, _)| *r == r1 || *r == r2));
        assert_eq!(ix.stale_count("c"), 1, "exactly one stale passage counted");
    }
}
