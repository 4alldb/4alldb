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
use super::records::{label_of, load_doc};
use crate::cypher::{Dir, GraphSource, Uuid};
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
    let n = t.ids.len();
    let mut label: Vec<usize> = (0..n).collect();
    for _ in 0..LPA_ROUNDS {
        let mut changed = false;
        for i in 0..n {
            let mut w: BTreeMap<usize, f64> = BTreeMap::new();
            for (j, x) in &t.near[i] {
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

/// The community, hotspot and link insights of `coll`.
pub(crate) fn insights(kv: &dyn Kv, coll: &str, ids: &[Uuid]) -> Result<Vec<Insight>, DbError> {
    if ids.len() < MIN_GRAPH {
        return Ok(Vec::new());
    }
    let t = build(kv, ids)?;
    if t.near.iter().all(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();

    // Groups that hold together.
    let label = communities(&t);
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
    let rank = pagerank(&t);
    let top = rank.iter().copied().fold(0.0, f64::max);
    let mut order: Vec<usize> = (0..ids.len()).collect();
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
    let mut bridges = articulations(&t);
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
