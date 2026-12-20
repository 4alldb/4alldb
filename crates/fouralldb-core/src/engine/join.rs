// SPDX-License-Identifier: AGPL-3.0-only
//! JOIN between the documents of collections of one database (ADR-0050, FR-133..FR-142).
//!
//! A join filters the root records and lists, for each kept root, the records each alias
//! matched. One row per root: no cartesian product, so counts, LIMIT, EXPECT and proofs keep
//! their meaning.

use super::JoinSchema;
use super::kv::Kv;
use super::records::{self, Hits};
use super::{Ctx, DbError};
use crate::doc;
use crate::fql::{Cond, JoinOn, JoinSpec, JoinUsing, Projection, Verbosity};
use crate::id::Uuid;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Keys of one document for the ON paths: tuples of normalized values.
const MAX_KEYS: usize = 64;
/// Value pairs `USING NEAR` may compare.
const MAX_NEAR_PAIRS: usize = 1_000_000;
const FUZZY_MIN: f32 = 0.6;
/// Joined records read to tell why a strict JOIN missed (`4QL-JOIN-STRICT-MISS`).
const MISS_SCAN: usize = 10_000;
const NEAR_MIN: f32 = 0.75;

/// The WHERE of a joined statement, split by alias.
pub(crate) struct Split {
    /// Conditions on the root.
    pub root: Option<Cond>,
    /// Conditions on the records of each alias.
    pub sides: HashMap<String, Cond>,
}

/// Splits the conjuncts of `filter` (grouped by the parser) between the root and the aliases.
pub(crate) fn split(filter: Option<&Cond>) -> Split {
    let parts: Vec<Cond> = match filter {
        Some(Cond::And(v)) => v.clone(),
        Some(c) => vec![c.clone()],
        None => Vec::new(),
    };
    let (mut root, mut sides) = (Vec::new(), HashMap::<String, Vec<Cond>>::new());
    for c in parts {
        match c {
            Cond::Joined { alias, cond, .. } => sides.entry(alias).or_default().push(*cond),
            other => root.push(other),
        }
    }
    let all = |mut v: Vec<Cond>| {
        if v.len() == 1 {
            v.remove(0)
        } else {
            Cond::And(v)
        }
    };
    Split {
        root: (!root.is_empty()).then(|| all(root)),
        sides: sides.into_iter().map(|(a, v)| (a, all(v))).collect(),
    }
}

/// A matched record of one alias and its pair score (`FUZZY`/`NEAR`).
type Match = (Uuid, Option<f32>);
/// Alias → its collection and the documents read for it.
type Docs = HashMap<String, (String, HashMap<Uuid, Map<String, Value>>)>;
/// Key tuple → records holding it and the raw texts behind it.
pub(crate) type KeyIndex = HashMap<Vec<String>, (Vec<Uuid>, HashSet<Vec<String>>)>;
/// Key indexes by collection and paths, each valid for one write generation.
pub(crate) type Cache = HashMap<(String, Vec<String>), (u64, Arc<KeyIndex>)>;
/// Indexes kept at once.
// shortcut: the cache is cleared when full and holds whole collections; an LRU and a byte
// budget when large collections are joined by many paths.
const MAX_CACHED: usize = 16;
/// Scores of one outer text against every distinct inner text.
type Scorer<'a> = Box<dyn Fn(&str) -> Vec<(usize, f32)> + 'a>;

/// What the roots that passed the joins matched.
pub(crate) struct Joined {
    /// Alias and collection of each join, in order.
    pub joins: Vec<(String, String)>,
    /// Root → per join, its records.
    pub rows: HashMap<Uuid, Vec<Vec<Match>>>,
    /// Warnings (code, args).
    pub warnings: Vec<(&'static str, Vec<(&'static str, String)>)>,
    /// Plan steps.
    pub plan: Vec<Value>,
}

/// Normalized form of one scalar (FR-136): case, accents and spacing ignored; a string holding a
/// canonical number equals that number; `null`, objects and empty text never match.
pub(crate) fn norm(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(format!("n:{}", canon_number(n.as_f64()?))),
        Value::Bool(b) => Some(format!("b:{b}")),
        Value::String(s) => {
            let words: Vec<&str> = s.split_whitespace().collect();
            if words.is_empty() {
                return None;
            }
            let t = crate::embed::fold(&words.join(" "));
            Some(match canonical_numeric(&t) {
                Some(x) => format!("n:{}", canon_number(x)),
                None => format!("s:{t}"),
            })
        }
        _ => None,
    }
}

fn canon_number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// The number a text spells in canonical form (`10`, `-3`, `2.5`); `007`, `1.0`, `+1` are text.
fn canonical_numeric(t: &str) -> Option<f64> {
    let x: f64 = t.parse().ok()?;
    (x.is_finite() && canon_number(x) == t).then_some(x)
}

/// Every value of a path, arrays expanded.
fn values<'a>(d: &'a Map<String, Value>, p: &doc::DocPath) -> Vec<&'a Value> {
    doc::get_path(d, p)
        .into_iter()
        .flat_map(|v| match v {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        })
        .collect()
}

/// Normalized key tuples of `d` over `paths` (product of their values, capped).
fn keys(d: &Map<String, Value>, paths: &[&doc::DocPath]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    for p in paths {
        let vals: Vec<String> = values(d, p).into_iter().filter_map(norm).collect();
        let mut next = Vec::new();
        for k in &out {
            for v in &vals {
                if next.len() == MAX_KEYS {
                    break;
                }
                let mut k = k.clone();
                k.push(v.clone());
                next.push(k);
            }
        }
        out = next;
    }
    out.sort();
    out.dedup();
    out
}

/// How the key of a document is made: normalized (FR-136) or strict, by the masks (FR-140).
#[derive(Clone, Copy)]
enum Keys<'a> {
    Normalized,
    Strict(&'a dyn JoinSchema),
}

impl Keys<'_> {
    fn of(self, coll: &str, d: &Map<String, Value>, paths: &[&doc::DocPath]) -> Vec<Vec<String>> {
        match self {
            Keys::Normalized => keys(d, paths),
            Keys::Strict(s) => {
                let p: Vec<String> = paths.iter().map(|p| p.as_string()).collect();
                s.key(coll, &p, d)
                    .map(|k| vec![vec![k]])
                    .unwrap_or_default()
            }
        }
    }

    fn name(self) -> &'static str {
        match self {
            Keys::Normalized => "normalized",
            Keys::Strict(_) => "strict",
        }
    }
}

/// Raw text of the first value of each path, for the `4QL-JOIN-NORMALIZED` check.
fn raw(d: &Map<String, Value>, paths: &[&doc::DocPath]) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            values(d, p)
                .first()
                .map_or(String::new(), |v| v.to_string())
        })
        .collect()
}

fn trigrams(s: &str) -> HashSet<String> {
    let c: Vec<char> = format!("  {s} ").chars().collect();
    c.windows(3).map(|w| w.iter().collect()).collect()
}

/// Records of `coll` that satisfy `cond` (every record without it), with their documents.
fn candidates(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    cond: Option<&Cond>,
) -> Result<Hits, DbError> {
    let q = records::build_query(ctx, kv, coll, cond)?;
    records::matching(ctx, kv, coll, &q)
}

fn cancelled(ctx: &Ctx<'_>) -> Result<(), DbError> {
    if ctx.cancelled() {
        return Err(DbError::new(
            "SRV-TIMEOUT",
            &[("limit", "cancelled".into())],
        ));
    }
    Ok(())
}

/// Key index of every record of `coll`.
fn build_index(
    ctx: &Ctx<'_>,
    how: Keys<'_>,
    coll: &str,
    docs: &Hits,
    paths: &[&doc::DocPath],
) -> Result<KeyIndex, DbError> {
    let mut ix: KeyIndex = HashMap::new();
    for (id, d) in docs {
        cancelled(ctx)?;
        let r = raw(d, paths);
        for k in how.of(coll, d, paths) {
            let e = ix.entry(k).or_default();
            e.0.push(*id);
            e.1.insert(r.clone());
        }
    }
    Ok(ix)
}

/// The key index of the whole collection, from the cache when no write happened since (`generation`).
fn index_for(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    how: Keys<'_>,
    coll: &str,
    paths: &[&doc::DocPath],
    generation: u64,
) -> Result<(Arc<KeyIndex>, bool), DbError> {
    let mut parts: Vec<String> = paths.iter().map(|p| p.as_string()).collect();
    parts.push(how.name().to_owned());
    let key = (coll.to_owned(), parts);
    let lock = || {
        ctx.engine
            .join_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    };
    if let Some((g, ix)) = lock().get(&key)
        && *g == generation
    {
        return Ok((ix.clone(), true));
    }
    let all = candidates(ctx, kv, coll, None)?;
    let ix = Arc::new(build_index(ctx, how, coll, &all, paths)?);
    let mut c = lock();
    if c.len() >= MAX_CACHED {
        c.clear();
    }
    c.insert(key, (generation, ix.clone()));
    Ok((ix, false))
}

/// Text of a pair shown in a warning, unless either side may hold a credential.
fn example(kv: &dyn Kv, sides: [(&str, &str, &str); 2]) -> Result<String, DbError> {
    for (coll, path, value) in sides {
        let top = path.split('.').next().unwrap_or(path);
        let plain = value.trim_matches('"');
        if crate::secrets::check(path, plain).is_some()
            || super::derive_admin::quarantined(kv, coll)?.contains(top)
        {
            return Ok("-".into());
        }
    }
    Ok(format!("{} × {}", sides[0].2, sides[1].2))
}

/// Applies the joins to the root `hits`: keeps the roots that satisfy them (FR-134) and returns
/// what each kept root matched. `write`: the statement changes the roots (FR-137).
#[allow(
    clippy::too_many_arguments,
    reason = "the statement, its snapshot and generation, the joins, the split WHERE and the roots"
)]
pub(crate) fn run(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    root_coll: &str,
    spec: &JoinSpec,
    sides: &HashMap<String, Cond>,
    hits: &mut Hits,
    write: bool,
    generation: Option<u64>,
) -> Result<Joined, DbError> {
    let mut out = Joined {
        joins: Vec::new(),
        rows: HashMap::new(),
        warnings: Vec::new(),
        plan: Vec::new(),
    };
    // Documents of every alias, for the joins that read them as their outer side.
    let mut docs: Docs = HashMap::new();
    docs.insert(
        spec.root.clone(),
        (root_coll.to_owned(), hits.iter().cloned().collect()),
    );
    // Per join: outer record → its matches.
    let mut links: Vec<HashMap<Uuid, Vec<Match>>> = Vec::new();
    let mut parents: Vec<usize> = Vec::new();
    let schema = ctx.engine.join_schema(kv)?;
    let index_of = |alias: &str, joins: &[(String, String)]| {
        joins
            .iter()
            .position(|(a, _)| a == alias)
            .map_or(0, |i| i + 1)
    };
    for j in &spec.joins {
        let started = std::time::Instant::now();
        records::collection(kv, &j.collection)?;
        let earlier: Vec<(String, String)> =
            std::iter::once((spec.root.clone(), root_coll.to_owned()))
                .chain(out.joins.iter().cloned())
                .collect();
        let (on, from_masks) = match (&schema, j.on.is_empty()) {
            (_, false) => (j.on.clone(), false),
            (Some(s), true) => (
                declared_on(s.as_ref(), &earlier, &j.alias, &j.collection)?,
                true,
            ),
            (None, true) => {
                return Err(DbError::new(
                    "4QL-JOIN-ON-REQUIRED",
                    &[("name", j.alias.clone())],
                ));
            }
        };
        let outer_alias = on[0].outer.clone();
        let outer_coll_name = earlier
            .iter()
            .find(|(a, _)| *a == outer_alias)
            .map(|(_, c)| c.clone())
            .unwrap_or_default();
        // Strict when the masks define the relation or declare both fields of every pair.
        let strict = schema.as_deref().filter(|s| {
            from_masks
                || on.iter().all(|o| {
                    s.declared(&outer_coll_name, &o.outer_path.as_string())
                        && s.declared(&j.collection, &o.inner_path.as_string())
                })
        });
        let using = match (strict, j.using) {
            (Some(_), JoinUsing::Fuzzy | JoinUsing::Near) => {
                out.warnings
                    .push(("4QL-JOIN-STRICT", vec![("name", j.alias.clone())]));
                JoinUsing::Exact
            }
            (_, u) => u,
        };
        if write && using != JoinUsing::Exact {
            return Err(DbError::new(
                "4QL-JOIN-APPROX-WRITE",
                &[("name", j.alias.clone())],
            ));
        }
        let how = strict.map_or(Keys::Normalized, Keys::Strict);
        let side = sides.get(&j.alias);
        let inner_paths: Vec<&doc::DocPath> = on.iter().map(|o| &o.inner_path).collect();
        // Exact matches probe a cached index of the whole collection; the side's own conditions
        // are then read only on the records that matched.
        let cached = match (using, generation) {
            (JoinUsing::Exact, Some(g)) => {
                Some(index_for(ctx, kv, how, &j.collection, &inner_paths, g)?)
            }
            _ => None,
        };
        let mut inner = match cached {
            Some(_) => Vec::new(),
            None => candidates(ctx, kv, &j.collection, side)?,
        };
        let reused = cached.as_ref().is_some_and(|c| c.1);
        // A later join reads this alias as its outer side, or may, when its ON comes from masks.
        let later_outer = spec
            .joins
            .iter()
            .any(|k| k.on.is_empty() || k.on.iter().any(|o| o.outer == j.alias));
        let outer_paths: Vec<&doc::DocPath> = on.iter().map(|o| &o.outer_path).collect();
        let (outer_coll, outer_docs) = docs
            .get(&outer_alias)
            .ok_or_else(|| DbError::new("4QL-JOIN-ON", &[("name", outer_alias.clone())]))?;
        let mut link: HashMap<Uuid, Vec<Match>> = HashMap::new();
        let mode = match using {
            JoinUsing::Exact => {
                // Hash join: key → inner records, and the raw texts behind each key.
                let ix = match &cached {
                    Some((ix, _)) => ix.clone(),
                    None => Arc::new(build_index(ctx, how, &j.collection, &inner, &inner_paths)?),
                };
                // Outer records whose match needed normalization, and the inner ids of that key.
                let mut normalized: Vec<(Vec<Uuid>, (String, String))> = Vec::new();
                for (oid, od) in outer_docs {
                    cancelled(ctx)?;
                    let r = raw(od, &outer_paths);
                    let mut found: Vec<Match> = Vec::new();
                    for k in how.of(outer_coll, od, &outer_paths) {
                        if let Some((ids, raws)) = ix.get(&k) {
                            found.extend(ids.iter().map(|i| (*i, None)));
                            if !raws.contains(&r) {
                                let other = raws.iter().next().cloned().unwrap_or_default();
                                normalized.push((ids.clone(), (r.join(", "), other.join(", "))));
                            }
                        }
                    }
                    found.sort_by_key(|m| m.0);
                    found.dedup_by_key(|m| m.0);
                    if !found.is_empty() {
                        link.insert(*oid, found);
                    }
                }
                if cached.is_some() && (side.is_some() || later_outer) {
                    let mut ids: Vec<Uuid> = link.values().flatten().map(|m| m.0).collect();
                    ids.sort();
                    ids.dedup();
                    inner = records::filter_ids(ctx, kv, &j.collection, side, ids)?;
                    if side.is_some() {
                        let keep: HashSet<Uuid> = inner.iter().map(|(i, _)| *i).collect();
                        link.retain(|_, v| {
                            v.retain(|m| keep.contains(&m.0));
                            !v.is_empty()
                        });
                        normalized.retain(|(ids, _)| ids.iter().any(|i| keep.contains(i)));
                    }
                }
                if strict.is_some() {
                    // Raw texts differ under masks only by what the type allows (`1.0` = `1`).
                    normalized.clear();
                    let missed: Vec<&Map<String, Value>> = outer_docs
                        .iter()
                        .filter(|(id, _)| !link.contains_key(*id))
                        .map(|(_, d)| d)
                        .collect();
                    if let Some(w) =
                        strict_miss(ctx, kv, &j.collection, &missed, &outer_paths, &inner_paths)?
                    {
                        let (op, ip) = (outer_paths[0].as_string(), inner_paths[0].as_string());
                        let (count, checked, total, (a, b)) = w;
                        let ex = example(kv, [(outer_coll, &op, &a), (&j.collection, &ip, &b)])?;
                        out.warnings.push((
                            "4QL-JOIN-STRICT-MISS",
                            vec![
                                ("count", count.to_string()),
                                ("outer", format!("{outer_alias}.{op}")),
                                ("inner", format!("{}.{ip}", j.alias)),
                                ("checked", checked.to_string()),
                                ("total", total.to_string()),
                                ("example", ex),
                            ],
                        ));
                    }
                }
                let differ = normalized.len();
                if let Some((_, (a, b))) = normalized.into_iter().next() {
                    let (op, ip) = (outer_paths[0].as_string(), inner_paths[0].as_string());
                    let ex = example(kv, [(outer_coll, &op, &a), (&j.collection, &ip, &b)])?;
                    out.warnings.push((
                        "4QL-JOIN-NORMALIZED",
                        vec![
                            ("count", differ.to_string()),
                            ("outer", format!("{}.{op}", outer_alias)),
                            ("inner", format!("{}.{ip}", j.alias)),
                            ("example", ex),
                        ],
                    ));
                }
                how.name()
            }
            JoinUsing::Fuzzy | JoinUsing::Near => {
                let min = match &j.min_score {
                    Some(a) => ctx.bind(a)?.as_f64().ok_or_else(|| {
                        DbError::new(
                            "4QL-VALUE",
                            &[("detail", "MIN SCORE must be a number".into())],
                        )
                    })? as f32,
                    None if using == JoinUsing::Fuzzy => FUZZY_MIN,
                    None => NEAR_MIN,
                };
                let text = |v: &str| v.split_once(':').map_or(v, |(_, t)| t).to_owned();
                // Distinct inner texts and who holds them.
                let mut holders: HashMap<String, Vec<Uuid>> = HashMap::new();
                for (id, d) in &inner {
                    for k in keys(d, &inner_paths) {
                        holders.entry(text(&k[0])).or_default().push(*id);
                    }
                }
                let texts: Vec<&String> = holders.keys().collect();
                let score_pairs: Scorer<'_> = if using == JoinUsing::Fuzzy {
                    let grams: Vec<HashSet<String>> = texts.iter().map(|t| trigrams(t)).collect();
                    let mut inv: HashMap<&str, Vec<usize>> = HashMap::new();
                    for (i, g) in grams.iter().enumerate() {
                        for t in g {
                            inv.entry(t.as_str()).or_default().push(i);
                        }
                    }
                    let inv: HashMap<String, Vec<usize>> =
                        inv.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
                    Box::new(move |s: &str| {
                        let a = trigrams(s);
                        let mut shared: HashMap<usize, usize> = HashMap::new();
                        for t in &a {
                            for i in inv.get(t).into_iter().flatten() {
                                *shared.entry(*i).or_default() += 1;
                            }
                        }
                        shared
                            .into_iter()
                            .map(|(i, n)| (i, n as f32 / (a.len() + grams[i].len() - n) as f32))
                            .collect()
                    })
                } else {
                    let outer_n: HashSet<String> = outer_docs
                        .values()
                        .flat_map(|d| keys(d, &outer_paths))
                        .map(|k| text(&k[0]))
                        .collect();
                    if outer_n.len().saturating_mul(texts.len()) > MAX_NEAR_PAIRS {
                        return Err(DbError::new(
                            "SRV-RESULT-LIMIT",
                            &[("limit", MAX_NEAR_PAIRS.to_string())],
                        ));
                    }
                    let model = &ctx.engine.model;
                    let vecs: Vec<Vec<f32>> = texts.iter().map(|t| model.embed(t)).collect();
                    Box::new(move |s: &str| {
                        let q = model.embed(s);
                        vecs.iter()
                            .enumerate()
                            .map(|(i, v)| (i, cosine(&q, v)))
                            .collect()
                    })
                };
                let mut memo: HashMap<String, Vec<(usize, f32)>> = HashMap::new();
                for (oid, od) in outer_docs {
                    cancelled(ctx)?;
                    let mut best: HashMap<Uuid, f32> = HashMap::new();
                    for k in keys(od, &outer_paths) {
                        let s = text(&k[0]);
                        let scored = memo.entry(s.clone()).or_insert_with(|| score_pairs(&s));
                        for (i, sc) in scored.iter().filter(|(_, sc)| *sc >= min) {
                            for id in &holders[texts[*i]] {
                                let e = best.entry(*id).or_insert(f32::MIN);
                                *e = e.max(*sc);
                            }
                        }
                    }
                    if !best.is_empty() {
                        let mut v: Vec<Match> =
                            best.into_iter().map(|(i, s)| (i, Some(s))).collect();
                        v.sort_by(|a, b| {
                            b.1.unwrap_or(0.0)
                                .total_cmp(&a.1.unwrap_or(0.0))
                                .then(a.0.cmp(&b.0))
                        });
                        link.insert(*oid, v);
                    }
                }
                if using == JoinUsing::Fuzzy {
                    "fuzzy"
                } else {
                    "near"
                }
            }
        };
        out.plan.push(json!({
            "step": "join",
            "alias": j.alias,
            "collection": j.collection,
            "left": j.left,
            "on": if from_masks { "masks" } else { "explicit" },
            "mode": mode,
            "strategy": "hash_join",
            "index": if reused { "cached" } else if cached.is_some() { "built" } else { "statement" },
            "est_rows": inner.len(),
            "est_cost": inner.len() + outer_docs.len(),
            "ms": started.elapsed().as_secs_f64() * 1e3,
        }));
        parents.push(index_of(&outer_alias, &out.joins));
        out.joins.push((j.alias.clone(), j.collection.clone()));
        docs.insert(
            j.alias.clone(),
            (j.collection.clone(), inner.into_iter().collect()),
        );
        links.push(link);
    }
    // Per root: what each alias reaches; an inner join without a match drops its outer record,
    // and a root left without its required matches is dropped (FR-134).
    let n = spec.joins.len();
    let reach = |alive: &[HashSet<Uuid>], j: usize| -> HashSet<Uuid> {
        alive[parents[j]]
            .iter()
            .flat_map(|p| links[j].get(p).into_iter().flatten().map(|m| m.0))
            .collect()
    };
    hits.retain(|(root, _)| {
        let mut alive: Vec<HashSet<Uuid>> = vec![HashSet::from([*root])];
        for j in 0..n {
            let r = reach(&alive, j);
            alive.push(r);
        }
        for j in (0..n).rev() {
            if spec.joins[j].left {
                continue;
            }
            let kids = alive[j + 1].clone();
            alive[parents[j]].retain(|p| {
                links[j]
                    .get(p)
                    .is_some_and(|v| v.iter().any(|m| kids.contains(&m.0)))
            });
        }
        if alive[0].is_empty() {
            return false;
        }
        for j in 0..n {
            alive[j + 1] = reach(&alive, j);
        }
        let per: Vec<Vec<Match>> = (0..n)
            .map(|j| {
                let mut best: HashMap<Uuid, Option<f32>> = HashMap::new();
                for p in &alive[parents[j]] {
                    for m in links[j].get(p).into_iter().flatten() {
                        if alive[j + 1].contains(&m.0) {
                            let e = best.entry(m.0).or_insert(m.1);
                            if m.1 > *e {
                                *e = m.1;
                            }
                        }
                    }
                }
                let mut v: Vec<Match> = best.into_iter().collect();
                v.sort_by(|a, b| {
                    b.1.unwrap_or(0.0)
                        .total_cmp(&a.1.unwrap_or(0.0))
                        .then(a.0.cmp(&b.0))
                });
                v
            })
            .collect();
        out.rows.insert(*root, per);
        true
    });
    Ok(out)
}

/// The ON pairs the masks declare between this join and the root or an earlier join (FR-140):
/// exactly one relation, else `4QL-JOIN-ON-REQUIRED` or `4QL-JOIN-AMBIGUOUS`.
fn declared_on(
    s: &dyn JoinSchema,
    earlier: &[(String, String)],
    alias: &str,
    coll: &str,
) -> Result<Vec<JoinOn>, DbError> {
    let mut options: Vec<Vec<JoinOn>> = Vec::new();
    for (outer, outer_coll) in earlier {
        for pairs in s.references(outer_coll, coll) {
            let on: Option<Vec<JoinOn>> = pairs
                .iter()
                .map(|(o, i)| {
                    Some(JoinOn {
                        outer: outer.clone(),
                        outer_path: doc::DocPath::parse(o).ok()?,
                        inner_path: doc::DocPath::parse(i).ok()?,
                    })
                })
                .collect();
            options.extend(on);
        }
    }
    match options.len() {
        1 => Ok(options.remove(0)),
        0 => Err(DbError::new(
            "4QL-JOIN-ON-REQUIRED",
            &[("name", alias.to_owned())],
        )),
        _ => {
            let list: Vec<String> = options
                .iter()
                .map(|on| {
                    on.iter()
                        .map(|o| {
                            format!(
                                "{}.DOC.{} = {alias}.DOC.{}",
                                o.outer,
                                o.outer_path.as_string(),
                                o.inner_path.as_string()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" AND ")
                })
                .collect();
            Err(DbError::new(
                "4QL-JOIN-AMBIGUOUS",
                &[("name", alias.to_owned()), ("options", list.join("; "))],
            ))
        }
    }
}

/// Outer records a strict JOIN left without a match that a normalized one would have matched,
/// over at most [`MISS_SCAN`] joined records: (count, checked, total, example).
type Miss = (usize, usize, u64, (String, String));

fn strict_miss(
    ctx: &Ctx<'_>,
    kv: &dyn Kv,
    coll: &str,
    missed: &[&Map<String, Value>],
    outer_paths: &[&doc::DocPath],
    inner_paths: &[&doc::DocPath],
) -> Result<Option<Miss>, DbError> {
    if missed.is_empty() {
        return Ok(None);
    }
    let ids = records::record_ids_limit(kv, coll, MISS_SCAN)?;
    let mut sample = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(d) = records::load_doc(kv, coll, id)? {
            sample.push((id, d));
        }
    }
    let ix = build_index(ctx, Keys::Normalized, coll, &sample, inner_paths)?;
    let (mut count, mut example) = (0, None);
    for d in missed {
        cancelled(ctx)?;
        let hit = keys(d, outer_paths).into_iter().find_map(|k| ix.get(&k));
        if let Some((_, raws)) = hit {
            count += 1;
            if example.is_none() {
                let other = raws.iter().next().cloned().unwrap_or_default();
                example = Some((raw(d, outer_paths).join(", "), other.join(", ")));
            }
        }
    }
    let total = records::collection(kv, coll)?
        .get("records")
        .and_then(Value::as_u64)
        .unwrap_or(sample.len() as u64);
    Ok(example.map(|e| (count, sample.len(), total, e)))
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

impl Joined {
    /// Every record any alias matched for `root`, with its collection.
    pub(crate) fn matched(&self, root: Uuid) -> Vec<(String, Uuid)> {
        let Some(per) = self.rows.get(&root) else {
            return Vec::new();
        };
        self.joins
            .iter()
            .zip(per)
            .flat_map(|((_, coll), m)| m.iter().map(move |(id, _)| (coll.clone(), *id)))
            .collect()
    }

    /// Aliases shown as columns: every one without RETURN, else those RETURN names.
    pub(crate) fn columns(&self, ret: &[Projection]) -> Vec<String> {
        self.joins
            .iter()
            .filter(|(a, _)| {
                ret.is_empty()
                    || ret
                        .iter()
                        .any(|p| matches!(p, Projection::Joined(x, _) if x == a))
            })
            .map(|(a, _)| a.clone())
            .collect()
    }

    /// Adds the records each alias matched to the row of `root`.
    pub(crate) fn extend_row(
        &self,
        kv: &dyn Kv,
        root: Uuid,
        row: &mut Map<String, Value>,
        ret: &[Projection],
        verbosity: Verbosity,
    ) -> Result<(), DbError> {
        let Some(per) = self.rows.get(&root) else {
            return Ok(());
        };
        let shown = self.columns(ret);
        for ((alias, coll), matches) in self.joins.iter().zip(per) {
            if !shown.contains(alias) {
                continue;
            }
            let projs: Vec<Projection> = ret
                .iter()
                .filter_map(|p| match p {
                    Projection::Joined(a, inner) if a == alias => Some((**inner).clone()),
                    _ => None,
                })
                .collect();
            let mut list = Vec::with_capacity(matches.len());
            for (id, score) in matches {
                if let Some(d) = records::load_doc(kv, coll, *id)? {
                    let r = records::row(kv, *id, &d, &projs, *score, verbosity, coll)?;
                    list.push(Value::Object(r));
                }
            }
            row.insert(alias.clone(), Value::Array(list));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // @id TEST-UNIT-join-norm @fr FR-136 @type UNIT
    #[test]
    fn normalization_ignores_case_accents_spacing_and_number_text_but_not_leading_zeros() {
        let n = |v: Value| norm(&v);
        assert_eq!(n(json!("São  Paulo ")), n(json!("sao paulo")));
        assert_eq!(n(json!("10")), n(json!(10)));
        assert_eq!(n(json!(10.0)), n(json!(10)));
        assert_ne!(n(json!("007")), n(json!(7)));
        assert_ne!(n(json!("1.0")), n(json!(1)));
        assert_ne!(n(json!("true")), n(json!(true)));
        assert_eq!(n(json!(null)), None);
        assert_eq!(n(json!("   ")), None);
        assert_eq!(n(json!({"a": 1})), None);
    }

    // @id TEST-UNIT-join-keys @fr FR-136 @type UNIT
    #[test]
    fn keys_expand_arrays_and_skip_missing_values() {
        let d = json!({"tags": ["A", "b", null], "n": 1})
            .as_object()
            .cloned()
            .unwrap();
        let (t, n, x) = (
            doc::DocPath::parse("tags").unwrap(),
            doc::DocPath::parse("n").unwrap(),
            doc::DocPath::parse("x").unwrap(),
        );
        assert_eq!(
            keys(&d, &[&t]),
            vec![vec!["s:a".to_owned()], vec!["s:b".to_owned()]]
        );
        assert_eq!(keys(&d, &[&t, &n]).len(), 2);
        assert!(keys(&d, &[&x]).is_empty(), "absent never matches");
    }
}
