// SPDX-License-Identifier: AGPL-3.0-only
//! Hierarchical navigable small world graph for approximate cosine search (vision §5.3, ADR-0012).
//! Vectors are unit length, so similarity = dot product. Deletion uses tombstones.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet};

/// HNSW parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HnswParams {
    /// Neighbours per node above layer 0 (layer 0 keeps 2·m).
    pub m: usize,
    /// Candidate list size while building.
    pub ef_construction: usize,
    /// Minimum candidate list size while searching.
    pub ef_search: usize,
}

impl Default for HnswParams {
    fn default() -> Self {
        HnswParams {
            m: 16,
            ef_construction: 120,
            ef_search: 64,
        }
    }
}

/// The index.
#[derive(Debug, Clone)]
pub struct Hnsw {
    p: HnswParams,
    dims: usize,
    data: Vec<f32>,
    /// links[node][layer] = neighbour ids.
    links: Vec<Vec<Vec<u32>>>,
    deleted: Vec<bool>,
    live: usize,
    entry: Option<u32>,
    top: usize,
    rng: u64,
}

#[derive(PartialEq, Clone, Copy)]
struct Cand(f32, u32);
impl Eq for Cand {}
impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.total_cmp(&o.0).then(self.1.cmp(&o.1))
    }
}

const MAGIC: &[u8; 8] = b"4AHNSW01";

/// Dot product with 8 independent accumulators so the compiler can vectorize it.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let tail: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    acc.iter().sum::<f32>() + tail
}

impl Hnsw {
    /// Empty index for vectors of `dims` dimensions.
    pub fn new(dims: usize, p: HnswParams) -> Hnsw {
        Hnsw {
            p,
            dims,
            data: Vec::new(),
            links: Vec::new(),
            deleted: Vec::new(),
            live: 0,
            entry: None,
            top: 0,
            rng: 0x2545_f491_4f6c_dd1d,
        }
    }

    fn vec(&self, id: u32) -> &[f32] {
        let i = id as usize * self.dims;
        &self.data[i..i + self.dims]
    }

    fn sim(&self, q: &[f32], id: u32) -> f32 {
        dot(self.vec(id), q)
    }

    fn random_level(&mut self) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let u = ((self.rng >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        let ml = 1.0 / (self.p.m as f64).ln();
        ((-u.ln() * ml) as usize).min(16)
    }

    fn cap(&self, layer: usize) -> usize {
        if layer == 0 { self.p.m * 2 } else { self.p.m }
    }

    /// Greedy best-first search on one layer; returns up to `ef` candidates, best first.
    fn search_layer(&self, q: &[f32], entries: &[u32], ef: usize, layer: usize) -> Vec<Cand> {
        let mut seen: HashSet<u32> = HashSet::with_capacity(ef * 8);
        seen.extend(entries.iter().copied());
        let mut frontier: BinaryHeap<Cand> =
            entries.iter().map(|&e| Cand(self.sim(q, e), e)).collect();
        let mut best: BinaryHeap<std::cmp::Reverse<Cand>> = frontier
            .iter()
            .map(|c| std::cmp::Reverse(Cand(c.0, c.1)))
            .collect();
        while best.len() > ef {
            best.pop();
        }
        while let Some(Cand(s, id)) = frontier.pop() {
            let worst = best.peek().map_or(f32::MIN, |w| w.0.0);
            if best.len() >= ef && s < worst {
                break;
            }
            for &n in self.links[id as usize]
                .get(layer)
                .map_or(&[][..], |v| v.as_slice())
            {
                if !seen.insert(n) {
                    continue;
                }
                let sn = self.sim(q, n);
                let worst = best.peek().map_or(f32::MIN, |w| w.0.0);
                if best.len() < ef || sn > worst {
                    frontier.push(Cand(sn, n));
                    best.push(std::cmp::Reverse(Cand(sn, n)));
                    if best.len() > ef {
                        best.pop();
                    }
                }
            }
        }
        let mut out: Vec<Cand> = best.into_iter().map(|r| r.0).collect();
        out.sort_by(|a, b| b.cmp(a));
        out
    }

    /// Neighbour selection heuristic (keeps diverse neighbours, HNSW paper alg. 4).
    fn select(&self, cands: &[Cand], m: usize) -> Vec<u32> {
        let mut out: Vec<u32> = Vec::with_capacity(m);
        for c in cands {
            if out.len() >= m {
                break;
            }
            let v = self.vec(c.1);
            if out.iter().all(|&o| self.sim(v, o) < c.0) {
                out.push(c.1);
            }
        }
        for c in cands {
            if out.len() >= m {
                break;
            }
            if !out.contains(&c.1) {
                out.push(c.1);
            }
        }
        out
    }

    /// Adds a vector; returns its node id (0, 1, 2, ...).
    pub fn insert(&mut self, v: &[f32]) -> u32 {
        let level = self.random_level();
        let plan = self.search_plan(v, level);
        let id = self.push_node(v, level);
        self.connect(id, level, plan);
        id
    }

    /// Candidate neighbours of a vector that would get `level`, per layer (index = layer), found
    /// in the graph as it is now. Read-only, so many can run at once.
    fn search_plan(&self, v: &[f32], level: usize) -> Vec<Vec<Cand>> {
        let Some(mut ep) = self.entry else {
            return Vec::new();
        };
        let mut q = v[..self.dims.min(v.len())].to_vec();
        q.resize(self.dims, 0.0);
        for layer in (level + 1..=self.top).rev() {
            ep = self.search_layer(&q, &[ep], 1, layer)[0].1;
        }
        let mut entries = vec![ep];
        let mut plan = vec![Vec::new(); level.min(self.top) + 1];
        for layer in (0..=level.min(self.top)).rev() {
            let cands = self.search_layer(&q, &entries, self.p.ef_construction, layer);
            entries = cands.iter().map(|c| c.1).collect();
            plan[layer] = cands;
        }
        plan
    }

    /// Stores the vector as an unlinked node; returns its id.
    fn push_node(&mut self, v: &[f32], level: usize) -> u32 {
        let id = self.links.len() as u32;
        self.data.extend_from_slice(&v[..self.dims.min(v.len())]);
        self.data.resize((id as usize + 1) * self.dims, 0.0);
        self.links.push(vec![Vec::new(); level + 1]);
        self.deleted.push(false);
        self.live += 1;
        id
    }

    /// Links a stored node using its candidate lists, and makes it the entry point when its
    /// level is the highest.
    fn connect(&mut self, id: u32, level: usize, plan: Vec<Vec<Cand>>) {
        if self.entry.is_none() {
            self.entry = Some(id);
            self.top = level;
            return;
        }
        for (layer, cands) in plan.into_iter().enumerate().rev() {
            if cands.is_empty() {
                continue;
            }
            let chosen = self.select(&cands, self.cap(layer));
            self.links[id as usize][layer] = chosen.clone();
            for &n in &chosen {
                let cap = self.cap(layer);
                let list = &mut self.links[n as usize][layer];
                list.push(id);
                if list.len() > cap {
                    let base = self.vec(n).to_vec();
                    let mut scored: Vec<Cand> = self.links[n as usize][layer]
                        .iter()
                        .map(|&x| Cand(self.sim(&base, x), x))
                        .collect();
                    scored.sort_by(|a, b| b.cmp(a));
                    // Overflow: keep the `cap` most similar (O(cap) similarities); the diversity
                    // heuristic is applied when a node's own list is chosen.
                    self.links[n as usize][layer] =
                        scored.into_iter().take(cap).map(|c| c.1).collect();
                }
            }
        }
        if level > self.top {
            self.top = level;
            self.entry = Some(id);
        }
    }

    /// Builds an index over `vectors` (node ids follow the input order) with up to `threads`
    /// threads. The first nodes go in one by one; the rest in batches whose candidate searches
    /// run in parallel on the graph as it was before the batch, then are linked in order, each
    /// node also considering the batch members linked before it. The result does not depend on
    /// `threads` (F3.4).
    pub fn build(dims: usize, p: HnswParams, vectors: &[&[f32]], threads: usize) -> Hnsw {
        let never = std::sync::atomic::AtomicBool::new(false);
        Self::build_until(dims, p, vectors, threads, &never).unwrap_or_else(|| Hnsw::new(dims, p))
    }

    /// [`Hnsw::build`] that gives up (`None`) between batches once `stop` is set: a build of
    /// several minutes must not keep a shutting-down server alive.
    pub fn build_until(
        dims: usize,
        p: HnswParams,
        vectors: &[&[f32]],
        threads: usize,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Option<Hnsw> {
        /// Nodes inserted one by one before batches start (the graph must exist to be searched).
        const SEED: usize = 2000;
        const MAX_BATCH: usize = 256;
        let mut h = Hnsw::new(dims, p);
        let seed = vectors.len().min(SEED);
        for v in &vectors[..seed] {
            h.insert(v);
        }
        let threads = threads.max(1);
        let mut at = seed;
        while at < vectors.len() {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            // Batches stay small against the graph so frozen-graph searches lose little.
            let size = (h.len() / 16).clamp(32, MAX_BATCH).min(vectors.len() - at);
            let batch = &vectors[at..at + size];
            let levels: Vec<usize> = (0..size).map(|_| h.random_level()).collect();
            let mut plans: Vec<Vec<Vec<Cand>>> = vec![Vec::new(); size];
            let per = size.div_ceil(threads);
            std::thread::scope(|s| {
                let g = &h;
                for ((vs, ls), out) in batch
                    .chunks(per)
                    .zip(levels.chunks(per))
                    .zip(plans.chunks_mut(per))
                {
                    s.spawn(move || {
                        for ((v, l), o) in vs.iter().zip(ls).zip(out.iter_mut()) {
                            *o = g.search_plan(v, *l);
                        }
                    });
                }
            });
            let first = h.links.len() as u32;
            for (k, ((v, &level), mut plan)) in batch.iter().zip(&levels).zip(plans).enumerate() {
                let id = h.push_node(v, level);
                plan.resize(plan.len().max(level + 1), Vec::new());
                // The batch members already linked are not in the frozen-graph plan.
                for other in first..id {
                    let on = h.links[other as usize].len();
                    let s = h.sim(h.vec(id), other);
                    for layer_plan in plan.iter_mut().take(on.min(level + 1)) {
                        layer_plan.push(Cand(s, other));
                    }
                }
                if k > 0 {
                    for c in plan.iter_mut() {
                        c.sort_by(|a, b| b.cmp(a));
                        c.truncate(h.p.ef_construction);
                    }
                }
                h.connect(id, level, plan);
            }
            at += size;
        }
        Some(h)
    }

    /// Marks a node deleted.
    pub fn delete(&mut self, id: u32) {
        if let Some(d) = self.deleted.get_mut(id as usize)
            && !*d
        {
            *d = true;
            self.live -= 1;
        }
    }

    /// Number of live nodes.
    pub fn live(&self) -> usize {
        self.live
    }

    /// Number of nodes including deleted ones.
    pub fn len(&self) -> usize {
        self.links.len()
    }

    /// True when the index has no nodes.
    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// The `k` most similar live nodes, best first.
    pub fn search(&self, q: &[f32], k: usize) -> Vec<(u32, f32)> {
        let Some(mut ep) = self.entry else {
            return Vec::new();
        };
        if q.len() != self.dims || self.live == 0 {
            return Vec::new();
        }
        for layer in (1..=self.top).rev() {
            ep = self.search_layer(q, &[ep], 1, layer)[0].1;
        }
        // Tombstones still route the search; widen ef so enough live nodes remain.
        let dead_share = 1.0 - self.live as f64 / self.len() as f64;
        let ef = ((self.p.ef_search.max(k) as f64) / (1.0 - dead_share).max(0.2)).ceil() as usize;
        self.search_layer(q, &[ep], ef, 0)
            .into_iter()
            .filter(|c| !self.deleted[c.1 as usize])
            .take(k)
            .map(|c| (c.1, c.0))
            .collect()
    }

    /// Serializes the index (with vectors) and an `epoch` stamp.
    pub fn to_bytes(&self, epoch: u64) -> Vec<u8> {
        let mut b = Vec::with_capacity(64 + self.data.len() * 4 + self.links.len() * 160);
        b.extend_from_slice(MAGIC);
        for x in [
            epoch,
            self.dims as u64,
            self.p.m as u64,
            self.p.ef_construction as u64,
            self.p.ef_search as u64,
            self.links.len() as u64,
            self.entry.map_or(u64::MAX, u64::from),
            self.top as u64,
        ] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in &self.data {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for (node, layers) in self.links.iter().enumerate() {
            b.push(u8::from(self.deleted[node]));
            b.push(layers.len() as u8);
            for l in layers {
                b.extend_from_slice(&(l.len() as u16).to_le_bytes());
                for n in l {
                    b.extend_from_slice(&n.to_le_bytes());
                }
            }
        }
        let sum = blake3::hash(&b);
        b.extend_from_slice(&sum.as_bytes()[..8]);
        b
    }

    /// Restores an index and its epoch; `None` when the bytes are not a valid index.
    pub fn from_bytes(b: &[u8]) -> Option<(Hnsw, u64)> {
        let body = b.get(..b.len().checked_sub(8)?)?;
        if blake3::hash(body).as_bytes()[..8] != b[b.len() - 8..] || !body.starts_with(MAGIC) {
            return None;
        }
        let mut pos = MAGIC.len();
        let mut u64_at = || {
            let v = u64::from_le_bytes(body.get(pos..pos + 8)?.try_into().ok()?);
            pos += 8;
            Some(v)
        };
        let (epoch, dims, m, efc, efs, n, entry, top) = (
            u64_at()?,
            u64_at()? as usize,
            u64_at()? as usize,
            u64_at()? as usize,
            u64_at()? as usize,
            u64_at()? as usize,
            u64_at()?,
            u64_at()? as usize,
        );
        let floats = n.checked_mul(dims)?;
        let data: Vec<f32> = body
            .get(pos..pos + floats * 4)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        pos += floats * 4;
        let mut links = Vec::with_capacity(n);
        let mut deleted = Vec::with_capacity(n);
        for _ in 0..n {
            deleted.push(*body.get(pos)? == 1);
            let layers = *body.get(pos + 1)? as usize;
            pos += 2;
            let mut ls = Vec::with_capacity(layers);
            for _ in 0..layers {
                let cnt = u16::from_le_bytes(body.get(pos..pos + 2)?.try_into().ok()?) as usize;
                pos += 2;
                let ids: Vec<u32> = body
                    .get(pos..pos + cnt * 4)?
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c))
                    .collect();
                if ids.iter().any(|&x| x as usize >= n) {
                    return None;
                }
                pos += cnt * 4;
                ls.push(ids);
            }
            links.push(ls);
        }
        let live = deleted.iter().filter(|d| !**d).count();
        let entry = if entry == u64::MAX {
            None
        } else {
            Some(u32::try_from(entry).ok()?)
        };
        Some((
            Hnsw {
                p: HnswParams {
                    m,
                    ef_construction: efc,
                    ef_search: efs,
                },
                dims,
                data,
                links,
                deleted,
                live,
                entry,
                top,
                rng: 0x2545_f491_4f6c_dd1d ^ n as u64,
            },
            epoch,
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    fn unit(dims: usize, seed: u64) -> Vec<f32> {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut v: Vec<f32> = (0..dims)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
            })
            .collect();
        let n = v.iter().map(|a| a * a).sum::<f32>().sqrt();
        v.iter_mut().for_each(|a| *a /= n);
        v
    }

    fn exact(data: &[Vec<f32>], q: &[f32], k: usize, dead: &[u32]) -> Vec<u32> {
        let mut s: Vec<(u32, f32)> = data
            .iter()
            .enumerate()
            .filter(|(i, _)| !dead.contains(&(*i as u32)))
            .map(|(i, v)| (i as u32, v.iter().zip(q).map(|(a, b)| a * b).sum()))
            .collect();
        s.sort_by(|a, b| b.1.total_cmp(&a.1));
        s.into_iter().take(k).map(|x| x.0).collect()
    }

    // @id TEST-INT-find-045 @fr FR-13 @type INTEGRATION
    #[test]
    fn approximate_search_has_high_recall_against_exact_search() {
        let dims = 64;
        let data: Vec<Vec<f32>> = (0..5000).map(|i| unit(dims, i)).collect();
        let mut h = Hnsw::new(dims, HnswParams::default());
        for v in &data {
            h.insert(v);
        }
        let mut hits = 0;
        let queries = 100;
        for qi in 0..queries {
            let q = unit(dims, 1_000_000 + qi);
            let got: Vec<u32> = h.search(&q, 10).into_iter().map(|x| x.0).collect();
            let want = exact(&data, &q, 10, &[]);
            hits += want.iter().filter(|w| got.contains(w)).count();
        }
        let recall = hits as f64 / (queries * 10) as f64;
        assert!(recall >= 0.95, "recall@10 = {recall}");
        let top = h.search(&data[42], 1);
        assert_eq!(top[0].0, 42);
        assert!((top[0].1 - 1.0).abs() < 1e-4);
    }

    #[test]
    fn deleted_nodes_never_come_back_and_persistence_round_trips() {
        let dims = 32;
        let data: Vec<Vec<f32>> = (0..2000).map(|i| unit(dims, i)).collect();
        let mut h = Hnsw::new(dims, HnswParams::default());
        for v in &data {
            h.insert(v);
        }
        let dead: Vec<u32> = (0..2000).step_by(3).collect();
        for d in &dead {
            h.delete(*d);
        }
        assert_eq!(h.live(), 2000 - dead.len());
        for qi in 0..20 {
            let q = unit(dims, 50_000 + qi);
            assert!(h.search(&q, 10).iter().all(|(id, _)| !dead.contains(id)));
        }
        let bytes = h.to_bytes(77);
        let (back, epoch) = Hnsw::from_bytes(&bytes).unwrap();
        assert_eq!(epoch, 77);
        let q = unit(dims, 9);
        assert_eq!(back.search(&q, 10), h.search(&q, 10));
        assert!(Hnsw::from_bytes(&bytes[..bytes.len() / 2]).is_none());
        assert!(Hnsw::from_bytes(b"garbage").is_none());
        assert!(
            Hnsw::new(4, HnswParams::default())
                .search(&[1.0, 0.0, 0.0, 0.0], 3)
                .is_empty()
        );
    }

    fn recall(h: &Hnsw, data: &[Vec<f32>], queries: u64) -> f64 {
        let mut hits = 0;
        for qi in 0..queries {
            let q = unit(data[0].len(), 2_000_000 + qi);
            let got: Vec<u32> = h.search(&q, 10).into_iter().map(|x| x.0).collect();
            hits += exact(data, &q, 10, &[])
                .iter()
                .filter(|w| got.contains(w))
                .count();
        }
        hits as f64 / (queries * 10) as f64
    }

    // @id TEST-INT-find-046 @fr FR-13 @fr NFR-02 @type INTEGRATION
    // Why: F3.4 — the parallel bulk build must keep the recall of the sequential one, give the
    // same graph whatever the number of threads, and keep every vector (ids in input order).
    #[test]
    fn parallel_build_keeps_recall_is_deterministic_and_keeps_input_order() {
        let dims = 32;
        let data: Vec<Vec<f32>> = (0..4000).map(|i| unit(dims, i)).collect();
        let refs: Vec<&[f32]> = data.iter().map(Vec::as_slice).collect();
        let one = Hnsw::build(dims, HnswParams::default(), &refs, 1);
        let four = Hnsw::build(dims, HnswParams::default(), &refs, 4);
        assert_eq!(one.len(), 4000);
        assert_eq!(four.len(), 4000);
        assert_eq!(
            one.to_bytes(1),
            four.to_bytes(1),
            "same graph for 1 and 4 threads"
        );
        let mut seq = Hnsw::new(dims, HnswParams::default());
        for v in &data {
            seq.insert(v);
        }
        let (r, base) = (recall(&four, &data, 100), recall(&seq, &data, 100));
        assert!(
            r >= base - 0.01 && r >= 0.9,
            "parallel recall@10 {r} vs sequential {base}"
        );
        for id in [0usize, 777, 3999] {
            let top = four.search(&data[id], 1);
            assert_eq!(top[0].0 as usize, id);
        }
        // Small inputs and empty input work.
        assert_eq!(
            Hnsw::build(dims, HnswParams::default(), &refs[..5], 4).len(),
            5
        );
        assert!(Hnsw::build(dims, HnswParams::default(), &[], 4).is_empty());
    }

    // @id TEST-PERF-hnsw-001 @fr NFR-02 @type PERF
    #[test]
    #[ignore = "measurement: cargo test -p fouralldb-core --release --lib hnsw_build_speed -- --ignored --nocapture"]
    fn hnsw_build_speed() {
        let dims = 256;
        let data: Vec<Vec<f32>> = (0..40_000).map(|i| unit(dims, i)).collect();
        let refs: Vec<&[f32]> = data.iter().map(Vec::as_slice).collect();
        let t = std::time::Instant::now();
        let mut seq = Hnsw::new(dims, HnswParams::default());
        for v in &data {
            seq.insert(v);
        }
        println!(
            "sequential insert: {:.1}s recall@10 {:.3}",
            t.elapsed().as_secs_f64(),
            recall(&seq, &data, 50)
        );
        for threads in [1, 2, 4, 8] {
            let t = std::time::Instant::now();
            let h = Hnsw::build(dims, HnswParams::default(), &refs, threads);
            let secs = t.elapsed().as_secs_f64();
            println!(
                "threads {threads}: {secs:.1}s recall@10 {:.3}",
                recall(&h, &data, 50)
            );
        }
    }
}
