// SPDX-License-Identifier: AGPL-3.0-only
//! Discovery (ADR-0040, ADR-0043, FR-107..FR-110): what the data says about itself, from
//! statistics alone. One pass over a collection counts values per field; rules come from the
//! lower bound of a 95% Wilson interval, so a small sample never activates anything, and a rule
//! that is active leaves only when its upper bound falls below a lower threshold (hysteresis).
//! Nothing here writes a record, a leaf of the evidence log or the user's graph.

use super::graph::{self, KvGraph};
use super::kv::{self, DV_RULES, Kv, META};
use super::records::{collection, label_of, load_doc, record_ids};
use super::{Ctx, DbError, Engine, Outcome};
use crate::cypher::{Dir, GraphSource, Uuid};
use crate::i18n::{Lang, t};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Version of the methods below; part of every insight.
pub(crate) const METHOD_VERSION: u64 = 1;
/// Records a collection needs before any rule can become active.
const MIN_RECORDS: u64 = 30;
/// Records one pass reads.
const MAX_SCAN: usize = 50_000;
/// Distinct values counted per field; past it the field counts as high-cardinality.
const MAX_DISTINCT: usize = 1024;
/// Activation and retirement thresholds on the repeat rate (ADR-0043, calibrated at gate G-D2).
const THETA_ON: f64 = 0.30;
const THETA_OFF: f64 = 0.20;
/// Share of the records one value may reach before it stops being an entity (a hub).
const HUB_CAP: f64 = 0.20;
const MAX_ENTITY_CHARS: usize = 64;
const MAX_ENTITY_WORDS: usize = 5;
/// Items of one record that enter the co-occurrence count, and pairs kept.
const MAX_ITEMS: usize = 12;
const MAX_PAIRS: usize = 20_000;

/// The kinds a report may hold, in the order they are listed.
pub(crate) const KINDS: [&str; 19] = [
    "entity",
    "identifier",
    "property",
    "date",
    "reference",
    "text",
    "dependency",
    "cooccurrence",
    "anomaly",
    "burst",
    "community",
    "hotspot",
    "link",
    "bridge",
    "topic",
    "affinity",
    "duplicate",
    "duplicate_text",
    "duplicate_page",
];

fn wilson(k: f64, n: f64) -> (f64, f64) {
    if n <= 0.0 {
        return (0.0, 1.0);
    }
    let z = 1.96_f64;
    let p = k / n;
    let d = 1.0 + z * z / n;
    let c = p + z * z / (2.0 * n);
    let m = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt();
    (((c - m) / d).max(0.0), ((c + m) / d).min(1.0))
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

#[derive(Default)]
struct PathStat {
    present: u64,
    values: u64,
    short: u64,
    long: u64,
    datelike: u64,
    uuidlike: u64,
    flagged: u64,
    lists: u64,
    capped: bool,
    distinct: HashMap<String, u64>,
}

struct Profile {
    n: u64,
    paths: BTreeMap<String, PathStat>,
    /// Per record, the short values of each field (the input of dependencies and co-occurrence).
    items: Vec<BTreeMap<String, Vec<String>>>,
    sampled: bool,
}

fn key_of(s: &str) -> String {
    crate::embed::fold(s.trim().trim_matches(|c: char| c.is_ascii_punctuation()))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_text(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.chars().count() <= MAX_ENTITY_CHARS
        && t.split_whitespace().count() <= MAX_ENTITY_WORDS
        && t.chars().any(char::is_alphabetic)
}

fn date_like(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// One pass over `coll`: exact counts per field, with credentials left out before anything is
/// stored (ADR-0042).
fn profile(kv: &dyn Kv, coll: &str) -> Result<Profile, DbError> {
    let secret = super::derive_admin::quarantined(kv, coll)?;
    let ids = record_ids(kv, coll)?;
    let mut p = Profile {
        n: 0,
        paths: BTreeMap::new(),
        items: Vec::new(),
        sampled: ids.len() > MAX_SCAN,
    };
    for id in ids.into_iter().take(MAX_SCAN) {
        let Some(d) = load_doc(kv, coll, id)? else {
            continue;
        };
        p.n += 1;
        let mut mine: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, v) in d.iter().filter(|(k, _)| !k.starts_with('_')) {
            if crate::secrets::path_is_secret(k) || secret.contains(k) {
                continue;
            }
            let (values, is_list): (Vec<&str>, bool) = match v {
                Value::String(s) => (vec![s.as_str()], false),
                Value::Array(a)
                    if (1..=20).contains(&a.len()) && a.iter().all(Value::is_string) =>
                {
                    (a.iter().filter_map(Value::as_str).collect(), true)
                }
                _ => continue,
            };
            let st = p.paths.entry(k.clone()).or_default();
            st.present += 1;
            st.lists += u64::from(is_list);
            for s in values {
                st.values += 1;
                if crate::secrets::value_signal(s).is_some() {
                    st.flagged += 1;
                    continue;
                }
                if date_like(s) {
                    st.datelike += 1;
                } else if Uuid::parse_str(s).is_ok() {
                    st.uuidlike += 1;
                } else if short_text(s) {
                    st.short += 1;
                    let key = key_of(s);
                    if key.is_empty() {
                        continue;
                    }
                    if st.distinct.len() < MAX_DISTINCT || st.distinct.contains_key(&key) {
                        *st.distinct.entry(key.clone()).or_insert(0) += 1;
                    } else {
                        st.capped = true;
                    }
                    mine.entry(k.clone()).or_default().push(key);
                } else {
                    st.long += 1;
                }
            }
        }
        p.items.push(mine);
    }
    Ok(p)
}

/// One field's verdict.
struct Verdict {
    kind: &'static str,
    state: &'static str,
    score: f64,
    support: u64,
}

fn classify(st: &PathStat, n: u64, prev_active: bool) -> Option<Verdict> {
    if st.values == 0 || st.flagged * 5 > st.values {
        return None;
    }
    let values = st.values as f64;
    let share = |k: u64| k as f64 / values;
    if share(st.datelike) >= 0.95 {
        return Some(Verdict {
            kind: "date",
            state: "active",
            score: share(st.datelike),
            support: st.datelike,
        });
    }
    if share(st.uuidlike) >= 0.9 {
        return Some(Verdict {
            kind: "reference",
            state: "active",
            score: share(st.uuidlike),
            support: st.uuidlike,
        });
    }
    if share(st.long) >= 0.5 {
        return Some(Verdict {
            kind: "text",
            state: "active",
            score: share(st.long),
            support: st.long,
        });
    }
    if share(st.short) < 0.8 || st.short == 0 {
        return None;
    }
    let distinct = st.distinct.len() as f64;
    if (st.capped || distinct / st.short as f64 >= 0.95) && st.short >= MIN_RECORDS {
        return Some(Verdict {
            kind: "identifier",
            state: "active",
            score: 1.0,
            support: st.short,
        });
    }
    let repeated: u64 = st.distinct.values().filter(|c| **c >= 2).sum();
    let reuse = repeated as f64 / st.short as f64;
    let top = st.distinct.values().copied().max().unwrap_or(0) as f64 / n.max(1) as f64;
    let (lo, up) = wilson(repeated as f64, st.short as f64);
    if distinct < 2.0 {
        return None;
    }
    if top > HUB_CAP && distinct <= 8.0 {
        return Some(Verdict {
            kind: "property",
            state: "active",
            score: round3(top),
            support: st.short,
        });
    }
    let hub = top > HUB_CAP * 1.5 || (!prev_active && top > HUB_CAP);
    let active = n >= MIN_RECORDS && !hub && (lo >= THETA_ON || (prev_active && up >= THETA_OFF));
    if !active && reuse < THETA_ON {
        return None;
    }
    Some(Verdict {
        kind: "entity",
        state: if active { "active" } else { "candidate" },
        score: round3(reuse),
        support: st.short,
    })
}

fn rule_key(coll: &str, path: &str) -> Vec<u8> {
    kv::key(&[coll.as_bytes(), path.as_bytes()])
}

fn prev_rules(kv: &dyn Kv, coll: &str) -> Result<HashMap<String, (String, String)>, DbError> {
    let mut out = HashMap::new();
    for (k, v) in kv.scan(DV_RULES, &kv::key(&[coll.as_bytes()]))? {
        let parts = kv::split(&k);
        let (Some(path), Ok(v)) = (parts.get(1), serde_json::from_slice::<Value>(&v)) else {
            continue;
        };
        out.insert(
            String::from_utf8_lossy(path).into_owned(),
            (
                v["kind"].as_str().unwrap_or_default().to_owned(),
                v["state"].as_str().unwrap_or_default().to_owned(),
            ),
        );
    }
    Ok(out)
}

/// A rule or an insight.
#[derive(Debug, Clone)]
pub(crate) struct Insight {
    pub kind: &'static str,
    pub subject: String,
    pub score: f64,
    pub support: u64,
    pub state: Option<&'static str>,
    pub method: &'static str,
}

type Singles<'a> = HashMap<&'a str, u64>;
type PairCounts<'a> = HashMap<(&'a str, &'a str), u64>;
/// Per related record: score, what it shares, its collection.
type Scored = HashMap<Uuid, (f64, Vec<String>, String)>;

/// Everything one pass learns, plus the rules to store.
pub(crate) struct Report {
    pub insights: Vec<Insight>,
    pub n: u64,
    pub small: bool,
    pub sampled: bool,
    rules: Vec<(String, &'static str, &'static str, Value)>,
}

pub(crate) fn evaluate(kv: &dyn Kv, coll: &str) -> Result<Report, DbError> {
    let p = profile(kv, coll)?;
    let prev = prev_rules(kv, coll)?;
    let mut insights = Vec::new();
    let mut rules = Vec::new();
    let mut scalar_cat: Vec<&str> = Vec::new();
    for (path, st) in &p.paths {
        let was = prev
            .get(path)
            .is_some_and(|(k, s)| k == "entity" && s == "active");
        let Some(v) = classify(st, p.n, was) else {
            continue;
        };
        // Below the minimum sample nothing is active, whatever its kind (ADR-0040).
        let state = if p.n < MIN_RECORDS {
            "candidate"
        } else {
            v.state
        };
        if matches!(v.kind, "entity" | "property") && st.lists == 0 && st.distinct.len() <= 64 {
            scalar_cat.push(path);
        }
        insights.push(Insight {
            kind: v.kind,
            subject: path.clone(),
            score: round3(v.score),
            support: v.support,
            state: Some(state),
            method: "profile-v1",
        });
        rules.push((
            path.clone(),
            v.kind,
            state,
            json!({"n": p.n, "present": st.present, "values": st.values, "distinct": st.distinct.len(), "capped": st.capped, "score": round3(v.score)}),
        ));
    }
    insights.extend(dependencies(&p, &scalar_cat));
    insights.extend(cooccurrence(&p, &insights));
    insights.extend(bursts(&p, &insights));
    insights.sort_by(|a, b| {
        let ka = KINDS.iter().position(|k| *k == a.kind);
        let kb = KINDS.iter().position(|k| *k == b.kind);
        ka.cmp(&kb)
            .then(b.score.total_cmp(&a.score))
            .then(a.subject.cmp(&b.subject))
    });
    Ok(Report {
        insights,
        n: p.n,
        small: p.n < MIN_RECORDS,
        sampled: p.sampled,
        rules,
    })
}

/// The same-size windows the records are split into by creation order; a value that appears far
/// more in the last one than its earlier average is a burst.
const BURST_WINDOWS: usize = 5;
const BURST_Z: f64 = 3.0;
const MIN_BURST_LAST: u64 = 3;
const MIN_BURST_TOTAL: u64 = 8;

/// Sudden spike of one value over the newest records (ADR-0043: EWMA z-score; the windows follow
/// the creation order, which is what an incremental worker sees).
fn bursts(p: &Profile, found: &[Insight]) -> Vec<Insight> {
    let eligible: HashSet<&str> = found
        .iter()
        .filter(|i| i.kind == "entity" && i.state == Some("active"))
        .map(|i| i.subject.as_str())
        .collect();
    if p.items.len() < BURST_WINDOWS * 6 {
        return Vec::new();
    }
    let window = |i: usize| i * BURST_WINDOWS / p.items.len();
    let mut counts: HashMap<&str, [u64; BURST_WINDOWS]> = HashMap::new();
    for (i, rec) in p.items.iter().enumerate() {
        for (k, vals) in rec {
            if !eligible.contains(k.as_str()) {
                continue;
            }
            for v in vals {
                let c = counts.entry(v.as_str()).or_default();
                c[window(i)] += 1;
            }
        }
    }
    let last = BURST_WINDOWS - 1;
    let mut out: Vec<Insight> = counts
        .iter()
        .filter(|(_, c)| c.iter().sum::<u64>() >= MIN_BURST_TOTAL && c[last] >= MIN_BURST_LAST)
        .filter_map(|(v, c)| {
            let early = &c[..last];
            let mean = early.iter().sum::<u64>() as f64 / early.len() as f64;
            let var = early
                .iter()
                .map(|x| (*x as f64 - mean).powi(2))
                .sum::<f64>()
                / early.len() as f64;
            let std = var.sqrt().max(1.0);
            let z = (c[last] as f64 - mean) / std;
            (z >= BURST_Z).then(|| Insight {
                kind: "burst",
                subject: (*v).to_owned(),
                score: round3(z / (z + 1.0)),
                support: c[last],
                state: None,
                method: "ewma-v1",
            })
        })
        .collect();
    out.sort_by(|x, y| {
        y.score
            .total_cmp(&x.score)
            .then(y.support.cmp(&x.support))
            .then(x.subject.cmp(&y.subject))
    });
    out.truncate(10);
    out
}

/// `A -> B`: in (almost) every record the value of A fixes the value of B.
fn dependencies(p: &Profile, cats: &[&str]) -> Vec<Insight> {
    let mut out = Vec::new();
    for a in cats {
        for b in cats.iter().filter(|b| *b != a) {
            let mut groups: HashMap<&str, HashMap<&str, u64>> = HashMap::new();
            let mut both = 0u64;
            for rec in &p.items {
                if let (Some([x]), Some([y])) = (
                    rec.get(*a).map(Vec::as_slice),
                    rec.get(*b).map(Vec::as_slice),
                ) {
                    *groups
                        .entry(x.as_str())
                        .or_default()
                        .entry(y.as_str())
                        .or_insert(0) += 1;
                    both += 1;
                }
            }
            let (da, db) = (
                groups.len() as u64,
                groups
                    .values()
                    .flat_map(HashMap::keys)
                    .collect::<HashSet<_>>()
                    .len() as u64,
            );
            if both < MIN_RECORDS || da < 2 || db < 2 || both / da < 3 {
                continue;
            }
            let fixed: u64 = groups
                .values()
                .map(|g| g.values().copied().max().unwrap_or(0))
                .sum();
            let conf = fixed as f64 / both as f64;
            if conf >= 0.99 {
                out.push(Insight {
                    kind: "dependency",
                    subject: format!("{a} -> {b}"),
                    score: round3(conf),
                    support: both,
                    state: None,
                    method: "fd-v1",
                });
            }
        }
    }
    out
}

/// Pairs of values that appear together far more often (cooccurrence) or far less (anomaly:
/// a rare combination) than chance, both from the normalized PMI of the same counts.
fn cooccurrence(p: &Profile, found: &[Insight]) -> Vec<Insight> {
    let eligible: HashSet<&str> = found
        .iter()
        .filter(|i| i.kind == "entity" && i.state == Some("active"))
        .map(|i| i.subject.as_str())
        .collect();
    let (mut single, mut pairs): (Singles<'_>, PairCounts<'_>) = (HashMap::new(), HashMap::new());
    for rec in &p.items {
        let mut items: Vec<&str> = rec
            .iter()
            .filter(|(k, _)| eligible.contains(k.as_str()))
            .flat_map(|(_, v)| v.iter().map(String::as_str))
            .collect();
        items.sort_unstable();
        items.dedup();
        items.truncate(MAX_ITEMS);
        for (i, a) in items.iter().enumerate() {
            *single.entry(a).or_insert(0) += 1;
            for b in &items[i + 1..] {
                if pairs.len() < MAX_PAIRS || pairs.contains_key(&(*a, *b)) {
                    *pairs.entry((a, b)).or_insert(0) += 1;
                }
            }
        }
    }
    let n = p.n as f64;
    let mut out: Vec<Insight> = Vec::new();
    let mut rare: Vec<Insight> = Vec::new();
    for ((a, b), c) in &pairs {
        let (pa, pb, pab) = (single[*a] as f64 / n, single[*b] as f64 / n, *c as f64 / n);
        let pmi = (pab / (pa * pb)).ln();
        let npmi = pmi / -pab.ln();
        if *c >= 5 && pmi >= 1.0 && npmi >= 0.5 {
            out.push(Insight {
                kind: "cooccurrence",
                subject: format!("{a} ~ {b}"),
                score: round3(npmi),
                support: *c,
                state: None,
                method: "pmi-v1",
            });
        } else if *c <= 2 && single[*a] >= 5 && single[*b] >= 5 && pmi <= -0.69 {
            rare.push(Insight {
                kind: "anomaly",
                subject: format!("{a} ~ {b}"),
                score: round3(npmi),
                support: *c,
                state: None,
                method: "pmi-v1",
            });
        }
    }
    out.sort_by(|x, y| {
        y.score
            .total_cmp(&x.score)
            .then(y.support.cmp(&x.support))
            .then(x.subject.cmp(&y.subject))
    });
    out.truncate(20);
    rare.sort_by(|x, y| {
        x.score
            .total_cmp(&y.score)
            .then(y.support.cmp(&x.support))
            .then(x.subject.cmp(&y.subject))
    });
    rare.truncate(20);
    out.extend(rare);
    out
}

/// A rule an admin pinned or dropped: statistics no longer change it.
pub(crate) fn held(rule: &Value) -> bool {
    rule["pinned"] == true || rule["dropped"] == true
}

/// Stores the state of every rule; a field that stopped qualifying is dropped.
pub(crate) fn store(
    tx: &redb::WriteTransaction,
    coll: &str,
    r: &Report,
    e: &Engine,
) -> Result<(), DbError> {
    let mut keep = HashSet::new();
    let fixed: HashSet<String> = tx
        .scan(DV_RULES, &kv::key(&[coll.as_bytes()]))?
        .into_iter()
        .filter(|(_, v)| serde_json::from_slice(v).is_ok_and(|v| held(&v)))
        .filter_map(|(k, _)| Some(String::from_utf8_lossy(kv::split(&k).get(1)?).into_owned()))
        .collect();
    keep.extend(fixed.iter().cloned());
    for (path, kind, state, evidence) in r.rules.iter().filter(|r| !fixed.contains(&r.0)) {
        keep.insert(path.clone());
        kv::json_put(
            tx,
            DV_RULES,
            &rule_key(coll, path),
            &json!({"kind": kind, "state": state, "method_version": METHOD_VERSION, "evidence": evidence, "as_of": e.now_rfc3339()}),
        )?;
    }
    for old in prev_rules(tx, coll)?.keys().filter(|p| !keep.contains(*p)) {
        kv::del(tx, DV_RULES, &rule_key(coll, old))?;
    }
    kv::json_put(tx, META, format!("discover:last:{coll}").as_bytes(), &r.n)
}

/// Paths a later record's generated graph may link as entities (auto mode only).
pub(crate) fn promoted_paths(kv: &dyn Kv, e: &Engine, coll: &str) -> HashSet<String> {
    if e.cfg.derive != super::DeriveMode::Auto {
        return HashSet::new();
    }
    prev_rules(kv, coll)
        .map(|m| {
            m.into_iter()
                .filter(|(_, (k, s))| k == "entity" && s == "active")
                .map(|(p, _)| p)
                .collect()
        })
        .unwrap_or_default()
}

/// Re-evaluates a collection when it has doubled since the last pass (auto mode; amortized O(1)
/// per write). Called by the queue step in the transaction that consumed the queue.
pub(crate) fn mature(tx: &redb::WriteTransaction, e: &Engine, coll: &str) -> Result<(), DbError> {
    if e.cfg.derive != super::DeriveMode::Auto {
        return Ok(());
    }
    let Ok(c) = collection(tx, coll) else {
        return Ok(());
    };
    let n = c.get("records").and_then(Value::as_u64).unwrap_or(0);
    let last =
        kv::json_get::<u64>(tx, META, format!("discover:last:{coll}").as_bytes())?.unwrap_or(0);
    if n < MIN_RECORDS || n < last.saturating_mul(2).max(MIN_RECORDS) {
        return Ok(());
    }
    let r = evaluate(tx, coll)?;
    store(tx, coll, &r, e)
}

fn explain(lang: Lang, i: &Insight) -> String {
    let pct = format!("{:.0}", i.score * 100.0);
    t(
        lang,
        &format!("insight.{}", i.kind),
        &[
            ("subject", i.subject.clone()),
            ("support", i.support.to_string()),
            ("pct", pct),
            ("state", i.state.unwrap_or("").to_owned()),
        ],
    )
}

/// Stable ID of an insight: what it says about which field, not how strongly.
fn insight_id(coll: &str, i: &Insight) -> String {
    let h = blake3::hash(format!("{coll}\0{}\0{}\0{}", i.kind, i.subject, i.method).as_bytes());
    h.to_hex()[..32].to_owned()
}

/// The language-free content of an insight, the thing a proof commits to.
fn content(coll: &str, i: &Insight, as_of: u64) -> Value {
    json!({
        "collection": coll, "kind": i.kind, "subject": i.subject, "score": i.score, "support": i.support,
        "method": i.method, "method_version": METHOD_VERSION, "as_of": as_of,
    })
}

/// One pass plus, when asked for, the shape of the ties and of the notes.
fn report(
    kv: &dyn Kv,
    coll: &str,
    kind: Option<&str>,
    e: Option<&Engine>,
) -> Result<Report, DbError> {
    let mut r = evaluate(kv, coll)?;
    if kind.is_none_or(|k| {
        matches!(
            k,
            "community" | "hotspot" | "link" | "bridge" | "topic" | "affinity"
        )
    }) {
        let mut ids = record_ids(kv, coll)?;
        ids.truncate(MAX_SCAN);
        let vi = e.map(|x| x.vector_index());
        r.insights
            .extend(super::discover_graph::insights(kv, coll, &ids, vi)?);
    }
    if kind.is_none_or(|k| k == "duplicate") {
        let mut ids = record_ids(kv, coll)?;
        ids.truncate(MAX_SCAN);
        r.insights.extend(super::duplicates::insights(kv, &ids)?);
    }
    if kind.is_none_or(|k| k == "duplicate_text") {
        let mut ids = record_ids(kv, coll)?;
        ids.truncate(MAX_SCAN);
        r.insights
            .extend(super::duplicates::text_insights(kv, coll, &ids)?);
    }
    if kind.is_none_or(|k| k == "duplicate_page") {
        let mut ids = record_ids(kv, coll)?;
        ids.truncate(MAX_SCAN);
        r.insights
            .extend(super::duplicates::page_insights(kv, coll, &ids)?);
    }
    Ok(r)
}

/// The insight with this ID, as `(method version, content)`.
pub(crate) fn insight(
    ctx: &Ctx<'_>,
    coll: &str,
    id: &str,
) -> Result<Option<(u64, Value)>, DbError> {
    if ctx.engine.cfg.derive == super::DeriveMode::Off {
        return Err(DbError::new("DRV-DISABLED", &[]));
    }
    let rtx = kv::read(&ctx.engine.db)?;
    collection(&rtx, coll)?;
    let r = report(&rtx, coll, None, Some(ctx.engine))?;
    Ok(r.insights
        .iter()
        .find(|i| insight_id(coll, i) == id)
        .map(|i| (METHOD_VERSION, content(coll, i, r.n))))
}

pub(crate) fn discover(
    ctx: &Ctx<'_>,
    lang: Lang,
    coll: Option<&str>,
    kind: Option<&str>,
    top: usize,
) -> Result<Outcome, DbError> {
    if let Some(k) = kind
        && !KINDS.contains(&k)
    {
        return Err(DbError::new(
            "4QL-VALUE",
            &[(
                "detail",
                format!("KIND {k}: use one of {}", KINDS.join(", ")),
            )],
        ));
    }
    if ctx.engine.cfg.derive == super::DeriveMode::Off {
        return Err(DbError::new("DRV-DISABLED", &[]));
    }
    let rtx = kv::read(&ctx.engine.db)?;
    let names: Vec<String> = match coll {
        Some(c) => {
            collection(&rtx, c)?;
            vec![c.to_owned()]
        }
        None => rtx
            .scan(super::kv::COLLECTIONS, &[])?
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .collect(),
    };
    let mut out = Outcome::new(ctx.verbosity);
    let mut rows = Vec::new();
    let mut small = Vec::new();
    for name in &names {
        let r = report(&rtx, name, kind, Some(ctx.engine))?;
        if r.small {
            small.push(format!("{name} ({})", r.n));
        }
        if r.sampled {
            out.warn(
                "DRV-SAMPLED",
                &[
                    ("collection", name.clone()),
                    ("limit", MAX_SCAN.to_string()),
                ],
            );
        }
        {
            let _g = ctx.engine.write_guard();
            let tx = ctx.engine.db.begin_write().map_err(kv::storage)?;
            store(&tx, name, &r, ctx.engine)?;
            ctx.engine.commit_deferred(tx)?;
        }
        for i in r
            .insights
            .iter()
            .filter(|i| kind.is_none_or(|k| k == i.kind))
        {
            rows.push(json!({
                "id": insight_id(name, i), "collection": name, "kind": i.kind, "subject": i.subject, "score": i.score, "support": i.support,
                "state": i.state, "method": i.method, "method_version": METHOD_VERSION, "as_of": r.n,
                "explanation": explain(lang, i),
            }));
        }
    }
    if !small.is_empty() {
        out.warn(
            "DRV-SAMPLE-SMALL",
            &[
                ("collections", small.join(", ")),
                ("min", MIN_RECORDS.to_string()),
            ],
        );
    }
    rows.truncate(top);
    let n = rows.len() as u64;
    super::admin::rows(
        &mut out,
        &[
            "id",
            "collection",
            "kind",
            "subject",
            "score",
            "support",
            "state",
            "method",
            "method_version",
            "as_of",
            "explanation",
        ],
        rows,
    );
    Ok(out
        .count("insights", n)
        .summary("summary.discover", &[("count", n.to_string())]))
}

fn node_name(n: &crate::cypher::NodeData) -> Option<String> {
    ["key", "name", "code", "host", "title"]
        .iter()
        .find_map(|p| n.props.get(*p).and_then(Value::as_str))
        .map(str::to_owned)
}

pub(crate) fn related(
    ctx: &Ctx<'_>,
    lang: Lang,
    coll: &str,
    id: Uuid,
    top: usize,
) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    collection(&kv, coll)?;
    let Some(anchor) =
        graph::anchor_of(&kv, id)?.filter(|_| load_doc(&kv, coll, id).ok().flatten().is_some())
    else {
        return Err(DbError::new("REC-NOT-FOUND", &[("id", id.to_string())]));
    };
    let g = KvGraph { kv: &kv };
    let total = kv.count(super::kv::RECORD_COLL)?.max(1) as f64;
    let anchor_rec = |a: u64| -> Option<(Uuid, String)> {
        let n = g.node(a)?;
        Some((
            crate::id::parse_id(n.props.get("_id")?.as_str()?)?,
            n.props.get("collection")?.as_str()?.to_owned(),
        ))
    };
    let mut scored: Scored = HashMap::new();
    let add = |scored: &mut Scored, other: u64, w: f64, via: String| {
        if other == anchor {
            return;
        }
        if let Some((rid, rc)) = anchor_rec(other) {
            let e = scored.entry(rid).or_insert((0.0, Vec::new(), rc));
            e.0 += w;
            e.1.push(via);
        }
    };
    for rid in g.rels_of(anchor, Dir::Out) {
        let Some(r) = g.rel(rid) else { continue };
        let Some(node) = g.node(r.to) else { continue };
        if node.labels.iter().any(|l| l == "Record") {
            add(&mut scored, r.to, 1.0, r.rel_type.to_string());
            continue;
        }
        if node
            .labels
            .iter()
            .any(|l| l == "Binary" || l == "MediaType")
        {
            continue;
        }
        let incoming = g.rels_of(r.to, Dir::In);
        if incoming.len() > 2000 {
            continue;
        }
        let w = (1.0 + total / incoming.len().max(1) as f64).ln();
        let via = format!(
            "{}:{}",
            node.labels.first().map_or("", String::as_str),
            node_name(&node).unwrap_or_default()
        );
        for inc in incoming {
            if let Some(ir) = g.rel(inc) {
                add(&mut scored, ir.from, w, via.clone());
            }
        }
    }
    for rid in g.rels_of(anchor, Dir::In) {
        if let Some(r) = g.rel(rid) {
            add(&mut scored, r.from, 1.0, r.rel_type.to_string());
        }
    }
    let mut ranked: Vec<_> = scored.into_iter().collect();
    ranked.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then(a.0.cmp(&b.0)));
    ranked.truncate(top);
    let mut rows = Vec::new();
    for (rid, (score, mut via, rc)) in ranked {
        via.sort();
        via.dedup();
        let label = load_doc(&kv, &rc, rid)?.as_ref().and_then(label_of);
        rows.push(json!({
            "id": rid.to_string(), "collection": rc, "label": label, "score": round3(score), "via": via,
            "explanation": t(lang, "related.shared", &[("via", via.join(", ")), ("score", format!("{score:.2}"))]),
        }));
    }
    let n = rows.len() as u64;
    let mut out = Outcome::new(ctx.verbosity);
    super::admin::rows(
        &mut out,
        &["id", "collection", "label", "score", "via", "explanation"],
        rows,
    );
    Ok(out
        .count("related", n)
        .summary("summary.related", &[("count", n.to_string())]))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A field of `values` short values of which exactly `repeated` belong to a value seen twice
    /// (no value dominates), and the rest are unique.
    fn stat(values: u64, repeated: u64) -> PathStat {
        let mut m = HashMap::new();
        for i in 0..repeated / 2 {
            m.insert(format!("r{i}"), 2);
        }
        for j in 0..values - repeated / 2 * 2 {
            m.insert(format!("s{j}"), 1);
        }
        PathStat {
            present: values,
            values,
            short: values,
            distinct: m,
            ..PathStat::default()
        }
    }

    /// One value on `top` of `values` records, the rest spread over `distinct - 1` others.
    fn skewed(values: u64, distinct: u64, top: u64) -> PathStat {
        let mut m = HashMap::new();
        m.insert("v0".to_owned(), top);
        for i in 1..distinct {
            m.insert(format!("v{i}"), (values - top) / (distinct - 1));
        }
        PathStat {
            present: values,
            values,
            short: values,
            distinct: m,
            ..PathStat::default()
        }
    }

    // @id TEST-UNIT-disc-020 @fr FR-108 @type UNIT
    #[test]
    fn the_wilson_bounds_bracket_the_rate_and_tighten_with_the_sample() {
        let (lo, up) = wilson(30.0, 100.0);
        assert!(lo < 0.30 && 0.30 < up);
        let (lo2, up2) = wilson(300.0, 1000.0);
        assert!(up2 - lo2 < up - lo, "more data, a narrower interval");
        assert_eq!(wilson(0.0, 0.0), (0.0, 1.0), "no data says nothing");
        let (l, u) = wilson(10.0, 10.0);
        assert!(l > 0.6 && u <= 1.0);
    }

    // @id TEST-UNIT-disc-021 @fr FR-108 @type UNIT
    #[test]
    fn the_same_repeat_rate_activates_only_with_enough_records() {
        // 40% of the values repeat in both; only the larger sample has a lower bound above 0.30
        // (the 40-record field is a candidate: it repeats, but not provably enough).
        let small = stat(40, 16);
        let big = stat(4000, 1600);
        let v = |s: &PathStat, n| classify(s, n, false).map(|v| (v.kind, v.state));
        assert_eq!(v(&big, 4000), Some(("entity", "active")));
        assert_ne!(v(&small, 40), Some(("entity", "active")));
        // And below the minimum number of records nothing is active at all.
        assert_ne!(v(&big, 10), Some(("entity", "active")));
    }

    // @id TEST-UNIT-disc-022 @fr FR-108 @type UNIT
    #[test]
    fn an_active_rule_survives_a_dip_that_a_new_rule_would_not() {
        // The repeat rate is 25%: above the retirement threshold, below the activation one.
        let s = stat(400, 100);
        let (new, kept) = (classify(&s, 400, false), classify(&s, 400, true));
        assert!(
            new.as_ref().is_none_or(|v| v.state != "active"),
            "not active from scratch"
        );
        assert_eq!(
            kept.map(|v| (v.kind, v.state)),
            Some(("entity", "active")),
            "kept once active"
        );
        // A collapse below the lower threshold retires it.
        let gone = stat(400, 10);
        // (it is an identifier now: nearly every value is unique).
        assert_eq!(
            classify(&gone, 400, true).map(|v| v.kind),
            Some("identifier")
        );
    }

    // @id TEST-UNIT-disc-023 @fr FR-108 @type UNIT
    #[test]
    fn a_dominant_value_makes_a_field_an_attribute_and_a_credential_field_nothing() {
        assert_eq!(
            classify(&skewed(300, 3, 150), 300, false).map(|v| v.kind),
            Some("property")
        );
        let mut s = stat(100, 40);
        s.flagged = 60;
        assert!(
            classify(&s, 100, false).is_none(),
            "a field full of credentials is never reported"
        );
        let long = PathStat {
            values: 50,
            long: 50,
            ..PathStat::default()
        };
        assert_eq!(classify(&long, 50, false).map(|v| v.kind), Some("text"));
    }
}
