// SPDX-License-Identifier: AGPL-3.0-only
//! Light ontology of the generated note graph (FR-134, ADR-0050): classes, predicates, domain and
//! range, cardinality, functional/irreflexive/acyclic rules and the single source of reserved
//! labels and relationship types. Validation fails closed before any generated element is written.

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Version of the ontology catalog.
pub(crate) const ONTOLOGY_VERSION: u64 = 1;
/// Version of the generated graph rules stored on the anchor (`_graph_rules`).
pub(crate) const KG_RULES: u64 = 2;
/// Version of the graph validation/check method.
pub(crate) const KG_METHOD_VERSION: u64 = 1;

/// Relationship types reserved for 4alldb (single source for graph, cypher and the generator).
pub(crate) const RESERVED_TYPES: &[&str] = &[
    "HAS_BINARY",
    "OF_TYPE",
    "REFERS_TO",
    "LINKS_TO",
    "IN_LANGUAGE",
    "MENTIONS",
    "IS_A",
    "RELATED_TO",
    "ALIAS_OF",
];

/// Node labels reserved for 4alldb.
pub(crate) const RESERVED_LABELS: &[&str] = &["Record", "Concept"];

/// Shape limit of a concept key in characters.
pub(crate) const MAX_CONCEPT_CHARS: usize = 64;
/// Shape limit of a concept key in words.
pub(crate) const MAX_CONCEPT_WORDS: usize = 5;
/// Maximum IS_A edges per record.
pub(crate) const MAX_IS_A: usize = 16;
/// Maximum RELATED_TO edges per record.
pub(crate) const MAX_RELATED: usize = 16;
/// Maximum ALIAS_OF edges per record.
pub(crate) const MAX_ALIAS: usize = 8;

/// Classes of the ontology catalog (declaration order).
pub(crate) const CLASSES: &[&str] = &["Record", "Concept", "Entity", "Domain", "Language"];

/// Property type of a predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropKind {
    /// Non-negative integer.
    Int,
    /// Finite number.
    Number,
    /// Text.
    Str,
}

/// A predicate of the ontology.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Predicate {
    /// Relationship type name.
    pub name: &'static str,
    /// Domain class.
    pub from: &'static str,
    /// Range class.
    pub to: &'static str,
    /// Maximum outgoing edges per subject.
    pub cardinality: usize,
    /// At most one target per subject.
    pub functional: bool,
    /// No edge from a node to itself.
    pub irreflexive: bool,
    /// No cycle (direct or transitive).
    pub acyclic: bool,
    /// Semantic symmetry (stored once with `a < b`).
    pub symmetric: bool,
    /// Required properties with their types.
    pub props: &'static [(&'static str, PropKind)],
}

/// Ontology predicates in declaration order (§4.2).
pub(crate) const PREDICATES: &[Predicate] = &[
    Predicate {
        name: "MENTIONS",
        from: "Record",
        to: "Concept",
        cardinality: 32,
        functional: false,
        irreflexive: true,
        acyclic: false,
        symmetric: false,
        props: &[("count", PropKind::Int), ("first", PropKind::Int)],
    },
    Predicate {
        name: "IS_A",
        from: "Concept",
        to: "Concept",
        cardinality: 16,
        functional: false,
        irreflexive: true,
        acyclic: true,
        symmetric: false,
        props: &[("pattern", PropKind::Str), ("confidence", PropKind::Number)],
    },
    Predicate {
        name: "RELATED_TO",
        from: "Concept",
        to: "Concept",
        cardinality: 16,
        functional: false,
        irreflexive: true,
        acyclic: false,
        symmetric: true,
        props: &[
            ("pmi", PropKind::Number),
            ("support", PropKind::Int),
            ("window", PropKind::Str),
        ],
    },
    Predicate {
        name: "ALIAS_OF",
        from: "Concept",
        to: "Concept",
        cardinality: 8,
        functional: true,
        irreflexive: true,
        acyclic: true,
        symmetric: false,
        props: &[("method", PropKind::Str), ("score", PropKind::Number)],
    },
    Predicate {
        name: "IN_LANGUAGE",
        from: "Record",
        to: "Language",
        cardinality: 1,
        functional: true,
        irreflexive: true,
        acyclic: false,
        symmetric: false,
        props: &[],
    },
];

/// Looks a predicate up by relationship type.
pub(crate) fn predicate(name: &str) -> Option<&'static Predicate> {
    PREDICATES.iter().find(|p| p.name == name)
}

/// True when `label` is a reserved label of 4alldb.
pub(crate) fn reserved_label(label: &str) -> bool {
    RESERVED_LABELS.contains(&label)
}

/// True when `rel` is a reserved relationship type.
pub(crate) fn reserved_type(rel: &str) -> bool {
    RESERVED_TYPES.contains(&rel)
}

/// Node of a graph view being validated.
#[derive(Debug, Clone)]
pub(crate) struct VNode {
    /// Stable identifier in the view.
    pub id: String,
    /// Labels of the node.
    pub labels: Vec<String>,
    /// Properties of the node.
    pub props: Map<String, Value>,
}

/// Edge of a graph view being validated.
#[derive(Debug, Clone)]
pub(crate) struct VEdge {
    /// Relationship type.
    pub rel: String,
    /// Subject id in the view.
    pub from: String,
    /// Object id in the view.
    pub to: String,
    /// Properties of the edge.
    pub props: Map<String, Value>,
}

/// A graph view (stored or planned) to validate against the ontology.
#[derive(Debug, Default)]
pub(crate) struct VGraph {
    /// Nodes.
    pub nodes: Vec<VNode>,
    /// Edges.
    pub edges: Vec<VEdge>,
}

/// One ontology violation (`KG-*` code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Violation {
    /// Stable code.
    pub code: &'static str,
    /// Subject of the violation.
    pub subject: String,
    /// Predicate involved (empty when not applicable).
    pub predicate: String,
    /// Human-readable detail (en-US; explanations are localized separately).
    pub detail: String,
}

fn violation(
    code: &'static str,
    subject: impl Into<String>,
    predicate: impl Into<String>,
    detail: impl Into<String>,
) -> Violation {
    Violation {
        code,
        subject: subject.into(),
        predicate: predicate.into(),
        detail: detail.into(),
    }
}

fn has_label(n: &VNode, label: &str) -> bool {
    n.labels.iter().any(|l| l == label)
}

fn datatype_ok(v: &Value, kind: PropKind) -> bool {
    match kind {
        PropKind::Int => v.as_u64().is_some(),
        PropKind::Number => v.as_f64().is_some_and(f64::is_finite),
        PropKind::Str => v.is_string(),
    }
}

fn concept_shape(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("empty concept key".into());
    }
    if key.chars().count() > MAX_CONCEPT_CHARS {
        return Err(format!("concept key longer than {MAX_CONCEPT_CHARS} chars"));
    }
    if key.split_whitespace().count() > MAX_CONCEPT_WORDS {
        return Err(format!("concept key longer than {MAX_CONCEPT_WORDS} words"));
    }
    if !key.chars().any(char::is_alphabetic) {
        return Err("concept key has no letter".into());
    }
    Ok(())
}

fn check_cycles(edges: &[&VEdge], out: &mut Vec<Violation>) {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut nodes: BTreeSet<&str> = BTreeSet::new();
    for e in edges {
        nodes.insert(e.from.as_str());
        nodes.insert(e.to.as_str());
        adj.entry(e.from.as_str()).or_default().push(e.to.as_str());
    }
    for v in adj.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    // Iterative DFS with depth limit, deterministic node order.
    let mut color: HashMap<&str, u8> = HashMap::new();
    let mut reported: HashSet<String> = HashSet::new();
    for start in nodes {
        if color.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(start, 0)];
        color.insert(start, 1);
        let mut depth = 0usize;
        while let Some((u, idx)) = stack.pop() {
            if depth > 256 {
                if reported.insert(format!("depth:{u}")) {
                    out.push(violation(
                        "KG-ACYCLIC",
                        u,
                        "ACYCLIC",
                        "cycle search exceeded the depth limit",
                    ));
                }
                color.insert(u, 2);
                depth = stack.len();
                continue;
            }
            let next = adj.get(u).and_then(|a| a.get(idx)).copied();
            if let Some(v) = next {
                stack.push((u, idx + 1));
                match color.get(v).copied().unwrap_or(0) {
                    0 => {
                        color.insert(v, 1);
                        stack.push((v, 0));
                        depth += 1;
                    }
                    1 if reported.insert(format!("{u}->{v}")) => {
                        out.push(violation(
                            "KG-ACYCLIC",
                            u,
                            "ACYCLIC",
                            format!("cycle through {u} -> {v}"),
                        ));
                    }
                    _ => {}
                }
            } else {
                color.insert(u, 2);
                depth = depth.saturating_sub(1);
            }
        }
    }
}

/// Validates a graph view against the ontology catalog. Unknown relationship types are not
/// ontology predicates and are ignored (they belong to the user's graph or the DOC generator).
pub(crate) fn validate_graph(g: &VGraph) -> Vec<Violation> {
    let mut out = Vec::new();
    let nodes: HashMap<&str, &VNode> = g.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    // Node-level datatype and uniqueness checks for concepts.
    let mut keys: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for n in &g.nodes {
        if !has_label(n, "Concept") {
            continue;
        }
        match n.props.get("key").and_then(Value::as_str) {
            Some(k) => {
                if let Err(e) = concept_shape(k) {
                    out.push(violation("KG-DATATYPE", &n.id, "", e));
                }
                keys.entry(k.to_owned()).or_default().push(&n.id);
            }
            None => out.push(violation(
                "KG-DATATYPE",
                &n.id,
                "",
                "Concept needs a string key",
            )),
        }
        if let Some(kind) = n.props.get("kind").and_then(Value::as_str)
            && !["term", "phrase", "acronym"].contains(&kind)
        {
            out.push(violation(
                "KG-DATATYPE",
                &n.id,
                "",
                format!("invalid Concept kind {kind}"),
            ));
        }
        if let Some(v) = n.props.get("surface")
            && !v.is_string()
        {
            out.push(violation(
                "KG-DATATYPE",
                &n.id,
                "",
                "Concept surface must be a string",
            ));
        }
    }
    for (key, ids) in &keys {
        if ids.len() > 1 {
            out.push(violation(
                "KG-UNIQUE",
                key,
                "",
                format!("Concept key {key} appears in {} nodes", ids.len()),
            ));
        }
    }
    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let mut targets: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    let mut acyclic_edges: Vec<&VEdge> = Vec::new();
    for e in &g.edges {
        let Some(p) = predicate(&e.rel) else {
            continue;
        };
        let from = nodes.get(e.from.as_str());
        let to = nodes.get(e.to.as_str());
        match from {
            Some(n) if has_label(n, p.from) => {}
            Some(_) => out.push(violation(
                "KG-DOMAIN",
                &e.from,
                &e.rel,
                format!("{} expects a {}", e.rel, p.from),
            )),
            None => out.push(violation(
                "KG-DOMAIN",
                &e.from,
                &e.rel,
                "subject node is missing",
            )),
        }
        match to {
            Some(n) if has_label(n, p.to) => {}
            Some(_) => out.push(violation(
                "KG-RANGE",
                &e.to,
                &e.rel,
                format!("{} expects a {}", e.rel, p.to),
            )),
            None => out.push(violation(
                "KG-RANGE",
                &e.to,
                &e.rel,
                "object node is missing",
            )),
        }
        if p.irreflexive && e.from == e.to {
            out.push(violation(
                "KG-IRREFLEXIVE",
                &e.from,
                &e.rel,
                format!("{} cannot point to itself", e.rel),
            ));
        }
        for (prop, kind) in p.props {
            match e.props.get(*prop) {
                Some(v) if datatype_ok(v, *kind) => {}
                Some(_) => out.push(violation(
                    "KG-DATATYPE",
                    &e.from,
                    &e.rel,
                    format!("property {prop} has the wrong type"),
                )),
                None => out.push(violation(
                    "KG-DATATYPE",
                    &e.from,
                    &e.rel,
                    format!("missing property {prop}"),
                )),
            }
        }
        *counts.entry((e.from.as_str(), p.name)).or_default() += 1;
        if p.functional {
            targets
                .entry((e.from.as_str(), p.name))
                .or_default()
                .insert(e.to.as_str());
        }
        if p.acyclic {
            acyclic_edges.push(e);
        }
    }
    for ((subject, pred), count) in counts {
        if let Some(p) = predicate(pred)
            && count > p.cardinality
        {
            out.push(violation(
                "KG-CARD",
                subject,
                pred,
                format!("{count} > {}", p.cardinality),
            ));
        }
    }
    for ((subject, pred), set) in targets {
        let p = predicate(pred);
        if p.is_some_and(|p| p.functional) && set.len() > 1 {
            out.push(violation(
                "KG-FUNCTIONAL",
                subject,
                pred,
                format!("{} distinct targets", set.len()),
            ));
        }
    }
    check_cycles(&acyclic_edges, &mut out);
    out.sort_by(|a, b| {
        a.code
            .cmp(b.code)
            .then(a.subject.cmp(&b.subject))
            .then(a.predicate.cmp(&b.predicate))
            .then(a.detail.cmp(&b.detail))
    });
    out.dedup();
    out
}

fn flags_of(p: &Predicate) -> String {
    let mut f = Vec::new();
    if p.functional {
        f.push("functional");
    }
    if p.irreflexive {
        f.push("irreflexive");
    }
    if p.acyclic {
        f.push("acyclic");
    }
    if p.symmetric {
        f.push("symmetric");
    }
    f.join(",")
}

/// Rows of `SHOW ONTOLOGY`: classes and predicates in declaration order, language-free.
pub(crate) fn show_rows() -> Vec<Value> {
    let mut rows = Vec::new();
    for c in CLASSES {
        rows.push(json!({
            "kind": "class",
            "name": c,
            "from": "",
            "to": "",
            "cardinality": Value::Null,
            "flags": "",
            "version": ONTOLOGY_VERSION,
        }));
    }
    for p in PREDICATES {
        rows.push(json!({
            "kind": "predicate",
            "name": p.name,
            "from": p.from,
            "to": p.to,
            "cardinality": p.cardinality,
            "flags": flags_of(p),
            "version": ONTOLOGY_VERSION,
        }));
    }
    rows
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn node(id: &str, label: &str, props: Value) -> VNode {
        VNode {
            id: id.into(),
            labels: vec![label.into()],
            props: props.as_object().cloned().unwrap_or_default(),
        }
    }

    fn edge(from: &str, rel: &str, to: &str, props: Value) -> VEdge {
        VEdge {
            rel: rel.into(),
            from: from.into(),
            to: to.into(),
            props: props.as_object().cloned().unwrap_or_default(),
        }
    }

    fn concept(id: &str, key: &str) -> VNode {
        node(
            id,
            "Concept",
            json!({"key": key, "surface": key, "kind": "term"}),
        )
    }

    fn codes(g: &VGraph) -> Vec<&'static str> {
        validate_graph(g).into_iter().map(|v| v.code).collect()
    }

    // @id TEST-UNIT-kg-010 @fr FR-134 @type UNIT
    #[test]
    fn every_predicate_has_domain_range_unknown_is_rejected_and_reserved_match() {
        for p in PREDICATES {
            assert!(!p.from.is_empty() && !p.to.is_empty(), "{}", p.name);
            assert_eq!(predicate(p.name).map(|x| x.name), Some(p.name));
        }
        assert!(predicate("NOPE").is_none());
        assert_eq!(
            RESERVED_TYPES,
            [
                "HAS_BINARY",
                "OF_TYPE",
                "REFERS_TO",
                "LINKS_TO",
                "IN_LANGUAGE",
                "MENTIONS",
                "IS_A",
                "RELATED_TO",
                "ALIAS_OF"
            ]
        );
        assert_eq!(RESERVED_LABELS, ["Record", "Concept"]);
        let g = VGraph {
            nodes: vec![
                node("self", "Record", json!({})),
                node("e1", "Entity", json!({"key": "x"})),
            ],
            edges: vec![edge(
                "self",
                "MENTIONS",
                "e1",
                json!({"count": 1, "first": 0}),
            )],
        };
        let v = validate_graph(&g);
        assert!(v.iter().any(|x| x.code == "KG-RANGE"), "{v:?}");
    }

    // @id TEST-UNIT-kg-011 @fr FR-134 @type UNIT
    #[test]
    fn cardinality_functional_unique_and_datatype_detect_violations() {
        let g = VGraph {
            nodes: vec![
                node("self", "Record", json!({})),
                concept("a", "alpha"),
                concept("b", "beta"),
                concept("dup", "alpha"),
                node("l1", "Language", json!({"code": "pt-BR"})),
                node("l2", "Language", json!({"code": "en-US"})),
            ],
            edges: vec![
                edge("self", "IN_LANGUAGE", "l1", json!({})),
                edge("self", "IN_LANGUAGE", "l2", json!({})),
                edge(
                    "a",
                    "RELATED_TO",
                    "b",
                    json!({"pmi": "x", "support": 2, "window": "sentence"}),
                ),
                edge(
                    "a",
                    "ALIAS_OF",
                    "b",
                    json!({"method": "fs-v1", "score": 1.0}),
                ),
                edge(
                    "a",
                    "ALIAS_OF",
                    "a",
                    json!({"method": "fs-v1", "score": 1.0}),
                ),
            ],
        };
        let got = codes(&g);
        for code in [
            "KG-CARD",
            "KG-FUNCTIONAL",
            "KG-UNIQUE",
            "KG-DATATYPE",
            "KG-IRREFLEXIVE",
        ] {
            assert!(got.contains(&code), "{code} missing in {got:?}");
        }
    }

    // @id TEST-UNIT-kg-012 @fr FR-134 @type UNIT
    #[test]
    fn acyclicity_and_irreflexivity_cover_direct_and_transitive_cycles() {
        let mut g = VGraph {
            nodes: vec![
                concept("a", "alpha"),
                concept("b", "beta"),
                concept("c", "gamma"),
            ],
            edges: vec![
                edge("a", "IS_A", "b", json!({"pattern": "p", "confidence": 1.0})),
                edge("b", "IS_A", "c", json!({"pattern": "p", "confidence": 1.0})),
                edge("c", "IS_A", "a", json!({"pattern": "p", "confidence": 1.0})),
                edge("a", "ALIAS_OF", "a", json!({"method": "m", "score": 1.0})),
            ],
        };
        let got = codes(&g);
        assert!(got.contains(&"KG-ACYCLIC"), "{got:?}");
        assert!(got.contains(&"KG-IRREFLEXIVE"), "{got:?}");
        // Without the self-loop the transitive IS_A cycle remains.
        g.edges.retain(|e| e.from != e.to);
        assert_eq!(codes(&g), vec!["KG-ACYCLIC"]);
        // Breaking the cycle leaves a plain acyclic chain.
        g.edges.pop();
        assert!(codes(&g).is_empty());
    }

    // @id TEST-UNIT-kg-013 @fr FR-134 @type UNIT
    #[test]
    fn concept_kind_and_shape_limits_are_enforced() {
        for kind in ["term", "phrase", "acronym"] {
            let g = VGraph {
                nodes: vec![node(
                    "c",
                    "Concept",
                    json!({"key": "x", "surface": "X", "kind": kind}),
                )],
                edges: vec![],
            };
            assert!(codes(&g).is_empty(), "{kind}");
        }
        let bad_kind = VGraph {
            nodes: vec![node(
                "c",
                "Concept",
                json!({"key": "x", "surface": "X", "kind": "other"}),
            )],
            edges: vec![],
        };
        assert_eq!(codes(&bad_kind), vec!["KG-DATATYPE"]);
        let long = "a".repeat(MAX_CONCEPT_CHARS + 1);
        let bad_len = VGraph {
            nodes: vec![node(
                "c",
                "Concept",
                json!({"key": long, "surface": "x", "kind": "term"}),
            )],
            edges: vec![],
        };
        assert_eq!(codes(&bad_len), vec!["KG-DATATYPE"]);
        let bad_words = VGraph {
            nodes: vec![node(
                "c",
                "Concept",
                json!({"key": "a b c d e f", "surface": "x", "kind": "term"}),
            )],
            edges: vec![],
        };
        assert_eq!(codes(&bad_words), vec!["KG-DATATYPE"]);
    }

    // @id TEST-UNIT-kg-014 @fr FR-134 @type UNIT
    #[test]
    fn show_ontology_is_stable_and_versioned() {
        let rows = show_rows();
        assert_eq!(rows.len(), CLASSES.len() + PREDICATES.len());
        assert_eq!(rows, show_rows());
        assert_eq!(rows[0]["kind"], "class");
        assert_eq!(rows[0]["name"], "Record");
        let mentions = rows
            .iter()
            .find(|r| r["name"] == "MENTIONS")
            .expect("MENTIONS row");
        assert_eq!(mentions["kind"], "predicate");
        assert_eq!(mentions["from"], "Record");
        assert_eq!(mentions["to"], "Concept");
        assert_eq!(mentions["cardinality"], 32);
        assert_eq!(mentions["version"], ONTOLOGY_VERSION);
        assert!(rows.iter().all(|r| r["version"] == ONTOLOGY_VERSION));
    }
}
