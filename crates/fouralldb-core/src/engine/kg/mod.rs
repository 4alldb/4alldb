// SPDX-License-Identifier: AGPL-3.0-only
//! Generated knowledge graph of the note (ADR-0050, FR-133..FR-140): deterministic mentions,
//! hyponymy, co-occurrence, alias resolution and validation, without any LLM or embedding.

pub(crate) mod bootstrap;
pub(crate) mod cooccur;
pub(crate) mod extract;
pub(crate) mod hearst;
pub(crate) mod ontology;
pub(crate) mod resolve;
pub(crate) mod validate;

use super::kv::{self, DV_META, Kv};
use super::lexical;
use super::{DbError, Engine};
use extract::{ExtractOpts, MentionItem};
use hearst::IsAEdge;
#[cfg(test)]
use ontology::Violation;
use ontology::{MAX_ALIAS, MAX_IS_A, MAX_RELATED, VEdge, VGraph, VNode, validate_graph};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// One learned gazetteer entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GazEntry {
    /// Surface form of the first record that learned the key.
    pub surface: String,
    /// `term`, `phrase` or `acronym`.
    pub kind: String,
}

/// One learned bootstrapping connector pattern.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct BootPattern {
    /// Eight hex chars of BLAKE3 over direction and tokens.
    pub id: String,
    /// `hypo_first` or `hyper_first`.
    pub direction: String,
    /// Literal folded tokens or `*` (one content token), length 1..=4.
    pub between: Vec<String>,
    /// Distinct seed pairs supporting the pattern.
    pub support: u64,
    /// Estimated precision.
    pub precision: f64,
}

/// Learned state of the note graph of one collection (cached in `DV_META` under `kg:{coll}\0*`).
#[derive(Debug, Clone, Default)]
pub(crate) struct KgState {
    /// Learned gazetteer keys.
    pub gazetteer: BTreeMap<String, GazEntry>,
    /// Learned bootstrapping patterns.
    pub patterns: Vec<BootPattern>,
    /// PPMI co-occurrence pairs `(a < b) -> (pmi, support)`.
    pub cooc: BTreeMap<(String, String), (f64, u64)>,
    /// Alias → canonical mapping.
    pub aliases: BTreeMap<String, AliasEntry>,
    /// Review queue of ambiguous pairs.
    pub review: Vec<ReviewPair>,
}

/// One learned alias.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AliasEntry {
    /// Canonical concept key.
    pub canonical: String,
    /// Fellegi–Sunter score (3 decimals).
    pub score: f64,
}

/// Method/version of the graph validation and learning passes.
pub(crate) const KG_METHOD_VERSION: u64 = ontology::KG_METHOD_VERSION;

/// Normalizes pair order for co-occurrence lookup (`a < b`).
pub(crate) fn normalize_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_owned(), b.to_owned())
    } else {
        (b.to_owned(), a.to_owned())
    }
}

/// One note of the worker corpus: tokens, extracted mentions and native IS_A edges.
pub(crate) struct CorpusNote {
    /// Token stream (with spans and sentences).
    pub tokens: Vec<crate::engine::lexical::Token>,
    /// Mentions extracted without learned patterns.
    pub mentions: Vec<MentionItem>,
    /// Native IS_A edges with their noun phrase spans.
    pub is_a: Vec<IsAEdge>,
    /// Original note text.
    pub text: String,
}

/// One ambiguous pair kept for review.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReviewPair {
    /// First key.
    pub a: String,
    /// Second key.
    pub b: String,
    /// Fellegi–Sunter score (3 decimals).
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub(crate) struct CoocFile {
    /// Cache schema version.
    #[serde(default)]
    pub version: u64,
    /// Sentences with at least one mention.
    #[serde(default)]
    pub sentences: u64,
    /// `[a, b, pmi, support]` ordered deterministically.
    #[serde(default)]
    pub pairs: Vec<(String, String, f64, u64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub(crate) struct PatternsFile {
    /// Cache schema version.
    #[serde(default)]
    pub version: u64,
    /// Rounds run by the last bootstrapping pass.
    #[serde(default)]
    pub rounds: u64,
    /// Learned patterns ordered by id.
    #[serde(default)]
    pub patterns: Vec<BootPattern>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub(crate) struct AliasesFile {
    /// Cache schema version.
    #[serde(default)]
    pub version: u64,
    /// `[alias, canonical, score]` ordered by alias.
    #[serde(default)]
    pub aliases: Vec<(String, String, f64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub(crate) struct ReviewFile {
    /// Cache schema version.
    #[serde(default)]
    pub version: u64,
    /// `[a, b, score]` ordered by score desc, a, b.
    #[serde(default)]
    pub pairs: Vec<(String, String, f64)>,
}

fn cache_key(coll: &str, name: &str) -> Vec<u8> {
    format!("kg:{coll}\0{name}").into_bytes()
}

/// Loads the learned state of a collection once (one `DV_META` scan per statement/worker pass).
pub(crate) fn load_state(kv: &dyn Kv, coll: &str) -> Result<KgState, DbError> {
    let mut st = KgState::default();
    if let Some(g) =
        kv::json_get::<BTreeMap<String, GazEntry>>(kv, DV_META, &cache_key(coll, "gaz"))?
    {
        st.gazetteer = g;
    }
    if let Some(p) = kv::json_get::<PatternsFile>(kv, DV_META, &cache_key(coll, "patterns"))? {
        st.patterns = p.patterns;
    }
    if let Some(c) = kv::json_get::<CoocFile>(kv, DV_META, &cache_key(coll, "cooc"))? {
        for (a, b, pmi, support) in c.pairs {
            let (a, b) = if a <= b { (a, b) } else { (b, a) };
            st.cooc.insert((a, b), (pmi, support));
        }
    }
    if let Some(a) = kv::json_get::<AliasesFile>(kv, DV_META, &cache_key(coll, "aliases"))? {
        for (alias, canonical, score) in a.aliases {
            st.aliases.insert(alias, AliasEntry { canonical, score });
        }
    }
    if let Some(r) = kv::json_get::<ReviewFile>(kv, DV_META, &cache_key(coll, "review"))? {
        st.review = r
            .pairs
            .into_iter()
            .map(|(a, b, score)| ReviewPair { a, b, score })
            .collect();
    }
    Ok(st)
}

/// Persisted count of records at the last maturation.
pub(crate) fn last_matured(kv: &dyn Kv, coll: &str) -> Result<u64, DbError> {
    Ok(kv::json_get::<u64>(kv, DV_META, &cache_key(coll, "last"))?.unwrap_or(0))
}

/// Forgets the whole kg cache of a collection (`DERIVE REBUILD` and `DROP COLLECTION`).
pub(crate) fn forget(tx: &redb::WriteTransaction, coll: &str) -> Result<u64, DbError> {
    let prefix = format!("kg:{coll}\0").into_bytes();
    kv::del_prefix(tx, DV_META, &prefix)
}

/// One planned mention.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KgMention {
    /// Folded key.
    pub key: String,
    /// Most frequent surface.
    pub surface: String,
    /// `term`, `phrase` or `acronym`.
    pub kind: &'static str,
    /// Occurrences.
    pub count: u32,
    /// First token index.
    pub first: u32,
    /// Sentences where it appears.
    pub sentences: Vec<u32>,
}

/// One planned IS_A edge.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KgIsA {
    /// Hyponym key.
    pub hypo: String,
    /// Hypernym key.
    pub hyper: String,
    /// Pattern id.
    pub pattern: String,
    /// Confidence.
    pub confidence: f64,
}

/// One planned RELATED_TO edge.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KgRelated {
    /// First key (`a < b`).
    pub a: String,
    /// Second key.
    pub b: String,
    /// PPMI.
    pub pmi: f64,
    /// Co-occurrence support.
    pub support: u64,
}

/// One planned ALIAS_OF edge.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KgAlias {
    /// Alias key.
    pub alias: String,
    /// Canonical key.
    pub canonical: String,
    /// Fellegi–Sunter score.
    pub score: f64,
    /// Alias surface.
    pub alias_surface: String,
    /// Alias kind.
    pub alias_kind: &'static str,
    /// Canonical surface.
    pub canonical_surface: String,
    /// Canonical kind.
    pub canonical_kind: &'static str,
}

/// Plan of the note part of the generated graph (before autograph items).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct KgPlan {
    /// Mentions ordered `(count desc, first asc, key asc)`.
    pub mentions: Vec<KgMention>,
    /// IS_A edges ordered `(confidence desc, hypo, hyper, pattern)`.
    pub is_a: Vec<KgIsA>,
    /// RELATED_TO edges ordered `(pmi desc, support desc, a, b)`.
    pub related: Vec<KgRelated>,
    /// ALIAS_OF edges ordered `(score desc, alias)`.
    pub aliases: Vec<KgAlias>,
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn concept_id(key: &str) -> String {
    format!("c:{key}")
}

/// Builds the view used to validate a planned note graph.
pub(crate) fn plan_view(plan: &KgPlan) -> VGraph {
    let mut nodes = vec![VNode {
        id: "self".into(),
        labels: vec!["Record".into()],
        props: Map::new(),
    }];
    let mut seen = BTreeSet::new();
    for m in &plan.mentions {
        seen.insert(m.key.clone());
        let mut props = Map::new();
        props.insert("key".into(), json!(m.key));
        props.insert("surface".into(), json!(m.surface));
        props.insert("kind".into(), json!(m.kind));
        nodes.push(VNode {
            id: concept_id(&m.key),
            labels: vec!["Concept".into()],
            props,
        });
    }
    for a in &plan.aliases {
        for (key, surface, kind) in [
            (&a.alias, &a.alias_surface, a.alias_kind),
            (&a.canonical, &a.canonical_surface, a.canonical_kind),
        ] {
            if seen.insert(key.clone()) {
                let mut props = Map::new();
                props.insert("key".into(), json!(key));
                props.insert("surface".into(), json!(surface));
                props.insert("kind".into(), json!(kind));
                nodes.push(VNode {
                    id: concept_id(key),
                    labels: vec!["Concept".into()],
                    props,
                });
            }
        }
    }
    let mut edges = Vec::new();
    for m in &plan.mentions {
        let mut props = Map::new();
        props.insert("count".into(), json!(m.count));
        props.insert("first".into(), json!(m.first));
        edges.push(VEdge {
            rel: "MENTIONS".into(),
            from: "self".into(),
            to: concept_id(&m.key),
            props,
        });
    }
    for e in &plan.is_a {
        let mut props = Map::new();
        props.insert("pattern".into(), json!(e.pattern));
        props.insert("confidence".into(), json!(e.confidence));
        edges.push(VEdge {
            rel: "IS_A".into(),
            from: concept_id(&e.hypo),
            to: concept_id(&e.hyper),
            props,
        });
    }
    for e in &plan.related {
        let mut props = Map::new();
        props.insert("pmi".into(), json!(e.pmi));
        props.insert("support".into(), json!(e.support));
        props.insert("window".into(), json!("sentence"));
        edges.push(VEdge {
            rel: "RELATED_TO".into(),
            from: concept_id(&e.a),
            to: concept_id(&e.b),
            props,
        });
    }
    for e in &plan.aliases {
        let mut props = Map::new();
        props.insert("method".into(), json!("fs-v1"));
        props.insert("score".into(), json!(e.score));
        edges.push(VEdge {
            rel: "ALIAS_OF".into(),
            from: concept_id(&e.alias),
            to: concept_id(&e.canonical),
            props,
        });
    }
    VGraph { nodes, edges }
}

/// Validates a planned note graph against the ontology catalog.
#[cfg(test)]
pub(crate) fn validate_planned(plan: &KgPlan) -> Result<(), Vec<Violation>> {
    let v = validate_graph(&plan_view(plan));
    if v.is_empty() { Ok(()) } else { Err(v) }
}

/// Fail-closed filter: removes items cited by ontology violations and revalidates; a plan that
/// still cannot be validated is dropped entirely (nothing invalid is ever written).
fn sanitize(mut plan: KgPlan) -> KgPlan {
    for _ in 0..8 {
        let vs = validate_graph(&plan_view(&plan));
        if vs.is_empty() {
            return plan;
        }
        let mut changed = false;
        for v in &vs {
            if v.predicate == "IS_A" {
                if let Some(key) = v.subject.strip_prefix("c:") {
                    let before = plan.is_a.len();
                    plan.is_a.retain(|e| e.hypo != key);
                    changed |= before != plan.is_a.len();
                }
            } else if v.predicate == "RELATED_TO" {
                if let Some(key) = v.subject.strip_prefix("c:") {
                    let before = plan.related.len();
                    plan.related.retain(|e| e.a != key);
                    changed |= before != plan.related.len();
                }
            } else if v.predicate == "ALIAS_OF" {
                if let Some(key) = v.subject.strip_prefix("c:") {
                    let before = plan.aliases.len();
                    plan.aliases.retain(|e| e.alias != key);
                    changed |= before != plan.aliases.len();
                }
            } else if v.predicate.is_empty()
                && let Some(key) = v.subject.strip_prefix("c:")
            {
                let before = plan.mentions.len() + plan.aliases.len();
                plan.mentions.retain(|m| m.key != key);
                plan.aliases
                    .retain(|a| a.alias != key && a.canonical != key);
                plan.is_a.retain(|e| e.hypo != key && e.hyper != key);
                plan.related.retain(|e| e.a != key && e.b != key);
                changed |= before != plan.mentions.len() + plan.aliases.len();
            }
        }
        if !changed {
            return KgPlan::default();
        }
    }
    KgPlan::default()
}

/// Builds and validates the note graph plan for one record. `suppressed` holds keys already
/// declared by the user's graph (Complement mode).
pub(crate) fn plan(
    doc: &Map<String, Value>,
    note: &str,
    state: &KgState,
    promoted: &HashSet<String>,
    secret: &HashSet<String>,
    suppressed: &HashSet<String>,
) -> KgPlan {
    let tokens = lexical::tokenize(note);
    if tokens.is_empty() {
        return KgPlan::default();
    }
    let opts = ExtractOpts {
        doc: Some(doc),
        promoted,
        secret,
        native_hearst: true,
    };
    let ex = extract::extract(note, &tokens, state, &opts);
    let canonical_of = |key: &str| -> String {
        state
            .aliases
            .get(key)
            .map(|a| a.canonical.clone())
            .unwrap_or_else(|| key.to_owned())
    };
    struct Group {
        count: u32,
        first: u32,
        sentences: BTreeSet<u32>,
        canonical_surfaces: BTreeMap<String, (u32, u32)>,
        all_surfaces: BTreeMap<String, (u32, u32)>,
        aliases: BTreeMap<String, (String, u32)>, // alias key -> (surface, first)
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for m in &ex.mentions {
        let canonical = canonical_of(&m.key);
        if suppressed.contains(&m.key)
            || suppressed.contains(&canonical)
            || m.key == canonical && suppressed.contains(&m.key)
        {
            continue;
        }
        let g = groups.entry(canonical.clone()).or_insert_with(|| Group {
            count: 0,
            first: m.first,
            sentences: BTreeSet::new(),
            canonical_surfaces: BTreeMap::new(),
            all_surfaces: BTreeMap::new(),
            aliases: BTreeMap::new(),
        });
        g.count += m.count;
        g.first = g.first.min(m.first);
        for s in &m.sentences {
            g.sentences.insert(*s);
        }
        let all = g
            .all_surfaces
            .entry(m.surface.clone())
            .or_insert((0, m.first));
        all.0 += m.count;
        all.1 = all.1.min(m.first);
        if m.key == canonical {
            let cs = g
                .canonical_surfaces
                .entry(m.surface.clone())
                .or_insert((0, m.first));
            cs.0 += m.count;
            cs.1 = cs.1.min(m.first);
        } else {
            g.aliases
                .entry(m.key.clone())
                .or_insert((m.surface.clone(), m.first));
        }
    }
    let pick = |m: &BTreeMap<String, (u32, u32)>| -> Option<String> {
        m.iter()
            .max_by(|(sa, (ca, fa)), (sb, (cb, fb))| ca.cmp(cb).then(fb.cmp(fa)).then(sb.cmp(sa)))
            .map(|(s, _)| s.clone())
    };
    let mut gs: Vec<(String, Group)> = groups.into_iter().collect();
    gs.sort_by(|(ka, a), (kb, b)| {
        b.count
            .cmp(&a.count)
            .then(a.first.cmp(&b.first))
            .then(ka.cmp(kb))
    });
    gs.truncate(extract::MAX_CONCEPTS);
    let mut mentions = Vec::new();
    let mut surfaces: BTreeMap<String, (String, &'static str, Vec<u32>)> = BTreeMap::new();
    for (key, g) in &gs {
        let surface = pick(&g.canonical_surfaces)
            .or_else(|| pick(&g.all_surfaces))
            .unwrap_or_else(|| key.clone());
        let kind = extract::kind_of(&surface);
        mentions.push(KgMention {
            key: key.clone(),
            surface: surface.clone(),
            kind,
            count: g.count,
            first: g.first,
            sentences: g.sentences.iter().copied().collect(),
        });
        surfaces.insert(
            key.clone(),
            (surface, kind, g.sentences.iter().copied().collect()),
        );
    }
    // ALIAS_OF edges: aliases that appear in this note and whose canonical survived the cap.
    let mut aliases = Vec::new();
    for (key, g) in &gs {
        let Some((canon_surface, canon_kind, _)) = surfaces.get(key) else {
            continue;
        };
        for (alias, (surface, _first)) in &g.aliases {
            if suppressed.contains(alias) {
                continue;
            }
            let Some(entry) = state.aliases.get(alias) else {
                continue;
            };
            if entry.canonical != *key {
                continue;
            }
            aliases.push(KgAlias {
                alias: alias.clone(),
                canonical: key.clone(),
                score: round3(entry.score),
                alias_surface: surface.clone(),
                alias_kind: extract::kind_of(surface),
                canonical_surface: canon_surface.clone(),
                canonical_kind: canon_kind,
            });
        }
    }
    aliases.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.alias.cmp(&b.alias))
            .then(a.canonical.cmp(&b.canonical))
    });
    aliases.dedup_by(|a, b| a.alias == b.alias && a.canonical == b.canonical);
    aliases.truncate(MAX_ALIAS);
    // IS_A edges between canonical mentions that survived.
    let mut best_is_a: BTreeMap<(String, String), KgIsA> = BTreeMap::new();
    for e in &ex.is_a {
        let hypo = canonical_of(&e.hypo.key);
        let hyper = canonical_of(&e.hyper.key);
        if hypo == hyper || !surfaces.contains_key(&hypo) || !surfaces.contains_key(&hyper) {
            continue;
        }
        let pattern = e.pattern.clone();
        let confidence = round3(e.confidence);
        let cand = KgIsA {
            hypo: hypo.clone(),
            hyper: hyper.clone(),
            pattern: pattern.clone(),
            confidence,
        };
        let key = (hypo, hyper);
        match best_is_a.get(&key) {
            Some(old)
                if old.confidence > cand.confidence
                    || (old.confidence == cand.confidence && old.pattern <= cand.pattern) => {}
            _ => {
                best_is_a.insert(key, cand);
            }
        }
    }
    let mut is_a: Vec<KgIsA> = best_is_a.into_values().collect();
    is_a.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then(a.hypo.cmp(&b.hypo))
            .then(a.hyper.cmp(&b.hyper))
            .then(a.pattern.cmp(&b.pattern))
    });
    is_a.truncate(MAX_IS_A);
    // RELATED_TO from the learned co-occurrence map, per sentence.
    let mut by_sentence: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    for (key, (_, _, sentences)) in &surfaces {
        for s in sentences {
            by_sentence.entry(*s).or_default().insert(key.clone());
        }
    }
    let mut related_map: BTreeMap<(String, String), (f64, u64)> = BTreeMap::new();
    for set in by_sentence.values() {
        let keys: Vec<&String> = set.iter().collect();
        for i in 0..keys.len() {
            for j in i + 1..keys.len() {
                let a = keys[i].clone();
                let b = keys[j].clone();
                if let Some((pmi, support)) = state.cooc.get(&(a.clone(), b.clone())) {
                    related_map.insert((a, b), (*pmi, *support));
                }
            }
        }
    }
    let mut related: Vec<KgRelated> = related_map
        .into_iter()
        .map(|((a, b), (pmi, support))| KgRelated {
            a,
            b,
            pmi: round3(pmi),
            support,
        })
        .collect();
    related.sort_by(|a, b| {
        b.pmi
            .total_cmp(&a.pmi)
            .then(b.support.cmp(&a.support))
            .then(a.a.cmp(&b.a))
            .then(a.b.cmp(&b.b))
    });
    related.truncate(MAX_RELATED);
    sanitize(KgPlan {
        mentions,
        is_a,
        related,
        aliases,
    })
}

/// Minimum records before the worker matures a collection.
pub(crate) const KG_MIN_RECORDS: u64 = 20;
/// Maximum gazetteer keys stored.
pub(crate) const MAX_GAZ: usize = 10_000;

/// Records between two checks of the engine's stop flag while learning.
const CHECK_EVERY: usize = 1024;

fn learn_gazetteer(
    kv: &dyn Kv,
    e: &Engine,
    coll: &str,
    promoted: &HashSet<String>,
    secret: &HashSet<String>,
) -> Result<BTreeMap<String, GazEntry>, DbError> {
    let ids = super::records::record_ids_limit(kv, coll, bootstrap::MAX_SCAN)?;
    let mut found: BTreeMap<String, (u64, GazEntry)> = BTreeMap::new();
    for (n, id) in ids.into_iter().enumerate() {
        if n % CHECK_EVERY == 0 {
            e.check_stopping()?;
        }
        let Some(doc) = super::records::load_doc(kv, coll, id)? else {
            continue;
        };
        let mut keys: BTreeSet<String> = BTreeSet::new();
        let mut field_keys: Vec<&String> = doc.keys().filter(|k| !k.starts_with('_')).collect();
        field_keys.sort();
        for k in field_keys {
            if secret.contains(k) || crate::secrets::path_is_secret(k) {
                continue;
            }
            let named = super::autograph::ENTITY_FIELDS.contains(&crate::embed::fold(k).as_str())
                || promoted.contains(k);
            if !named {
                continue;
            }
            let values: Vec<&str> = match &doc[k] {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) if (1..=20).contains(&a.len()) => {
                    a.iter().filter_map(Value::as_str).collect()
                }
                _ => continue,
            };
            for v in values {
                if let Some((key, surface, kind)) = extract::key_from_value(v) {
                    keys.insert(key.clone());
                    found.entry(key).or_insert_with(|| {
                        (
                            0,
                            GazEntry {
                                surface,
                                kind: kind.to_owned(),
                            },
                        )
                    });
                }
            }
        }
        for k in keys {
            if let Some((df, _)) = found.get_mut(&k) {
                *df += 1;
            }
        }
    }
    let mut ranked: Vec<(String, u64, GazEntry)> =
        found.into_iter().map(|(k, (df, e))| (k, df, e)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked.truncate(MAX_GAZ);
    Ok(ranked.into_iter().map(|(k, _, e)| (k, e)).collect())
}

fn build_corpus(
    kv: &dyn Kv,
    e: &Engine,
    coll: &str,
    state: &KgState,
    promoted: &HashSet<String>,
    secret: &HashSet<String>,
) -> Result<Vec<CorpusNote>, DbError> {
    let ids = super::records::record_ids_limit(kv, coll, bootstrap::MAX_SCAN)?;
    let base = KgState {
        gazetteer: state.gazetteer.clone(),
        ..KgState::default()
    };
    let mut out = Vec::with_capacity(ids.len());
    for (n, id) in ids.into_iter().enumerate() {
        if n % CHECK_EVERY == 0 {
            e.check_stopping()?;
        }
        let Some(doc) = super::records::load_doc(kv, coll, id)? else {
            continue;
        };
        let text = kv
            .get(super::kv::NOTES, &id.into_bytes())?
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let tokens = lexical::tokenize(&text);
        let opts = ExtractOpts {
            doc: Some(&doc),
            promoted,
            secret,
            native_hearst: true,
        };
        let ex = extract::extract(&text, &tokens, &base, &opts);
        out.push(CorpusNote {
            tokens,
            mentions: ex.mentions,
            is_a: ex.is_a,
            text,
        });
    }
    Ok(out)
}

/// The kg cache learned from one collection, ready to be stored.
pub(crate) struct Learned {
    gazetteer: BTreeMap<String, GazEntry>,
    cooc: CoocFile,
    patterns: PatternsFile,
    resolved: resolve::ResolveResult,
    /// Records of the collection when it was learned (what `due` compares with).
    records: u64,
}

/// Learns the kg cache of one collection from a snapshot: only reads, so the worker runs it
/// without the write lock. `None` when the note graph is off.
pub(crate) fn learn(kv: &dyn Kv, e: &Engine, coll: &str) -> Result<Option<Learned>, DbError> {
    if !e.cfg.note_graph || e.cfg.derive == super::DeriveMode::Off {
        return Ok(None);
    }
    let records = super::records::collection(kv, coll)?
        .get("records")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let promoted = super::discover::promoted_paths(kv, e, coll);
    let secret = super::derive_admin::quarantined(kv, coll)?;
    let gazetteer = learn_gazetteer(kv, e, coll, &promoted, &secret)?;
    let base = KgState {
        gazetteer,
        ..KgState::default()
    };
    let corpus = build_corpus(kv, e, coll, &base, &promoted, &secret)?;
    Ok(Some(Learned {
        cooc: cooccur::learn(&corpus),
        patterns: bootstrap::learn(&corpus),
        resolved: resolve::learn(&corpus, base.gazetteer.keys().cloned()),
        gazetteer: base.gazetteer,
        records,
    }))
}

/// Stores a learned kg cache. A collection dropped since it was learned is skipped.
pub(crate) fn store(tx: &redb::WriteTransaction, coll: &str, l: &Learned) -> Result<(), DbError> {
    if super::records::collection(tx, coll).is_err() {
        return Ok(());
    }
    kv::json_put(tx, DV_META, &cache_key(coll, "gaz"), &l.gazetteer)?;
    kv::json_put(tx, DV_META, &cache_key(coll, "cooc"), &l.cooc)?;
    kv::json_put(tx, DV_META, &cache_key(coll, "patterns"), &l.patterns)?;
    kv::json_put(
        tx,
        DV_META,
        &cache_key(coll, "aliases"),
        &l.resolved.aliases,
    )?;
    kv::json_put(tx, DV_META, &cache_key(coll, "review"), &l.resolved.review)?;
    // The record count, not the corpus size: the corpus stops at MAX_SCAN, so a collection past
    // twice that was due again at every worker tick, forever.
    kv::json_put(tx, DV_META, &cache_key(coll, "last"), &l.records)?;
    kv::json_put(tx, DV_META, &cache_key(coll, "version"), &KG_METHOD_VERSION)?;
    Ok(())
}

/// Learns and stores the whole kg cache of one collection, synchronously (rebuild).
pub(crate) fn mature(tx: &redb::WriteTransaction, e: &Engine, coll: &str) -> Result<(), DbError> {
    super::records::collection(tx, coll)?;
    match learn(tx, e, coll)? {
        Some(l) => store(tx, coll, &l),
        None => Ok(()),
    }
}

/// True when a collection reaches 20 records and doubled since its last maturation.
pub(crate) fn due(kv: &dyn Kv, cfg: &super::EngineConfig, coll: &str) -> Result<bool, DbError> {
    if !cfg.note_graph || cfg.derive == super::DeriveMode::Off {
        return Ok(false);
    }
    let Ok(c) = super::records::collection(kv, coll) else {
        return Ok(false);
    };
    let n = c.get("records").and_then(Value::as_u64).unwrap_or(0);
    if n < KG_MIN_RECORDS {
        return Ok(false);
    }
    let last = last_matured(kv, coll)?;
    Ok(n >= last.saturating_mul(2).max(KG_MIN_RECORDS))
}

/// Collections due for kg maturation, in deterministic name order.
pub(crate) fn due_collections(
    kv: &dyn Kv,
    cfg: &super::EngineConfig,
) -> Result<Vec<String>, DbError> {
    let mut out = Vec::new();
    for (k, _) in kv.scan(super::kv::COLLECTIONS, &[])? {
        let coll = String::from_utf8_lossy(&k).into_owned();
        if due(kv, cfg, &coll)? {
            out.push(coll);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn doc(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    // @id TEST-UNIT-kg-054 @fr FR-138 @type UNIT
    #[test]
    fn alias_insert_points_mentions_to_canonical_and_caps_alias_edges_at_eight() {
        let mut st = KgState::default();
        st.aliases.insert(
            "capivara".into(),
            AliasEntry {
                canonical: "capivara grande".into(),
                score: 3.5,
            },
        );
        let p = plan(
            &doc(json!({"title": "C"})),
            "A capivara é um mamífero.",
            &st,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
        );
        let keys: Vec<&str> = p.mentions.iter().map(|m| m.key.as_str()).collect();
        assert!(keys.contains(&"capivara grande"), "{keys:?}");
        assert!(!keys.contains(&"capivara"), "{keys:?}");
        assert_eq!(p.aliases.len(), 1);
        assert_eq!(p.aliases[0].alias, "capivara");
        assert_eq!(p.aliases[0].canonical, "capivara grande");
        assert!(validate_planned(&p).is_ok());
        // Ten aliases mapped to one canonical: the plan keeps 8 sorted by score then alias.
        let mut st = KgState::default();
        let words = [
            "alfa", "beta", "gama", "delta", "epsilon", "zeta", "eta", "teta", "iota", "capa",
        ];
        for (i, w) in words.iter().enumerate() {
            st.aliases.insert(
                (*w).into(),
                AliasEntry {
                    canonical: "conceito".into(),
                    score: 4.0 + (i as f64) * 0.1,
                },
            );
        }
        let note = "Coisa Alfa, Beta, Gama, Delta, Epsilon, Zeta, Eta, Teta, Iota, Capa.";
        let p = plan(
            &doc(json!({})),
            note,
            &st,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
        );
        assert_eq!(p.aliases.len(), 8);
        assert!(p.aliases.iter().all(|a| a.canonical == "conceito"));
        assert!(validate_planned(&p).is_ok(), "{:?}", validate_planned(&p));
    }

    // @id TEST-UNIT-kg-062 @fr FR-139 @type UNIT
    #[test]
    fn generated_plan_for_doc_and_note_validates_with_zero_violations() {
        let note = "A capivara é um mamífero. O mamífero, como a capivara e a lontra, vive na América do Sul.";
        let p = plan(
            &doc(json!({"title": "Capivaras"})),
            note,
            &KgState::default(),
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
        );
        let keys: Vec<&str> = p.mentions.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["capivara", "mamifero", "lontra", "america do sul"]);
        assert_eq!(
            p.is_a
                .iter()
                .map(|e| (e.hypo.as_str(), e.hyper.as_str(), e.pattern.as_str()))
                .collect::<Vec<_>>(),
            [
                ("capivara", "mamifero", "hearst.pt.e-um"),
                ("lontra", "mamifero", "hearst.pt.como"),
            ]
        );
        assert!(validate_planned(&p).is_ok(), "{:?}", validate_planned(&p));
    }

    // @id TEST-UNIT-kg-due-big @fr FR-133 @type UNIT
    #[test]
    fn a_collection_past_twice_the_scan_limit_is_not_due_again_once_matured() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), super::super::EngineConfig::default()).unwrap();
        let tx = kv::begin_write(&e.db).unwrap();
        let n = 2 * bootstrap::MAX_SCAN as u64 + 1;
        kv::json_put(
            &tx,
            super::super::kv::COLLECTIONS,
            b"big",
            &json!({"records": n}),
        )
        .unwrap();
        assert!(due(&tx, &e.cfg, "big").unwrap(), "never matured");
        let l = learn(&tx, &e, "big").unwrap().unwrap();
        store(&tx, "big", &l).unwrap();
        assert_eq!(
            last_matured(&tx, "big").unwrap(),
            n,
            "the record count, not the corpus size"
        );
        assert!(
            !due(&tx, &e.cfg, "big").unwrap(),
            "due again only once it doubles"
        );
    }
}
