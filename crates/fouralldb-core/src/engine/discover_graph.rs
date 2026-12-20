// SPDX-License-Identifier: AGPL-3.0-only
//! Patterns in the shape of the graph (ADR-0043): groups of records that hold together,
//! the records the rest lean on, and pairs that look related but share nothing. The graph is
//! the one the records already have, projected onto the records: two records are tied by every
//! entity they share, weighed by how rare that entity is. Each record keeps its 32 strongest
//! ties, so every method costs a constant per record.

use super::DbError;
use super::discover::Insight;
use super::graph::{self, KvGraph};
use super::kv::Kv;
use super::lexical;
use super::records::{label_of, load_doc};
use super::vector::{self, VectorIndex};
use crate::cypher::{Dir, GraphSource, Uuid};
use crate::fql::NearMode;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Strongest ties kept per record.
const MAX_TIES: usize = 32;
/// An entity linked to more records than this ties nobody to anybody in particular.
const MAX_ENTITY_DEGREE: usize = 200;
/// Records a graph needs before its shape says anything.
const MIN_GRAPH: usize = 30;
const LPA_ROUNDS: usize = 10;
const PAGERANK_ROUNDS: usize = 20;
const DAMPING: f64 = 0.85;
const MIN_COMMUNITY: usize = 5;
const MAX_REPORTED: usize = 10;
const MAX_PAIRS: usize = 100_000;
/// Records the vector-driven passes (topics, affinity) read at most.
const MAX_VECTOR_SCAN: usize = 2_000;
/// Neighbours kept per record in the k-NN graph of the notes.
const KNN: usize = 6;
/// Cosine two notes need before they read alike.
const AFFINITY_MIN: f32 = 0.80;

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// The records of one collection tied by shared entities.
struct Ties {
    /// Record IDs, in the order they were given.
    ids: Vec<Uuid>,
    /// Strongest ties of each record: (other record, weight), strongest first.
    near: Vec<Vec<(usize, f64)>>,
    /// Entity names and the records of each, for naming groups.
    entities: Vec<(String, Vec<usize>)>,
}

fn name_of(n: &crate::cypher::NodeData) -> Option<String> {
    ["key", "name", "code", "host", "title"]
        .iter()
        .find_map(|p| n.props.get(*p).and_then(serde_json::Value::as_str))
        .map(str::to_owned)
}

fn build(kv: &dyn Kv, ids: &[Uuid]) -> Result<Ties, DbError> {
    let g = KvGraph { kv };
    let mut index: HashMap<u64, usize> = HashMap::new();
    let mut anchors = Vec::with_capacity(ids.len());
    for (i, id) in ids.iter().enumerate() {
        let a = graph::anchor_of(kv, *id)?;
        anchors.push(a);
        if let Some(a) = a {
            index.insert(a, i);
        }
    }
    let mut members: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (i, a) in anchors.iter().enumerate() {
        let Some(a) = a else { continue };
        for rid in g.rels_of(*a, Dir::Out) {
            let Some(r) = g.rel(rid) else { continue };
            let Some(n) = g.node(r.to) else { continue };
            if n.labels
                .iter()
                .any(|l| l == "Record" || l == "Binary" || l == "MediaType")
            {
                continue;
            }
            let m = members.entry(r.to).or_default();
            if m.last() != Some(&i) {
                m.push(i);
            }
        }
    }
    let total = ids.len() as f64;
    let mut ties: Vec<HashMap<usize, f64>> = vec![HashMap::new(); ids.len()];
    let mut entities = Vec::new();
    for (node, m) in &members {
        if m.len() < 2 || m.len() > MAX_ENTITY_DEGREE {
            continue;
        }
        let w = (1.0 + total / m.len() as f64).ln();
        for (x, &a) in m.iter().enumerate() {
            for &b in &m[x + 1..] {
                *ties[a].entry(b).or_insert(0.0) += w;
                *ties[b].entry(a).or_insert(0.0) += w;
            }
        }
        entities.push((
            g.node(*node).and_then(|n| name_of(&n)).unwrap_or_default(),
            m.clone(),
        ));
    }
    let near = ties
        .into_iter()
        .map(|t| {
            let mut v: Vec<(usize, f64)> = t.into_iter().collect();
            v.sort_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
            v.truncate(MAX_TIES);
            v
        })
        .collect();
    Ok(Ties {
        ids: ids.to_vec(),
        near,
        entities,
    })
}

/// Label propagation: every record takes the label that weighs most among its ties; ties are
/// broken by the smallest label, and records are visited in order, so the result is the same
/// every time.
fn communities(t: &Ties) -> Vec<usize> {
    propagate(&t.near)
}

/// Label propagation over an adjacency list: every record takes the label that weighs most among
/// its ties; ties break by the smallest label, and records are visited in order, so the result is
/// the same every time.
fn propagate(adj: &[Vec<(usize, f64)>]) -> Vec<usize> {
    let n = adj.len();
    let mut label: Vec<usize> = (0..n).collect();
    for _ in 0..LPA_ROUNDS {
        let mut changed = false;
        for i in 0..n {
            let mut w: BTreeMap<usize, f64> = BTreeMap::new();
            for (j, x) in &adj[i] {
                *w.entry(label[*j]).or_insert(0.0) += x;
            }
            let best = w
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(l, _)| *l);
            if let Some(b) = best
                && b != label[i]
            {
                label[i] = b;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    label
}

fn pagerank(t: &Ties) -> Vec<f64> {
    let n = t.ids.len();
    let out: Vec<f64> = t.near.iter().map(|v| v.iter().map(|x| x.1).sum()).collect();
    let mut r = vec![1.0 / n as f64; n];
    for _ in 0..PAGERANK_ROUNDS {
        let dangling: f64 = (0..n).filter(|i| out[*i] == 0.0).map(|i| r[i]).sum();
        let mut next = vec![(1.0 - DAMPING) / n as f64 + DAMPING * dangling / n as f64; n];
        for i in 0..n {
            if out[i] > 0.0 {
                for (j, w) in &t.near[i] {
                    next[*j] += DAMPING * r[i] * w / out[i];
                }
            }
        }
        r = next;
    }
    r
}

/// Articulation points of the tie graph (iterative Tarjan): records whose removal splits their
/// component. Returns `(record index, parts the component falls into)`.
fn articulations(t: &Ties) -> Vec<(usize, u64)> {
    let n = t.ids.len();
    // An edge exists when either side kept the tie (the caps cut asymmetrically).
    let mut sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for (i, ties) in t.near.iter().enumerate() {
        for (j, _) in ties {
            sets[i].insert(*j);
            sets[*j].insert(i);
        }
    }
    let adj: Vec<Vec<usize>> = sets.into_iter().map(|s| s.into_iter().collect()).collect();
    let (mut disc, mut low, mut parent, mut parts) = (
        vec![usize::MAX; n],
        vec![0usize; n],
        vec![usize::MAX; n],
        vec![0u64; n],
    );
    let mut rooted = vec![false; n];
    let mut timer = 0usize;
    for root in 0..n {
        if disc[root] != usize::MAX || adj[root].is_empty() {
            continue;
        }
        rooted[root] = true;
        disc[root] = timer;
        low[root] = timer;
        timer += 1;
        let mut stack = vec![(root, 0usize)];
        while let Some(&(u, idx)) = stack.last() {
            if idx < adj[u].len() {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                let v = adj[u][idx];
                if disc[v] == usize::MAX {
                    parent[v] = u;
                    disc[v] = timer;
                    low[v] = timer;
                    timer += 1;
                    if u == root {
                        parts[root] += 1;
                    }
                    stack.push((v, 0));
                } else if disc[v] < disc[u] && v != parent[u] {
                    low[u] = low[u].min(disc[v]);
                }
            } else {
                stack.pop();
                if let Some(&(p, _)) = stack.last() {
                    low[p] = low[p].min(low[u]);
                    if p != root && low[u] >= disc[p] {
                        parts[p] += 1;
                    }
                }
            }
        }
    }
    let mut out: Vec<(usize, u64)> = Vec::new();
    for i in 0..n {
        if disc[i] == usize::MAX {
            continue;
        }
        if rooted[i] {
            if parts[i] >= 2 {
                out.push((i, parts[i]));
            }
        } else if parts[i] >= 1 {
            out.push((i, parts[i] + 1));
        }
    }
    out
}

fn label_for(kv: &dyn Kv, coll: &str, id: Uuid) -> String {
    load_doc(kv, coll, id)
        .ok()
        .flatten()
        .as_ref()
        .and_then(label_of)
        .unwrap_or_else(|| id.to_string()[..8].to_owned())
}

/// Every shape insight of `coll`: the patterns of the ties, of the note topics and affinities.
pub(crate) fn insights(
    kv: &dyn Kv,
    coll: &str,
    ids: &[Uuid],
    vi: Option<&VectorIndex>,
) -> Result<Vec<Insight>, DbError> {
    if ids.len() < MIN_GRAPH {
        return Ok(Vec::new());
    }
    let t = build(kv, ids)?;
    let mut out = shape(kv, coll, &t)?;
    if let Some(vi) = vi {
        out.extend(topics(kv, coll, ids, vi)?);
        out.extend(affinity(kv, coll, ids, vi, &t));
    }
    Ok(out)
}

/// Patterns in the shape of the ties: communities, hotspots, latent links and bridges.
fn shape(kv: &dyn Kv, coll: &str, t: &Ties) -> Result<Vec<Insight>, DbError> {
    let mut out = Vec::new();
    if t.near.iter().all(Vec::is_empty) {
        return Ok(out);
    }

    // Groups that hold together.
    let label = communities(t);
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, l) in label.iter().enumerate() {
        groups.entry(*l).or_default().push(i);
    }
    let mut found: Vec<(usize, usize, Vec<usize>)> = groups
        .into_iter()
        .filter(|(_, m)| m.len() >= MIN_COMMUNITY)
        .map(|(l, m)| (m.len(), l, m))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (size, _, members) in found.into_iter().take(MAX_REPORTED) {
        let inside: HashSet<usize> = members.iter().copied().collect();
        let (mut within, mut all) = (0.0, 0.0);
        for i in &members {
            for (j, w) in &t.near[*i] {
                all += w;
                if inside.contains(j) {
                    within += w;
                }
            }
        }
        let mut names: Vec<(usize, &str)> = t
            .entities
            .iter()
            .map(|(name, m)| {
                (
                    m.iter().filter(|i| inside.contains(i)).count(),
                    name.as_str(),
                )
            })
            .filter(|(c, n)| *c * 2 >= size && !n.is_empty())
            .collect();
        names.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let subject = names
            .iter()
            .take(3)
            .map(|(_, n)| *n)
            .collect::<Vec<_>>()
            .join("+");
        if subject.is_empty() {
            continue;
        }
        let cohesion = if all > 0.0 { within / all } else { 0.0 };
        out.push(Insight {
            kind: "community",
            subject,
            score: round3(cohesion),
            support: size as u64,
            state: None,
            method: "lpa-v1",
        });
    }

    // The records the rest lean on.
    let rank = pagerank(t);
    let top = rank.iter().copied().fold(0.0, f64::max);
    let mut order: Vec<usize> = (0..t.ids.len()).collect();
    order.sort_by(|a, b| rank[*b].total_cmp(&rank[*a]).then(a.cmp(b)));
    for i in order
        .into_iter()
        .take(3)
        .filter(|i| top > 0.0 && !t.near[*i].is_empty())
    {
        out.push(Insight {
            kind: "hotspot",
            subject: label_for(kv, coll, t.ids[i]),
            score: round3(rank[i] / top),
            support: t.near[i].len() as u64,
            state: None,
            method: "pagerank-v1",
        });
    }

    // Pairs with no tie of their own but many neighbours in common (Adamic-Adar).
    let direct: Vec<HashSet<usize>> = t
        .near
        .iter()
        .map(|v| v.iter().map(|x| x.0).collect())
        .collect();
    let mut pairs: HashMap<(usize, usize), (f64, u64)> = HashMap::new();
    for (z, ties) in t.near.iter().enumerate() {
        let w = 1.0 / (1.0 + ties.len() as f64).ln();
        for (x, (a, _)) in ties.iter().enumerate() {
            for (b, _) in &ties[x + 1..] {
                let key = (*a.min(b), *a.max(b));
                if direct[key.0].contains(&key.1)
                    || (pairs.len() >= MAX_PAIRS && !pairs.contains_key(&key))
                {
                    continue;
                }
                let e = pairs.entry(key).or_insert((0.0, 0));
                e.0 += w;
                e.1 += 1;
            }
        }
        let _ = z;
    }
    let mut ranked: Vec<((usize, usize), (f64, u64))> =
        pairs.into_iter().filter(|(_, v)| v.1 >= 3).collect();
    ranked.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then(a.0.cmp(&b.0)));
    let best = ranked.first().map_or(1.0, |p| p.1.0);
    for ((a, b), (aa, common)) in ranked.into_iter().take(MAX_REPORTED) {
        out.push(Insight {
            kind: "link",
            subject: format!(
                "{} <-> {}",
                label_for(kv, coll, t.ids[a]),
                label_for(kv, coll, t.ids[b])
            ),
            score: round3(aa / best),
            support: common,
            state: None,
            method: "adamic-adar-v1",
        });
    }

    // Records holding the component together: removing one splits it (Tarjan).
    let mut bridges = articulations(t);
    bridges.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (i, comps) in bridges.into_iter().take(MAX_REPORTED) {
        out.push(Insight {
            kind: "bridge",
            subject: label_for(kv, coll, t.ids[i]),
            score: 1.0,
            support: comps,
            state: None,
            method: "tarjan-v1",
        });
    }
    Ok(out)
}

/// Topics: groups the note vectors form, named by their most characteristic terms (c-TF-IDF).
fn topics(
    kv: &dyn Kv,
    coll: &str,
    ids: &[Uuid],
    vi: &VectorIndex,
) -> Result<Vec<Insight>, DbError> {
    let n = ids.len().min(MAX_VECTOR_SCAN);
    let index: HashMap<Uuid, usize> = ids
        .iter()
        .take(n)
        .enumerate()
        .map(|(i, &u)| (u, i))
        .collect();
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    let mut texts: Vec<String> = vec![String::new(); n];
    for (i, &id) in ids.iter().take(n).enumerate() {
        let ps = vector::passages_of(kv, id)?;
        let Some(p) = ps.iter().find(|p| !p.vector.is_empty()) else {
            continue;
        };
        texts[i] = p.text.clone();
        for (rid, cos) in vi.search(
            coll,
            kv,
            NearMode::Vector,
            "",
            &p.vector,
            KNN,
            0.5,
            None,
            &|| false,
        )? {
            if rid == id {
                continue;
            }
            if let Some(&j) = index.get(&rid) {
                adj[i].push((j, cos as f64));
            }
        }
    }
    // Undirected view: an edge exists when either side kept the neighbour.
    let mut sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for (i, near) in adj.iter().enumerate() {
        for (j, _) in near {
            sets[i].insert(*j);
            sets[*j].insert(i);
        }
    }
    let und: Vec<Vec<(usize, f64)>> = sets
        .into_iter()
        .map(|s| s.into_iter().map(|j| (j, 1.0)).collect())
        .collect();
    let label = propagate(&und);
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, l) in label.iter().enumerate() {
        groups.entry(*l).or_default().push(i);
    }
    let kept: Vec<(f64, Vec<usize>)> = groups
        .into_values()
        .filter(|m| m.len() >= MIN_COMMUNITY)
        .map(|members| {
            let inside: HashSet<usize> = members.iter().copied().collect();
            let (mut within, mut all) = (0.0, 0.0);
            for i in &members {
                for (j, x) in &adj[*i] {
                    all += x;
                    if inside.contains(j) {
                        within += x;
                    }
                }
            }
            (if all > 0.0 { within / all } else { 0.0 }, members)
        })
        .collect();
    let topics_n = kept.len() as f64;
    let mut tcounts: Vec<HashMap<String, u64>> = Vec::with_capacity(kept.len());
    for (_, members) in &kept {
        let mut m: HashMap<String, u64> = HashMap::new();
        for i in members {
            for t in lexical::terms(&texts[*i]) {
                *m.entry(t).or_insert(0) += 1;
            }
        }
        tcounts.push(m);
    }
    let mut df: HashMap<&str, u64> = HashMap::new();
    for tc in &tcounts {
        for t in tc.keys() {
            *df.entry(t.as_str()).or_insert(0) += 1;
        }
    }
    let mut out = Vec::new();
    for (pos, (cohesion, members)) in kept.iter().enumerate() {
        let mut ranked: Vec<(f64, &str)> = tcounts[pos]
            .iter()
            .map(|(t, c)| {
                (
                    (*c as f64) * (1.0 + topics_n / df[t.as_str()] as f64).ln(),
                    t.as_str(),
                )
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
        let subject = ranked
            .iter()
            .take(3)
            .map(|(_, t)| *t)
            .collect::<Vec<_>>()
            .join("+");
        if subject.is_empty() {
            continue;
        }
        out.push(Insight {
            kind: "topic",
            subject,
            score: round3(*cohesion),
            support: members.len() as u64,
            state: None,
            method: "lpa-hnsw-v1",
        });
    }
    out.sort_by(|a, b| b.support.cmp(&a.support).then(a.subject.cmp(&b.subject)));
    Ok(out)
}

/// Affinity: pairs whose notes read alike but which the ties do not connect within two hops.
fn affinity(kv: &dyn Kv, coll: &str, ids: &[Uuid], vi: &VectorIndex, t: &Ties) -> Vec<Insight> {
    let n = ids.len().min(MAX_VECTOR_SCAN);
    let index: HashMap<Uuid, usize> = ids
        .iter()
        .take(n)
        .enumerate()
        .map(|(i, &u)| (u, i))
        .collect();
    let tied = |i: usize, j: usize| {
        t.near[i].iter().any(|(x, _)| *x == j)
            || t.near[j].iter().any(|(x, _)| *x == i)
            || t.near[i]
                .iter()
                .any(|(x, _)| t.near[*x].iter().any(|(y, _)| *y == j))
    };
    let mut pairs: HashMap<(usize, usize), f64> = HashMap::new();
    for (i, &id) in ids.iter().take(n).enumerate() {
        let Ok(ps) = vector::passages_of(kv, id) else {
            continue;
        };
        let Some(p) = ps.iter().find(|p| !p.vector.is_empty()) else {
            continue;
        };
        let near = vi.search(
            coll,
            kv,
            NearMode::Vector,
            "",
            &p.vector,
            KNN,
            AFFINITY_MIN,
            None,
            // DISCOVER waits for the shared load; that load itself stops on shutdown.
            &|| false,
        );
        let Ok(near) = near else {
            continue;
        };
        for (rid, cos) in near {
            if rid == ids[i] {
                continue;
            }
            let Some(&j) = index.get(&rid) else {
                continue;
            };
            if j <= i || tied(i, j) {
                continue;
            }
            let e = pairs.entry((i, j)).or_insert(0.0);
            *e = e.max(cos as f64);
        }
    }
    let mut ranked: Vec<((usize, usize), f64)> = pairs.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .take(MAX_REPORTED)
        .map(|((i, j), cos)| Insight {
            kind: "affinity",
            subject: format!(
                "{} <-> {}",
                label_for(kv, coll, ids[i]),
                label_for(kv, coll, ids[j])
            ),
            score: round3(cos),
            support: 0,
            state: None,
            method: "vec-graph-v1",
        })
        .collect()
}
