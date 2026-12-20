// SPDX-License-Identifier: AGPL-3.0-only
//! Generated graph (ADR-0041, FR-103..FR-105): what 4alldb adds to the graph of a record without
//! being asked, from the record alone, so it works on the first record of a collection.
//!
//! Elements carry `_auto: true` on the relationship; the anchor keeps `_graph` (`auto`,
//! `user+auto`, `user`) and `_graph_rules`. A node belongs to the record that created it and is
//! shared by key, like a `MERGE` node (FR-20); the last relation to leave removes it.

use super::DbError;
use super::graph::{self, KvGraph};
use super::kg::{KgPlan, KgState};
use super::kv::{Kv, RECORD_COLL};
use crate::cypher::{Dir, GraphSource, NodeData, RelData, Uuid};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Version of the rules below; stored on the anchor.
pub(crate) const RULES: u64 = super::kg::ontology::KG_RULES;
/// Generated relations per record (each adds at most one node).
const MAX_ITEMS: usize = 16;
/// Entities per list field and size limits of an entity value.
const MAX_LIST: usize = 20;
const MAX_CHARS: usize = 64;
const MAX_WORDS: usize = 5;

/// Fields whose short text value is an entity by name alone (folded: no accents, lower case).
pub(crate) const ENTITY_FIELDS: &[&str] = &[
    "author",
    "autor",
    "artist",
    "artista",
    "category",
    "categoria",
    "city",
    "cidade",
    "country",
    "pais",
    "company",
    "empresa",
    "publisher",
    "editora",
    "genre",
    "genero",
    "language",
    "idioma",
    "lingua",
    "topic",
    "topico",
    "tema",
    "subject",
    "assunto",
    "organization",
    "organizacao",
    "place",
    "lugar",
    "brand",
    "marca",
    "series",
    "serie",
];

/// How the record's graph came to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// No GRAPH part: everything generated.
    Auto,
    /// A GRAPH part: only what it does not already say.
    Complement,
    /// `NO AUTO`: nothing generated.
    Off,
}

/// How to generate: the mode, and the extra entity fields that matured rules name.
pub(crate) struct Opts<'a> {
    pub mode: Mode,
    pub promoted: &'a HashSet<String>,
    /// Fields closed by the secret quarantine.
    pub secret: &'a HashSet<String>,
    /// Learned note-graph state, loaded once per statement.
    pub kg: Option<&'a KgState>,
    /// Whether the note graph is generated (`note_graph` and `derive != off`).
    pub note_graph: bool,
}

/// Endpoint of a generated concept→concept relation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EdgeNode {
    pub key: String,
    pub surface: String,
    pub kind: &'static str,
}

/// A generated element.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Item {
    /// The collection name as a label on the anchor.
    Label(String),
    /// `(self)-[:REFERS_TO]->(record anchor)`.
    Refers { to: u64, field: String },
    /// `(self)-[:<rel>]->(:<label> {<prop>: value, ...})`.
    Node {
        rel: String,
        label: &'static str,
        prop: &'static str,
        value: String,
        path: Option<String>,
        field: String,
        extra: Vec<(&'static str, Value)>,
        rel_props: Vec<(&'static str, Value)>,
    },
    /// `(:Concept {key: from})-[:<rel>]->(:Concept {key: to})`.
    Edge {
        rel: String,
        from: EdgeNode,
        to: EdgeNode,
        field: String,
        props: Vec<(&'static str, Value)>,
    },
}

/// What the user's graph already says about the anchor.
#[derive(Default)]
pub(crate) struct Declared {
    pub(crate) has_label: bool,
    pub(crate) linked: HashSet<u64>,
    pub(crate) keys: HashSet<String>,
}

pub(crate) fn key_of(text: &str) -> String {
    crate::embed::fold(text.trim().trim_matches(|c: char| c.is_ascii_punctuation()))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn short_text(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.chars().count() <= MAX_CHARS
        && t.split_whitespace().count() <= MAX_WORDS
        && t.chars().any(char::is_alphabetic)
        && crate::secrets::value_signal(t).is_none()
}

pub(crate) fn rel_type(path: &str) -> Option<String> {
    let t: String = crate::embed::fold(path)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    let t = t.trim_matches('_');
    (!t.is_empty() && t.len() <= 40).then(|| format!("HAS_{t}"))
}

fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let auth = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if auth.contains('@') {
        return None;
    }
    let host = auth.split(':').next()?.to_ascii_lowercase();
    (host.contains('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
    .then_some(host)
}

/// The items the rules produce for one record, in a fixed order. `anchor_of` answers whether a
/// UUID names an existing record and gives its anchor.
pub(crate) fn plan(
    coll: &str,
    doc: &Map<String, Value>,
    note: &str,
    declared: &Declared,
    anchor_of: &dyn Fn(Uuid) -> Option<u64>,
    me: Uuid,
    promoted: &HashSet<String>,
) -> Vec<Item> {
    let mut out = Vec::new();
    if !declared.has_label {
        out.push(Item::Label(coll.to_owned()));
    }
    let mut seen: HashSet<String> = declared.keys.clone();
    let mut linked = declared.linked.clone();
    let mut keys: Vec<&String> = doc.keys().filter(|k| !k.starts_with('_')).collect();
    keys.sort();
    for k in keys {
        if out.len() >= MAX_ITEMS {
            break;
        }
        if crate::secrets::path_is_secret(k) {
            continue;
        }
        let v = &doc[k];
        let values: Vec<&str> = match v {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) if (1..=MAX_LIST).contains(&a.len()) => {
                a.iter().filter_map(Value::as_str).collect()
            }
            _ => continue,
        };
        let is_list = v.is_array();
        if is_list && values.len() != v.as_array().map_or(0, Vec::len) {
            continue;
        }
        let named = ENTITY_FIELDS.contains(&crate::embed::fold(k).as_str()) || promoted.contains(k);
        for s in values {
            if out.len() >= MAX_ITEMS {
                break;
            }
            if let Ok(id) = Uuid::parse_str(s) {
                if id != me
                    && let Some(to) = anchor_of(id)
                    && linked.insert(to)
                {
                    out.push(Item::Refers {
                        to,
                        field: k.clone(),
                    });
                }
                continue;
            }
            if let Some(host) = host_of(s) {
                if crate::secrets::value_signal(s).is_none() && seen.insert(format!("host:{host}"))
                {
                    out.push(Item::Node {
                        rel: "LINKS_TO".into(),
                        label: "Domain",
                        prop: "host",
                        value: host,
                        path: None,
                        field: k.clone(),
                        extra: Vec::new(),
                        rel_props: Vec::new(),
                    });
                }
                continue;
            }
            if (is_list || named)
                && short_text(s)
                && let Some(rel) = rel_type(k)
            {
                let key = key_of(s);
                if !key.is_empty()
                    && seen.insert(format!("{k}:{key}"))
                    && !declared.keys.contains(&key)
                {
                    out.push(Item::Node {
                        rel,
                        label: "Entity",
                        prop: "key",
                        value: key,
                        path: Some(k.clone()),
                        field: k.clone(),
                        extra: Vec::new(),
                        rel_props: Vec::new(),
                    });
                }
            }
        }
    }
    let lang = super::lexical::language(note);
    if !lang.is_empty() && out.len() < MAX_ITEMS && !declared.keys.contains(lang) {
        out.push(Item::Node {
            rel: "IN_LANGUAGE".into(),
            label: "Language",
            prop: "code",
            value: lang.to_owned(),
            path: None,
            field: "note".into(),
            extra: Vec::new(),
            rel_props: Vec::new(),
        });
    }
    out
}

fn is_auto(r: &RelData) -> bool {
    r.props.get("_auto") == Some(&Value::Bool(true))
}

/// Removes every generated relation owned by the record (anchor and concept→concept edges) and
/// collects the nodes left unused.
fn clear(tx: &redb::WriteTransaction, rec: Uuid, anchor: u64) -> Result<(), DbError> {
    let (nodes, rels) = graph::owned(tx, rec)?;
    let mut touched = Vec::new();
    for rid in rels {
        let Some(r) = (KvGraph { kv: tx }).rel(rid) else {
            continue;
        };
        if is_auto(&r) {
            touched.extend([r.from, r.to]);
            graph::delete_rel(tx, rid)?;
        }
    }
    // A node this record created goes with its last generated relation; one another record still
    // links to stays (it is shared, FR-20). A node the user's GRAPH created without any relation
    // was never generated: it stays (FR-19).
    let lost: HashSet<u64> = touched.iter().copied().collect();
    for nid in nodes {
        if nid == anchor || !lost.contains(&nid) {
            continue;
        }
        let g = KvGraph { kv: tx };
        let unused = g.rels_of(nid, Dir::Out).is_empty() && g.rels_of(nid, Dir::In).is_empty();
        if unused && g.node(nid).is_some_and(|n| n.owner == Some(rec)) {
            graph::delete_node(tx, nid)?;
        }
    }
    graph::collect_garbage(tx, touched)
}

fn declared_of(tx: &redb::WriteTransaction, anchor: u64) -> Declared {
    let g = KvGraph { kv: tx };
    let mut d = Declared {
        has_label: g
            .node(anchor)
            .is_some_and(|n| n.labels.iter().any(|l| l != "Record")),
        ..Declared::default()
    };
    for dir in [Dir::Out, Dir::In] {
        for rid in g.rels_of(anchor, dir) {
            let Some(r) = g.rel(rid) else { continue };
            let other = if r.from == anchor { r.to } else { r.from };
            d.linked.insert(other);
            if let Some(n) = g.node(other) {
                for p in ["key", "name", "code", "host"] {
                    if let Some(s) = n.props.get(p).and_then(Value::as_str) {
                        d.keys.insert(key_of(s));
                    }
                }
            }
        }
    }
    d
}

fn node_for(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    label: &str,
    prop: &str,
    value: &str,
    path: Option<&str>,
    extra: &[(&'static str, Value)],
) -> Result<u64, DbError> {
    let g = KvGraph { kv: tx };
    let found = g
        .nodes_with_prop(label, prop, &json!(value))
        .unwrap_or_default()
        .into_iter()
        .find(|id| {
            g.node(*id).is_some_and(|n| {
                path.is_none_or(|p| n.props.get("path").and_then(Value::as_str) == Some(p))
            })
        });
    if let Some(id) = found {
        return Ok(id);
    }
    let id = g.next_ids().0;
    let mut props = Map::new();
    props.insert(prop.into(), json!(value));
    if let Some(p) = path {
        props.insert("path".into(), json!(p));
    }
    for (k, v) in extra {
        props.entry(*k).or_insert_with(|| v.clone());
    }
    graph::put_node(
        tx,
        id,
        &NodeData {
            labels: vec![label.into()],
            props,
            owner: Some(rec),
        },
    )?;
    Ok(id)
}

/// Converts a note plan into autograph items in the fixed order: mentions, IS_A, RELATED_TO,
/// ALIAS_OF.
fn note_items(plan: &KgPlan) -> Vec<Item> {
    let mut out = Vec::new();
    let mut surfaces: HashMap<&str, (String, &'static str)> = HashMap::new();
    for m in &plan.mentions {
        surfaces.insert(m.key.as_str(), (m.surface.clone(), m.kind));
        out.push(Item::Node {
            rel: "MENTIONS".into(),
            label: "Concept",
            prop: "key",
            value: m.key.clone(),
            path: None,
            field: "note".into(),
            extra: vec![("surface", json!(m.surface)), ("kind", json!(m.kind))],
            rel_props: vec![("count", json!(m.count)), ("first", json!(m.first))],
        });
    }
    for e in &plan.is_a {
        let (Some((hs, hk)), Some((rs, rk))) = (
            surfaces.get(e.hypo.as_str()).cloned(),
            surfaces.get(e.hyper.as_str()).cloned(),
        ) else {
            continue;
        };
        out.push(Item::Edge {
            rel: "IS_A".into(),
            from: EdgeNode {
                key: e.hypo.clone(),
                surface: hs,
                kind: hk,
            },
            to: EdgeNode {
                key: e.hyper.clone(),
                surface: rs,
                kind: rk,
            },
            field: "note".into(),
            props: vec![
                ("pattern", json!(e.pattern)),
                ("confidence", json!(e.confidence)),
            ],
        });
    }
    for e in &plan.related {
        let (Some((asurf, akind)), Some((bsurf, bkind))) = (
            surfaces.get(e.a.as_str()).cloned(),
            surfaces.get(e.b.as_str()).cloned(),
        ) else {
            continue;
        };
        out.push(Item::Edge {
            rel: "RELATED_TO".into(),
            from: EdgeNode {
                key: e.a.clone(),
                surface: asurf,
                kind: akind,
            },
            to: EdgeNode {
                key: e.b.clone(),
                surface: bsurf,
                kind: bkind,
            },
            field: "note".into(),
            props: vec![
                ("pmi", json!(e.pmi)),
                ("support", json!(e.support)),
                ("window", json!("sentence")),
            ],
        });
    }
    for e in &plan.aliases {
        out.push(Item::Edge {
            rel: "ALIAS_OF".into(),
            from: EdgeNode {
                key: e.alias.clone(),
                surface: e.alias_surface.clone(),
                kind: e.alias_kind,
            },
            to: EdgeNode {
                key: e.canonical.clone(),
                surface: e.canonical_surface.clone(),
                kind: e.canonical_kind,
            },
            field: "note".into(),
            props: vec![("method", json!("fs-v1")), ("score", json!(e.score))],
        });
    }
    out
}

fn apply_item(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    anchor: u64,
    item: Item,
    label: &mut Option<String>,
) -> Result<(), DbError> {
    match item {
        Item::Label(l) => *label = Some(l),
        Item::Refers { to, field } => put_rel(tx, rec, anchor, to, "REFERS_TO", &field, &[])?,
        Item::Node {
            rel,
            label: lab,
            prop,
            value,
            path,
            field,
            extra,
            rel_props,
        } => {
            let to = node_for(tx, rec, lab, prop, &value, path.as_deref(), &extra)?;
            put_rel(tx, rec, anchor, to, &rel, &field, &rel_props)?;
        }
        Item::Edge {
            rel,
            from,
            to,
            field,
            props,
        } => {
            let concept = |n: &EdgeNode| -> Result<u64, DbError> {
                let extra = [("surface", json!(n.surface)), ("kind", json!(n.kind))];
                node_for(tx, rec, "Concept", "key", &n.key, None, &extra)
            };
            let from_id = concept(&from)?;
            let to_id = concept(&to)?;
            put_rel(tx, rec, from_id, to_id, &rel, &field, &props)?;
        }
    }
    Ok(())
}

/// Rewrites the generated part of a record's graph. Call after the user's graph (if any) is
/// applied. `doc` is the stored document, `note` the user's note text.
pub(crate) fn run(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    anchor: u64,
    coll: &str,
    doc: &Map<String, Value>,
    note: &str,
    opts: &Opts<'_>,
) -> Result<(), DbError> {
    let (mode, promoted) = (opts.mode, opts.promoted);
    clear(tx, rec, anchor)?;
    let open: Map<String, Value> = doc
        .iter()
        .filter(|(k, _)| !opts.secret.contains(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let doc = &open;
    // The anchor is written once, after its relations: label and markers together.
    let mut label = None;
    if mode != Mode::Off {
        let declared = declared_of(tx, anchor);
        let exists = |id: Uuid| {
            tx.get(RECORD_COLL, &id.into_bytes())
                .ok()
                .flatten()
                .and_then(|_| graph::anchor_of(tx, id).ok().flatten())
        };
        for item in plan(coll, doc, note, &declared, &exists, rec, promoted) {
            apply_item(tx, rec, anchor, item, &mut label)?;
        }
        if opts.note_graph
            && let Some(state) = opts.kg
        {
            let kg_plan = super::kg::plan(doc, note, state, promoted, opts.secret, &declared.keys);
            for item in note_items(&kg_plan) {
                apply_item(tx, rec, anchor, item, &mut label)?;
            }
        }
    }
    let g = KvGraph { kv: tx };
    if let Some(mut n) = g.node(anchor) {
        n.labels.extend(label);
        let how = match mode {
            Mode::Auto => "auto",
            Mode::Complement => "user+auto",
            Mode::Off => "user",
        };
        n.props.insert("_graph".into(), json!(how));
        n.props.insert("_graph_rules".into(), json!(RULES));
        graph::put_node(tx, anchor, &n)?;
    }
    Ok(())
}

fn put_rel(
    tx: &redb::WriteTransaction,
    rec: Uuid,
    from: u64,
    to: u64,
    rel_type: &str,
    field: &str,
    extra: &[(&'static str, Value)],
) -> Result<(), DbError> {
    let mut props = Map::new();
    props.insert("_auto".into(), Value::Bool(true));
    props.insert("field".into(), json!(field));
    for (k, v) in extra {
        props.insert((*k).into(), v.clone());
    }
    let rid = KvGraph { kv: tx }.next_ids().1;
    graph::put_rel(
        tx,
        rid,
        &RelData {
            rel_type: rel_type.into(),
            from,
            to,
            props,
            owner: Some(rec),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn items(doc: Value, note: &str, declared: &Declared) -> Vec<Item> {
        plan(
            "books",
            &obj(doc),
            note,
            declared,
            &|_| None,
            Uuid::nil(),
            &HashSet::new(),
        )
    }

    // @id TEST-UNIT-autog-020 @fr FR-103 @type UNIT
    #[test]
    fn lists_and_named_fields_become_entities_but_other_text_does_not() {
        let it = items(
            json!({"tags": ["Ecologia", "política"], "author": "Frank Herbert", "title": "Duna", "year": 1965}),
            "",
            &Declared::default(),
        );
        let keys: Vec<_> = it
            .iter()
            .filter_map(|i| match i {
                Item::Node { value, .. } => Some(value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["frank herbert", "ecologia", "politica"], "{it:?}");
    }

    // @id TEST-UNIT-autog-021 @fr FR-103 @type UNIT
    #[test]
    fn long_or_numeric_or_secret_values_are_not_entities() {
        let long = "palavra ".repeat(9);
        let it = items(
            json!({"tags": [long, "12345", "ok"], "senha": ["x"], "autor": ["ok2"]}),
            "",
            &Declared::default(),
        );
        let n = it.iter().filter(|i| matches!(i, Item::Node { .. })).count();
        assert_eq!(n, 2, "ok and ok2 only: {it:?}");
    }

    // @id TEST-UNIT-autog-022 @fr FR-104 @type UNIT
    #[test]
    fn what_the_user_declared_is_not_generated_again() {
        let mut d = Declared {
            has_label: true,
            ..Declared::default()
        };
        d.keys.insert("ecologia".into());
        let it = items(json!({"tags": ["ecologia", "politica"]}), "", &d);
        assert_eq!(it.len(), 1, "{it:?}");
        assert!(matches!(&it[0], Item::Node { value, .. } if value == "politica"));
    }

    // @id TEST-UNIT-autog-023 @fr FR-103 @type UNIT
    #[test]
    fn the_plan_is_deterministic_and_capped() {
        let tags: Vec<String> = (0..20).map(|i| format!("tag{i}")).collect();
        let doc = json!({"a": tags.clone(), "b": tags, "c": ["x"]});
        let one = items(doc.clone(), "", &Declared::default());
        let two = items(doc, "", &Declared::default());
        assert_eq!(one, two);
        assert!(one.len() <= MAX_ITEMS, "{}", one.len());
    }

    // @id TEST-UNIT-autog-024 @fr FR-103 @type UNIT
    #[test]
    fn urls_keep_only_the_host_and_urls_with_credentials_are_dropped() {
        let it = items(
            json!({"a": "https://Example.org/x?y=1", "b": "https://u:p@example.org/x"}),
            "",
            &Declared::default(),
        );
        let hosts: Vec<_> = it
            .iter()
            .filter_map(|i| match i {
                Item::Node {
                    label: "Domain",
                    value,
                    ..
                } => Some(value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(hosts, ["example.org"], "{it:?}");
    }
}
