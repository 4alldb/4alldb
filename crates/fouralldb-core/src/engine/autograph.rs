// SPDX-License-Identifier: AGPL-3.0-only
//! Generated graph (ADR-0041, FR-103..FR-105): what 4alldb adds to the graph of a record without
//! being asked, from the record alone, so it works on the first record of a collection.
//!
//! Elements carry `_auto: true` on the relationship; the anchor keeps `_graph` (`auto`,
//! `user+auto`, `user`) and `_graph_rules`. A node belongs to the record that created it and is
//! shared by key, like a `MERGE` node (FR-20); the last relation to leave removes it.

use super::DbError;
use super::graph::{self, KvGraph};
use super::kv::{Kv, RECORD_COLL};
use crate::cypher::{Dir, GraphSource, NodeData, RelData, Uuid};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// Version of the rules below; stored on the anchor.
pub(crate) const RULES: u64 = 1;
/// Generated relations per record (each adds at most one node).
const MAX_ITEMS: usize = 16;
/// Entities per list field and size limits of an entity value.
const MAX_LIST: usize = 20;
const MAX_CHARS: usize = 64;
const MAX_WORDS: usize = 5;

/// Fields whose short text value is an entity by name alone (folded: no accents, lower case).
const ENTITY_FIELDS: &[&str] = &[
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
        });
    }
    out
}

fn is_auto(r: &RelData) -> bool {
    r.props.get("_auto") == Some(&Value::Bool(true))
}

/// Removes the generated relations of an anchor and collects the nodes left unused.
fn clear(tx: &redb::WriteTransaction, rec: Uuid, anchor: u64) -> Result<(), DbError> {
    let g = KvGraph { kv: tx };
    let mut gone = Vec::new();
    for rid in g.rels_of(anchor, Dir::Out) {
        if let Some(r) = g.rel(rid)
            && is_auto(&r)
        {
            gone.push((rid, r.to));
        }
    }
    let targets: Vec<u64> = gone.iter().map(|(_, to)| *to).collect();
    for (rid, _) in gone {
        graph::delete_rel(tx, rid)?;
    }
    // A node this record created goes with its last relation; one another record still links to
    // stays (it is shared, FR-20).
    let g = KvGraph { kv: tx };
    for t in &targets {
        let unused = g.rels_of(*t, Dir::Out).is_empty() && g.rels_of(*t, Dir::In).is_empty();
        if unused && g.node(*t).is_some_and(|n| n.owner == Some(rec)) {
            graph::delete_node(tx, *t)?;
        }
    }
    graph::collect_garbage(tx, targets)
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
            match item {
                Item::Label(l) => label = Some(l),
                Item::Refers { to, field } => put_rel(tx, rec, anchor, to, "REFERS_TO", &field)?,
                Item::Node {
                    rel,
                    label,
                    prop,
                    value,
                    path,
                    field,
                } => {
                    let to = node_for(tx, rec, label, prop, &value, path.as_deref())?;
                    put_rel(tx, rec, anchor, to, &rel, &field)?;
                }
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
) -> Result<(), DbError> {
    let mut props = Map::new();
    props.insert("_auto".into(), Value::Bool(true));
    props.insert("field".into(), json!(field));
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
