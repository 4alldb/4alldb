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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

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

/// A passage without its vector (text, model and version only).
pub(crate) fn decode_head(k: &[u8], v: &[u8]) -> Option<Passage> {
    let n = u32::from_le_bytes(v.get(0..4)?.try_into().ok()?) as usize;
    decode(k, v.get(..4 + n)?)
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
    /// Text of each passage, aligned with `recs`: saved with the graph, so a restart rebuilds
    /// the word index from the file instead of walking the records on disk.
    texts: Vec<String>,
    hnsw: Option<Hnsw>,
    epoch: u64,
    /// Epoch the saved graph file holds, so an unchanged graph is not written again.
    saved: Option<u64>,
    status: &'static str,
    /// Passages skipped at load time: another model version (FR-15).
    stale: usize,
    /// Words of the same passages (ADR-0024).
    lex: Lexical,
}

impl CollVectors {
    fn add(&mut self, rec: Uuid, passages: &[(Vec<f32>, String)], epoch: u64) {
        for (v, text) in passages {
            self.lex.add(rec, text);
            self.recs.push(rec);
            self.alive.push(true);
            self.texts.push(text.clone());
            match self.hnsw.as_mut() {
                Some(h) => {
                    h.insert(v);
                }
                None => self.vecs.push(v.clone()),
            }
        }
        self.epoch = epoch;
    }

    fn remove(&mut self, recs: &[Uuid], epoch: u64) {
        let gone: HashSet<&Uuid> = recs.iter().collect();
        for i in 0..self.recs.len() {
            if self.alive[i] && gone.contains(&self.recs[i]) {
                self.alive[i] = false;
                if let Some(h) = self.hnsw.as_mut() {
                    h.delete(i as u32);
                }
            }
        }
        if self.hnsw.is_none() {
            let mut i = 0;
            while i < self.recs.len() {
                if self.alive[i] {
                    i += 1;
                } else {
                    self.recs.swap_remove(i);
                    self.alive.swap_remove(i);
                    self.vecs.swap_remove(i);
                    self.texts.swap_remove(i);
                }
            }
        }
        for rec in recs {
            self.lex.remove(*rec);
        }
        self.epoch = epoch;
    }
}

/// A write committed while its collection loads. Replayed once the load is in, if newer than
/// the load's snapshot (which already holds the older ones).
enum Pending {
    Add(Uuid, Vec<(Vec<f32>, String)>, u64),
    Remove(Vec<Uuid>, u64),
}

/// A background load, shared with the statements waiting for it.
#[derive(Default)]
struct LoadState {
    done: Mutex<Option<Result<(), DbError>>>,
    cv: Condvar,
}

impl LoadState {
    /// Records the outcome and wakes every waiter.
    fn complete(&self, r: Result<(), DbError>) {
        *self.done.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
        self.cv.notify_all();
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "one slot per collection: boxing saves nothing that matters"
)]
enum Slot {
    Loading {
        state: Arc<LoadState>,
        pending: Vec<Pending>,
    },
    Ready(CollVectors),
}

/// One HNSW build at a time in the process: two big graphs built together double the memory
/// peak and halve each other's speed. Reading is not gated: a small collection must not wait
/// behind the build of a big one.
static BUILD_GATE: Mutex<()> = Mutex::new(());

/// Marks the passage texts section of a saved graph file.
const TEXTS_MAGIC: &[u8; 4] = b"TXT1";

/// Records between two checks of the stop flag while loading.
const CHECK_EVERY: usize = 1024;

/// Shared state of the vector index (the background loader holds it too).
pub(crate) struct Inner {
    model: String,
    version: u32,
    threshold: usize,
    dir: PathBuf,
    db: Arc<redb::Database>,
    /// The engine's shutdown flag: loads stop at their next check.
    stopping: Arc<AtomicBool>,
    colls: RwLock<HashMap<String, Slot>>,
    /// One graph file written at a time (the load's save and the periodic one share the path).
    saving: Mutex<()>,
    /// Background loads, joined when the engine closes: each holds the database open.
    loaders: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// Vector index for all collections: exact below the threshold, HNSW above (vision §5.3).
///
/// A collection is loaded once, on a background thread, the first time it is needed (or at
/// startup when a graph of it was saved). Statements wait for that load and may give up
/// (timeout, cancel) without stopping it, so the work is never thrown away nor done twice.
pub(crate) struct VectorIndex(Arc<Inner>);

impl std::ops::Deref for VectorIndex {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl VectorIndex {
    pub fn new(
        model: &str,
        version: u32,
        threshold: usize,
        dir: PathBuf,
        db: Arc<redb::Database>,
        stopping: Arc<AtomicBool>,
    ) -> Self {
        VectorIndex(Arc::new(Inner {
            model: model.to_owned(),
            version,
            threshold: threshold.max(1),
            dir,
            db,
            stopping,
            colls: RwLock::new(HashMap::new()),
            saving: Mutex::new(()),
            loaders: Mutex::new(Vec::new()),
        }))
    }

    /// Starts loading, in the background, every collection whose graph was saved: after a
    /// restart the first vector search finds it ready instead of paying the load.
    pub fn preload_saved(&self) {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(coll) = name.strip_suffix(".hnsw") {
                self.start(coll);
            }
        }
    }

    /// The load of `coll`: `None` when it is ready, else the running (or just started) one.
    fn start(&self, coll: &str) -> Option<Arc<LoadState>> {
        let mut m = self.colls.write().unwrap_or_else(|p| p.into_inner());
        match m.get(coll) {
            Some(Slot::Ready(_)) => None,
            Some(Slot::Loading { state, .. }) => Some(Arc::clone(state)),
            None => {
                let state = Arc::new(LoadState::default());
                m.insert(
                    coll.to_owned(),
                    Slot::Loading {
                        state: Arc::clone(&state),
                        pending: Vec::new(),
                    },
                );
                drop(m);
                let (inner, name, st) = (Arc::clone(&self.0), coll.to_owned(), Arc::clone(&state));
                let spawned = std::thread::Builder::new()
                    .name("4alldb-index".into())
                    .spawn(move || {
                        let r = inner.run_load(&name, &st);
                        // The database is released before anyone is woken: whoever closes and
                        // reopens it next must not find it still held by this thread.
                        drop(inner);
                        st.complete(r);
                    });
                let spawned = spawned.map(|h| {
                    let mut l = self.loaders.lock().unwrap_or_else(|p| p.into_inner());
                    l.retain(|h| !h.is_finished());
                    l.push(h);
                });
                if let Err(e) = spawned {
                    let r = Err(kv::storage(e));
                    self.0.forget_failed(coll, &state, &r);
                    state.complete(r);
                }
                Some(state)
            }
        }
    }

    /// Waits until `coll` is loaded. A statement that gives up leaves the load running.
    pub fn ensure(&self, coll: &str, cancelled: &dyn Fn() -> bool) -> Result<(), DbError> {
        let Some(state) = self.start(coll) else {
            return Ok(());
        };
        let mut done = state.done.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(r) = done.as_ref() {
                return r.clone();
            }
            if cancelled() {
                return Err(DbError::new(
                    "SRV-TIMEOUT",
                    &[("limit", "cancelled".into())],
                ));
            }
            done = state
                .cv
                .wait_timeout(done, std::time::Duration::from_millis(100))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Adds committed vectors (kept for a collection being loaded; no-op for one not loaded:
    /// its next load reads them from disk).
    pub fn add(&self, coll: &str, rec: Uuid, passages: &[(Vec<f32>, String)], epoch: u64) {
        let mut m = self.colls.write().unwrap_or_else(|p| p.into_inner());
        match m.get_mut(coll) {
            Some(Slot::Ready(cv)) => {
                cv.add(rec, passages, epoch);
                self.promote(cv);
            }
            Some(Slot::Loading { pending, .. }) => {
                pending.push(Pending::Add(rec, passages.to_vec(), epoch));
            }
            None => {}
        }
    }

    /// Removes the vectors of records.
    pub fn remove(&self, coll: &str, recs: &[Uuid], epoch: u64) {
        let mut m = self.colls.write().unwrap_or_else(|p| p.into_inner());
        match m.get_mut(coll) {
            Some(Slot::Ready(cv)) => cv.remove(recs, epoch),
            Some(Slot::Loading { pending, .. }) => {
                pending.push(Pending::Remove(recs.to_vec(), epoch));
            }
            None => {}
        }
    }

    /// Forgets a collection (drop, reindex) and its saved file. A load still running for it
    /// finds its slot gone and drops what it read.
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
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<(Uuid, f32)>, DbError> {
        self.ensure(coll, cancelled)?;
        let m = self.colls.read().map_err(|_| kv::storage("lock"))?;
        let Some(Slot::Ready(cv)) = m.get(coll) else {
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
    /// (saved graph reused), `hnsw-rebuilt` (saved graph was stale) or `loading`.
    pub fn status(&self, coll: &str) -> Option<&'static str> {
        self.colls.read().ok()?.get(coll).map(|c| match c {
            Slot::Ready(cv) => cv.status,
            Slot::Loading { .. } => "loading",
        })
    }

    /// How many stored passages were skipped at load time: another model
    /// version (FR-15/FR-77). 0 while the collection is not loaded.
    pub fn stale_count(&self, coll: &str) -> usize {
        self.colls
            .read()
            .ok()
            .and_then(|m| match m.get(coll) {
                Some(Slot::Ready(cv)) => Some(cv.stale),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// Waits for the background loads (the caller has set the stop flag, so they end at their
    /// next check): until then they hold the database file open.
    pub fn join_loaders(&self) {
        let handles = std::mem::take(&mut *self.loaders.lock().unwrap_or_else(|p| p.into_inner()));
        for h in handles {
            let _ = h.join();
        }
    }

    /// Saves every HNSW graph changed since its last save (temp file + rename); returns how
    /// many were saved.
    pub fn save(&self) -> Result<usize, DbError> {
        let names: Vec<String> = self
            .colls
            .read()
            .map_err(|_| kv::storage("lock"))?
            .keys()
            .cloned()
            .collect();
        let mut n = 0;
        for coll in names {
            if self.save_one(&coll)? {
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Appends the texts section: magic, count, then each text as `u32` length + bytes, then the
/// stale passage count. A 0.5 server reading this file finds it longer than it expects and
/// rebuilds from the stored vectors, so a rollback stays correct.
fn write_texts(b: &mut Vec<u8>, texts: &[String], stale: usize) {
    b.extend_from_slice(TEXTS_MAGIC);
    b.extend_from_slice(&(texts.len() as u64).to_le_bytes());
    for t in texts {
        b.extend_from_slice(&(t.len() as u32).to_le_bytes());
        b.extend_from_slice(t.as_bytes());
    }
    b.extend_from_slice(&(stale as u64).to_le_bytes());
}

/// Reads the texts section written by [`write_texts`]; `None` when it does not match `count`.
fn read_texts(b: &[u8], count: usize) -> Option<(Vec<String>, usize)> {
    if b.get(..4)? != TEXTS_MAGIC {
        return None;
    }
    let n = u64::from_le_bytes(b.get(4..12)?.try_into().ok()?) as usize;
    if n != count {
        return None;
    }
    let mut at = 12;
    let mut texts = Vec::with_capacity(n);
    for _ in 0..n {
        let len = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
        at += 4;
        texts.push(String::from_utf8(b.get(at..at + len)?.to_vec()).ok()?);
        at += len;
    }
    let stale = u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?) as usize;
    (at + 8 == b.len()).then_some((texts, stale))
}

impl Inner {
    fn file(&self, coll: &str) -> PathBuf {
        self.dir.join(format!("{coll}.hnsw"))
    }

    /// Body of the background load: read, build, install, save.
    fn run_load(&self, coll: &str, state: &Arc<LoadState>) -> Result<(), DbError> {
        let read = {
            let started = std::time::Instant::now();
            let r = self.read_collection(coll);
            if let Ok(cv) = &r {
                tracing::info!(
                    collection = coll,
                    passages = cv.recs.len(),
                    status = cv.status,
                    ms = started.elapsed().as_millis() as u64,
                    "vector index loaded"
                );
            }
            r
        };
        let r = read.and_then(|cv| {
            self.install(coll, state, cv);
            // Saved now, not at the next tick: a restart must not pay the build again.
            self.save_one(coll).map(|_| ())
        });
        self.forget_failed(coll, state, &r);
        r
    }

    /// A failed load leaves no slot, so the next statement tries again.
    fn forget_failed(&self, coll: &str, state: &Arc<LoadState>, r: &Result<(), DbError>) {
        if let Err(e) = r {
            let mut m = self.colls.write().unwrap_or_else(|p| p.into_inner());
            if matches!(m.get(coll), Some(Slot::Loading { state: s, .. }) if Arc::ptr_eq(s, state))
            {
                m.remove(coll);
            }
            tracing::warn!(collection = coll, code = %e.code, "vector index load failed");
        }
    }

    /// Replaces the loading slot with the loaded vectors plus the writes made meanwhile.
    fn install(&self, coll: &str, state: &Arc<LoadState>, mut cv: CollVectors) {
        let mut m = self.colls.write().unwrap_or_else(|p| p.into_inner());
        let pending = match m.get_mut(coll) {
            Some(Slot::Loading { state: s, pending }) if Arc::ptr_eq(s, state) => {
                std::mem::take(pending)
            }
            // Forgotten (dropped) while loading.
            _ => return,
        };
        let snapshot = cv.epoch;
        for op in pending {
            match op {
                Pending::Add(rec, ps, e) if e > snapshot => cv.add(rec, &ps, e),
                Pending::Remove(recs, e) if e > snapshot => cv.remove(&recs, e),
                _ => {}
            }
        }
        self.promote(&mut cv);
        m.insert(coll.to_owned(), Slot::Ready(cv));
    }

    fn stopped(&self) -> Result<(), DbError> {
        if self.stopping.load(Ordering::Relaxed) {
            return Err(DbError::new("SRV-CANCELLED", &[]));
        }
        Ok(())
    }

    /// Reads one collection: the saved file alone when it is current and holds the texts (a
    /// sequential read, no record walk), else its own snapshot of the stored passages.
    fn read_collection(&self, coll: &str) -> Result<CollVectors, DbError> {
        let kv = kv::read(&self.db)?;
        let kv: &dyn Kv = &kv;
        let epoch = read_epoch(kv, coll)?;
        let saved = self.load_file(coll, epoch);
        let (mut cv, has_texts) = match saved {
            Some((cv, has_texts)) => (cv, has_texts),
            None => (
                CollVectors {
                    recs: Vec::new(),
                    alive: Vec::new(),
                    vecs: Vec::new(),
                    texts: Vec::new(),
                    hnsw: None,
                    epoch,
                    saved: None,
                    status: "exact",
                    stale: 0,
                    lex: Lexical::default(),
                },
                false,
            ),
        };
        let build = cv.hnsw.is_none();
        if has_texts {
            for ((rec, text), alive) in cv.recs.iter().zip(&cv.texts).zip(&cv.alive) {
                if *alive {
                    cv.lex.add(*rec, text);
                }
            }
            return Ok(cv);
        }
        let mut stale = 0usize;
        // Texts by record, in passage order: an older file without texts gets them aligned with
        // its nodes (and is saved again with them).
        let mut by_rec: HashMap<Uuid, std::collections::VecDeque<String>> = HashMap::new();
        for (n, k) in kv
            .scan_keys(RECORDS, &key(&[coll.as_bytes()]))?
            .iter()
            .enumerate()
        {
            if n % CHECK_EVERY == 0 {
                self.stopped()?;
            }
            let Some(rec) = split(k)
                .get(1)
                .and_then(|b| <[u8; 16]>::try_from(*b).ok())
                .map(Uuid::from_bytes)
            else {
                continue;
            };
            for (kp, vp) in kv.scan(PASSAGES, &key(&[&rec.into_bytes()]))? {
                // With the graph loaded only the text is needed: the vector is not decoded.
                let p = if build {
                    decode(&kp, &vp)
                } else {
                    decode_head(&kp, &vp)
                };
                let Some(p) = p else { continue };
                // FR-15: vectors of another model version are never compared.
                if p.model == self.model && p.version == self.version {
                    cv.lex.add(rec, &p.text);
                    if build {
                        cv.recs.push(rec);
                        cv.alive.push(true);
                        cv.vecs.push(p.vector);
                        cv.texts.push(p.text);
                    } else {
                        by_rec.entry(rec).or_default().push_back(p.text);
                    }
                } else {
                    stale += 1;
                }
            }
        }
        cv.stale = stale;
        if !build {
            cv.texts = cv
                .recs
                .iter()
                .map(|r| {
                    by_rec
                        .get_mut(r)
                        .and_then(|q| q.pop_front())
                        .unwrap_or_default()
                })
                .collect();
            // Saved again, now with the texts.
            cv.saved = None;
            return Ok(cv);
        }
        let stale_file = self.file(coll).exists();
        {
            let _one = BUILD_GATE.lock().unwrap_or_else(|p| p.into_inner());
            self.stopped()?;
            self.promote(&mut cv);
        }
        self.stopped()?;
        if cv.hnsw.is_some() && stale_file {
            // The saved graph is older than the data (OR-07): rebuilt from the stored vectors.
            cv.status = "hnsw-rebuilt";
        }
        Ok(cv)
    }

    /// The saved graph of `coll` when it holds `epoch`, and whether it holds the texts too.
    fn load_file(&self, coll: &str, epoch: u64) -> Option<(CollVectors, bool)> {
        let b = std::fs::read(self.file(coll)).ok()?;
        let n = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as usize;
        let (h, file_epoch) = Hnsw::from_bytes(b.get(8..8 + n)?)?;
        if file_epoch != epoch {
            return None;
        }
        let ids_end = 8 + n + h.len() * 17;
        let ids = b.get(8 + n..ids_end)?;
        let mut recs = Vec::with_capacity(h.len());
        let mut alive = Vec::with_capacity(h.len());
        for c in ids.as_chunks::<17>().0 {
            recs.push(Uuid::from_bytes(c[..16].try_into().ok()?));
            alive.push(c[16] == 1);
        }
        let rest = b.get(ids_end..)?;
        let (texts, stale) = if rest.is_empty() {
            (Vec::new(), 0)
        } else {
            read_texts(rest, recs.len())?
        };
        let has_texts = !rest.is_empty();
        Some((
            CollVectors {
                recs,
                alive,
                vecs: Vec::new(),
                texts,
                hnsw: Some(h),
                epoch,
                saved: Some(epoch),
                status: "hnsw-loaded",
                stale,
                lex: Lexical::default(),
            },
            has_texts,
        ))
    }

    /// Switches a collection to HNSW once it holds enough live vectors.
    fn promote(&self, cv: &mut CollVectors) {
        let live = cv.alive.iter().filter(|a| **a).count();
        if cv.hnsw.is_some() || live < self.threshold || cv.vecs.is_empty() {
            return;
        }
        let dims = cv.vecs[0].len();
        let (mut recs, mut vecs) = (Vec::with_capacity(live), Vec::with_capacity(live));
        let mut texts = Vec::with_capacity(live);
        for (((r, a), v), t) in cv.recs.iter().zip(&cv.alive).zip(&cv.vecs).zip(&cv.texts) {
            if *a && v.len() == dims {
                vecs.push(v.as_slice());
                recs.push(*r);
                texts.push(t.clone());
            }
        }
        // F3.4: the graph is built on every core; the result does not depend on how many.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let Some(h) =
            Hnsw::build_until(dims, HnswParams::default(), &vecs, threads, &self.stopping)
        else {
            // Shutting down: stays exact; the caller sees the stop flag.
            return;
        };
        let alive = vec![true; recs.len()];
        cv.recs = recs;
        cv.alive = alive;
        cv.texts = texts;
        cv.vecs = Vec::new();
        cv.hnsw = Some(h);
        cv.status = "hnsw";
    }

    /// Writes the graph of `coll` if it changed since it was last saved; true when written.
    /// The bytes are taken under the read lock, the file is written without it.
    fn save_one(&self, coll: &str) -> Result<bool, DbError> {
        let _one = self.saving.lock().unwrap_or_else(|p| p.into_inner());
        let (bytes, epoch) = {
            let m = self.colls.read().map_err(|_| kv::storage("lock"))?;
            let Some(Slot::Ready(cv)) = m.get(coll) else {
                return Ok(false);
            };
            let Some(h) = &cv.hnsw else {
                return Ok(false);
            };
            if cv.saved == Some(cv.epoch) {
                return Ok(false);
            }
            let graph = h.to_bytes(cv.epoch);
            let mut b = Vec::with_capacity(8 + graph.len() + cv.recs.len() * 17);
            b.extend_from_slice(&(graph.len() as u64).to_le_bytes());
            b.extend_from_slice(&graph);
            for (r, a) in cv.recs.iter().zip(&cv.alive) {
                b.extend_from_slice(&r.into_bytes());
                b.push(u8::from(*a));
            }
            write_texts(&mut b, &cv.texts, cv.stale);
            (b, cv.epoch)
        };
        std::fs::create_dir_all(&self.dir).map_err(kv::storage)?;
        let tmp = self.dir.join(format!("{coll}.hnsw.tmp"));
        std::fs::write(&tmp, &bytes).map_err(kv::storage)?;
        std::fs::File::open(&tmp)
            .and_then(|f| f.sync_all())
            .map_err(kv::storage)?;
        std::fs::rename(&tmp, self.file(coll)).map_err(kv::storage)?;
        if let Ok(mut m) = self.colls.write()
            && let Some(Slot::Ready(cv)) = m.get_mut(coll)
        {
            cv.saved = Some(epoch);
        }
        Ok(true)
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
        let db = Arc::new(db);
        let stop = Arc::new(AtomicBool::new(false));
        let v2 = VectorIndex::new(
            "m",
            2,
            1000,
            dir.path().join("index"),
            Arc::clone(&db),
            Arc::clone(&stop),
        );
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
                &|| false,
            )
            .unwrap();
        assert_eq!(
            hits,
            vec![(r_new, 1.0)],
            "only the current version is searched"
        );
        let other = VectorIndex::new(
            "other-model",
            2,
            1000,
            dir.path().join("index"),
            Arc::clone(&db),
            stop,
        );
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
                    None,
                    &|| false,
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
        let db = Arc::new(db);
        let ix = VectorIndex::new(
            "m",
            7,
            usize::MAX,
            dir.path().to_path_buf(),
            Arc::clone(&db),
            Arc::new(AtomicBool::new(false)),
        );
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
                &|| false,
            )
            .unwrap();
        assert_eq!(hits.len(), 2, "old-model passage excluded: {hits:?}");
        assert!(hits.iter().all(|(r, _)| *r == r1 || *r == r2));
        assert_eq!(ix.stale_count("c"), 1, "exactly one stale passage counted");
    }
    /// A database with records `c`/`recs`, one passage each, vector `[1, i]`, at epoch `epoch`.
    fn seeded(n: usize, epoch: u64) -> (tempfile::TempDir, Arc<redb::Database>, Vec<Uuid>) {
        let dir = tempfile::tempdir().unwrap();
        let db = redb::Database::create(dir.path().join("t.redb")).unwrap();
        kv::create_all(&db).unwrap();
        let recs: Vec<Uuid> = (0..n).map(|_| crate::id::new_id()).collect();
        let tx = db.begin_write().unwrap();
        for (i, r) in recs.iter().enumerate() {
            kv::put(&tx, RECORDS, &rec_key("c", *r), b"{}").unwrap();
            let p = Passage {
                source: 0,
                lang: "en-US".into(),
                position: 0,
                text: format!("word{i}"),
                model: "m".into(),
                version: 7,
                vector: vec![1.0, i as f32],
            };
            kv::put(&tx, PASSAGES, &passage_key(*r, 0, "en-US", 0), &encode(&p)).unwrap();
        }
        kv::put(&tx, kv::META, &epoch_key("c"), &epoch.to_be_bytes()).unwrap();
        tx.commit().unwrap();
        (dir, Arc::new(db), recs)
    }

    fn live(ix: &VectorIndex) -> Vec<Uuid> {
        let m = ix.colls.read().unwrap();
        let Some(Slot::Ready(cv)) = m.get("c") else {
            panic!("collection not ready");
        };
        let mut v: Vec<Uuid> = cv
            .recs
            .iter()
            .zip(&cv.alive)
            .filter(|(_, a)| **a)
            .map(|(r, _)| *r)
            .collect();
        v.sort();
        v
    }

    // @fr FR-70 @id TEST-UNIT-vec-load-bg-001 @type UNIT
    #[test]
    fn a_cancelled_wait_leaves_the_load_running_for_the_next_statement() {
        let (dir, db, recs) = seeded(50, 1);
        let ix = VectorIndex::new(
            "m",
            7,
            usize::MAX,
            dir.path().join("index"),
            db,
            Arc::new(AtomicBool::new(false)),
        );
        let gave_up = ix.ensure("c", &|| true);
        assert_eq!(
            gave_up.unwrap_err().code,
            "SRV-TIMEOUT",
            "a cancelled statement stops waiting"
        );
        // Concurrent statements share the one load.
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| ix.ensure("c", &|| false).unwrap());
            }
        });
        let mut want = recs.clone();
        want.sort();
        assert_eq!(live(&ix), want, "every record loaded exactly once");
    }

    // @fr FR-13 @id TEST-UNIT-vec-load-bg-002 @type UNIT
    #[test]
    fn writes_committed_during_a_load_are_replayed_once() {
        let (dir, db, recs) = seeded(3, 5);
        let ix = VectorIndex::new(
            "m",
            7,
            usize::MAX,
            dir.path().join("index"),
            db,
            Arc::new(AtomicBool::new(false)),
        );
        let state = Arc::new(LoadState::default());
        ix.colls.write().unwrap().insert(
            "c".into(),
            Slot::Loading {
                state: Arc::clone(&state),
                pending: Vec::new(),
            },
        );
        let newer = crate::id::new_id();
        // Already in the snapshot (epoch 5): must not be added twice.
        ix.add("c", recs[0], &[(vec![1.0, 0.0], "dup".into())], 5);
        // Committed after the snapshot: must be kept.
        ix.add("c", newer, &[(vec![0.0, 1.0], "new".into())], 6);
        ix.remove("c", &[recs[1]], 7);
        ix.0.run_load("c", &state).unwrap();
        let mut want = vec![recs[0], recs[2], newer];
        want.sort();
        assert_eq!(live(&ix), want);
    }

    // @fr FR-70 @id TEST-UNIT-vec-load-bg-003 @type UNIT
    #[test]
    fn a_stopping_engine_abandons_the_load_and_leaves_no_slot() {
        let (dir, db, _) = seeded(10, 1);
        let ix = VectorIndex::new(
            "m",
            7,
            usize::MAX,
            dir.path().join("index"),
            db,
            Arc::new(AtomicBool::new(true)),
        );
        assert_eq!(ix.ensure("c", &|| false).unwrap_err().code, "SRV-CANCELLED");
        assert_eq!(ix.status("c"), None, "the next statement may try again");
    }

    // @fr FR-13 @id TEST-UNIT-vec-load-bg-004 @type UNIT
    #[test]
    fn a_built_graph_is_saved_at_once_and_reloaded_without_rebuilding() {
        let (dir, db, recs) = seeded(40, 3);
        let index = dir.path().join("index");
        let first = VectorIndex::new(
            "m",
            7,
            10,
            index.clone(),
            Arc::clone(&db),
            Arc::new(AtomicBool::new(false)),
        );
        first.ensure("c", &|| false).unwrap();
        assert_eq!(first.status("c"), Some("hnsw"));
        assert!(
            index.join("c.hnsw").is_file(),
            "saved right after the build"
        );
        assert_eq!(
            first.save().unwrap(),
            0,
            "an unchanged graph is not written again"
        );
        let again = VectorIndex::new("m", 7, 10, index, db, Arc::new(AtomicBool::new(false)));
        again.preload_saved();
        again.ensure("c", &|| false).unwrap();
        assert_eq!(again.status("c"), Some("hnsw-loaded"));
        let mut want = recs.clone();
        want.sort();
        assert_eq!(live(&again), want);
        let hits = again
            .search(
                "c",
                &kv::read(&again.db).unwrap(),
                NearMode::Lexical,
                "word7",
                &[],
                5,
                f32::MIN,
                None,
                &|| false,
            )
            .unwrap();
        assert_eq!(
            hits.first().map(|h| h.0),
            Some(recs[7]),
            "the word index is rebuilt from the text"
        );
    }

    fn lexical_first(ix: &VectorIndex, word: &str) -> Option<Uuid> {
        let kv = kv::read(&ix.db).unwrap();
        let hits = ix
            .search(
                "c",
                &kv,
                NearMode::Lexical,
                word,
                &[],
                5,
                f32::MIN,
                None,
                &|| false,
            )
            .unwrap();
        hits.first().map(|h| h.0)
    }

    // @fr FR-13 @id TEST-UNIT-vec-load-bg-005 @type UNIT
    #[test]
    fn a_restart_rebuilds_the_word_index_from_the_saved_file_alone() {
        let (dir, db, recs) = seeded(40, 3);
        let index = dir.path().join("index");
        let first = VectorIndex::new(
            "m",
            7,
            10,
            index.clone(),
            Arc::clone(&db),
            Arc::new(AtomicBool::new(false)),
        );
        first.ensure("c", &|| false).unwrap();
        drop(first);
        // The passages leave the database without an epoch change: only the file can tell.
        let tx = db.begin_write().unwrap();
        for r in &recs {
            kv::del_prefix(&tx, PASSAGES, &key(&[&r.into_bytes()])).unwrap();
        }
        tx.commit().unwrap();
        let again = VectorIndex::new("m", 7, 10, index, db, Arc::new(AtomicBool::new(false)));
        again.ensure("c", &|| false).unwrap();
        assert_eq!(again.status("c"), Some("hnsw-loaded"));
        assert_eq!(
            lexical_first(&again, "word7"),
            Some(recs[7]),
            "texts read from the file"
        );
    }

    // @fr FR-13 @id TEST-UNIT-vec-load-bg-006 @type UNIT
    #[test]
    fn a_graph_file_without_texts_still_loads_and_is_saved_again_with_them() {
        let (dir, db, recs) = seeded(40, 3);
        let index = dir.path().join("index");
        let first = VectorIndex::new(
            "m",
            7,
            10,
            index.clone(),
            Arc::clone(&db),
            Arc::new(AtomicBool::new(false)),
        );
        first.ensure("c", &|| false).unwrap();
        drop(first);
        // Cut the texts section: the layout 0.5 and 0.6.0 wrote.
        let path = index.join("c.hnsw");
        let b = std::fs::read(&path).unwrap();
        let n = u64::from_le_bytes(b[0..8].try_into().unwrap()) as usize;
        let old = b[..8 + n + recs.len() * 17].to_vec();
        std::fs::write(&path, &old).unwrap();
        let again = VectorIndex::new("m", 7, 10, index, db, Arc::new(AtomicBool::new(false)));
        again.ensure("c", &|| false).unwrap();
        assert_eq!(
            again.status("c"),
            Some("hnsw-loaded"),
            "the graph is reused, not rebuilt"
        );
        assert!(
            std::fs::metadata(&path).unwrap().len() > old.len() as u64,
            "saved again with texts"
        );
        assert_eq!(lexical_first(&again, "word3"), Some(recs[3]));
    }

    // @fr FR-70 @id TEST-UNIT-vec-load-bg-007 @type UNIT
    #[test]
    fn closing_waits_for_the_loads_so_nothing_else_holds_the_database() {
        let (dir, db, _) = seeded(2000, 1);
        let stop = Arc::new(AtomicBool::new(false));
        let ix = VectorIndex::new(
            "m",
            7,
            10,
            dir.path().join("index"),
            Arc::clone(&db),
            Arc::clone(&stop),
        );
        let _ = ix.ensure("c", &|| true); // starts the load and gives up waiting at once
        stop.store(true, Ordering::Relaxed);
        ix.join_loaders();
        drop(ix);
        assert_eq!(
            Arc::strong_count(&db),
            1,
            "no load thread keeps the file open"
        );
    }
}
