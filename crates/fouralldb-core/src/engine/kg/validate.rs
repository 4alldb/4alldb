// SPDX-License-Identifier: AGPL-3.0-only
//! SHACL-style validation, metrics and the read-only `CHECK GRAPH` / `SHOW ONTOLOGY` commands
//! (FR-139).

use super::ontology::{self, VEdge, VGraph, VNode, Violation};
use super::{KG_METHOD_VERSION, load_state};
use crate::cypher::GraphSource;
use crate::engine::graph::{self, KvGraph};
use crate::engine::kv::{self, COLLECTIONS, Kv};
use crate::engine::{Ctx, DbError, Outcome, records};
use crate::i18n::{Lang, t};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Records audited per collection by `CHECK GRAPH`.
pub(crate) const MAX_SCAN: usize = 50_000;
/// Default/maximum rows of `CHECK GRAPH`.
const DEFAULT_TOP: usize = 100;
const MAX_TOP: usize = 1000;
/// Method name reported in `CHECK GRAPH` rows.
pub(crate) const CHECK_METHOD: &str = "kg-check-v1";
/// Violation codes of the ontology validator.
pub(crate) const CODES: [&str; 8] = [
    "KG-DOMAIN",
    "KG-RANGE",
    "KG-CARD",
    "KG-FUNCTIONAL",
    "KG-IRREFLEXIVE",
    "KG-ACYCLIC",
    "KG-UNIQUE",
    "KG-DATATYPE",
];

fn round_to(x: f64, decimals: u32) -> f64 {
    let p = 10f64.powi(decimals as i32);
    (x * p).round() / p
}

/// Graph metrics of the generated subgraph.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Metrics {
    pub nodes: u64,
    pub edges: u64,
    pub components: u64,
    pub largest_component: u64,
    pub density: f64,
    pub avg_degree: f64,
    pub isolated_pct: f64,
}

fn find(parent: &mut BTreeMap<u64, u64>, x: u64) -> u64 {
    let mut root = x;
    while let Some(&p) = parent.get(&root) {
        if p == root {
            break;
        }
        root = p;
    }
    let mut cur = x;
    while cur != root {
        let next = parent.get(&cur).copied().unwrap_or(cur);
        parent.insert(cur, root);
        cur = next;
    }
    root
}

/// Computes the metrics of a generated subgraph from its nodes and edges.
pub(crate) fn metrics_of(nodes: &BTreeSet<u64>, edges: &[(u64, u64)]) -> Metrics {
    let n = nodes.len() as u64;
    let e = edges.len() as u64;
    let mut parent: BTreeMap<u64, u64> = nodes.iter().map(|&x| (x, x)).collect();
    let mut degree: BTreeMap<u64, u64> = nodes.iter().map(|&x| (x, 0)).collect();
    for &(a, b) in edges {
        parent.entry(a).or_insert(a);
        parent.entry(b).or_insert(b);
        union_nodes(&mut parent, a, b);
        *degree.entry(a).or_default() += 1;
        *degree.entry(b).or_default() += 1;
    }
    let mut sizes: BTreeMap<u64, u64> = BTreeMap::new();
    let keys: Vec<u64> = parent.keys().copied().collect();
    for x in keys {
        let r = find(&mut parent, x);
        *sizes.entry(r).or_default() += 1;
    }
    let components = sizes.len() as u64;
    let largest_component = sizes.values().copied().max().unwrap_or(0);
    let isolated = degree.values().filter(|&&d| d == 0).count() as u64;
    Metrics {
        nodes: n,
        edges: e,
        components,
        largest_component,
        density: if n >= 2 {
            round_to(e as f64 / (n as f64 * (n as f64 - 1.0)), 4)
        } else {
            0.0
        },
        avg_degree: if n > 0 {
            round_to(2.0 * e as f64 / n as f64, 3)
        } else {
            0.0
        },
        isolated_pct: if n > 0 {
            round_to(isolated as f64 * 100.0 / n as f64, 1)
        } else {
            0.0
        },
    }
}

fn union_nodes(parent: &mut BTreeMap<u64, u64>, a: u64, b: u64) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        if ra <= rb {
            parent.insert(rb, ra);
        } else {
            parent.insert(ra, rb);
        }
    }
}

/// Audits the stored graph of one collection: validation violations, generated-subgraph metrics
/// and the size of the review queue. Read-only.
pub(crate) fn audit_collection(
    kv: &dyn Kv,
    coll: &str,
) -> Result<(u64, Metrics, Vec<Violation>, u64), DbError> {
    let ids = records::record_ids_limit(kv, coll, MAX_SCAN)?;
    let scanned = ids.len() as u64;
    let g = KvGraph { kv };
    let mut anchors: BTreeSet<u64> = BTreeSet::new();
    let mut node_ids: BTreeSet<u64> = BTreeSet::new();
    let mut rel_ids: BTreeSet<u64> = BTreeSet::new();
    for id in &ids {
        if let Some(a) = graph::anchor_of(kv, *id)? {
            anchors.insert(a);
            node_ids.insert(a);
        }
        let (nodes, rels) = graph::owned(kv, *id)?;
        for n in nodes {
            node_ids.insert(n);
        }
        for r in rels {
            rel_ids.insert(r);
            if let Some(rel) = g.rel(r) {
                node_ids.insert(rel.from);
                node_ids.insert(rel.to);
            }
        }
    }
    let mut vnodes = Vec::new();
    for id in &node_ids {
        if let Some(n) = g.node(*id) {
            vnodes.push(VNode {
                id: format!("n{id}"),
                labels: n.labels,
                props: n.props,
            });
        }
    }
    let mut vedges = Vec::new();
    let mut auto_edges: Vec<(u64, u64)> = Vec::new();
    let mut metric_nodes: BTreeSet<u64> = anchors.iter().copied().collect();
    for rid in &rel_ids {
        if let Some(r) = g.rel(*rid) {
            let auto = r.props.get("_auto") == Some(&Value::Bool(true));
            if auto {
                auto_edges.push((r.from, r.to));
                metric_nodes.insert(r.from);
                metric_nodes.insert(r.to);
            }
            vedges.push(VEdge {
                rel: r.rel_type,
                from: format!("n{}", r.from),
                to: format!("n{}", r.to),
                props: r.props,
            });
        }
    }
    let violations = ontology::validate_graph(&VGraph {
        nodes: vnodes,
        edges: vedges,
    });
    let metrics = metrics_of(&metric_nodes, &auto_edges);
    let review = load_state(kv, coll)?.review.len() as u64;
    Ok((scanned, metrics, violations, review))
}

fn check_id(coll: &str, kind: &str, subject: &str, state: &str) -> String {
    let h = blake3::hash(format!("{coll}\0{kind}\0{subject}\0{state}\0{CHECK_METHOD}").as_bytes());
    h.to_hex()[..32].to_owned()
}

fn collection_names(kv: &dyn Kv, only: Option<&str>) -> Result<Vec<String>, DbError> {
    match only {
        Some(c) => {
            records::collection(kv, c)?;
            Ok(vec![c.to_owned()])
        }
        None => Ok(kv
            .scan(COLLECTIONS, &[])?
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .collect()),
    }
}

fn metric_row(coll: &str, name: &str, score: f64, as_of: u64, lang: Lang) -> Value {
    let explanation = t(
        lang,
        "insight.kg.metric",
        &[("name", name.to_owned()), ("value", format!("{score}"))],
    );
    json!({
        "id": check_id(coll, "metric", name, ""),
        "collection": coll,
        "kind": "metric",
        "subject": name,
        "score": score,
        "support": 0,
        "state": "",
        "method": CHECK_METHOD,
        "method_version": KG_METHOD_VERSION,
        "as_of": as_of,
        "explanation": explanation,
    })
}

fn violation_row(coll: &str, v: &Violation, as_of: u64, lang: Lang) -> Value {
    let explanation = t(
        lang,
        "insight.kg.violation",
        &[
            ("code", v.code.to_owned()),
            ("subject", v.subject.clone()),
            ("predicate", v.predicate.clone()),
            ("detail", v.detail.clone()),
        ],
    );
    json!({
        "id": check_id(coll, "violation", &v.subject, v.code),
        "collection": coll,
        "kind": "violation",
        "subject": v.subject,
        "score": 1.0,
        "support": 0,
        "state": v.code,
        "method": CHECK_METHOD,
        "method_version": KG_METHOD_VERSION,
        "as_of": as_of,
        "explanation": explanation,
    })
}

fn review_row(coll: &str, a: &str, b: &str, score: f64, as_of: u64, lang: Lang) -> Value {
    let subject = format!("{a} ~ {b}");
    let explanation = t(
        lang,
        "insight.kg.review",
        &[
            ("a", a.to_owned()),
            ("b", b.to_owned()),
            ("score", format!("{score:.3}")),
        ],
    );
    json!({
        "id": check_id(coll, "review", &subject, "review"),
        "collection": coll,
        "kind": "review",
        "subject": subject,
        "score": score,
        "support": 0,
        "state": "review",
        "method": CHECK_METHOD,
        "method_version": KG_METHOD_VERSION,
        "as_of": as_of,
        "explanation": explanation,
    })
}

/// Columns of `CHECK GRAPH`, identical to `DISCOVER`.
pub(crate) const CHECK_COLUMNS: &[&str] = &[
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
];

/// `CHECK GRAPH [ON c] [KIND metrics|violations|review|all] [TOP n]`.
pub(crate) fn check_graph(
    ctx: &Ctx<'_>,
    lang: Lang,
    coll: Option<&str>,
    kind: Option<&str>,
    top: Option<usize>,
) -> Result<Outcome, DbError> {
    let kinds = ["metrics", "violations", "review", "all"];
    let kind = kind.unwrap_or("all");
    if !kinds.contains(&kind) {
        return Err(DbError::new(
            "4QL-VALUE",
            &[(
                "detail",
                format!("KIND {kind}: use one of {}", kinds.join(", ")),
            )],
        ));
    }
    let top = top.unwrap_or(DEFAULT_TOP).min(MAX_TOP);
    let kv = kv::read(&ctx.engine.db)?;
    let names = collection_names(&kv, coll)?;
    let mut metrics_rows = Vec::new();
    let mut violation_rows = Vec::new();
    let mut review_rows = Vec::new();
    let mut total_violations = 0u64;
    for name in &names {
        let (scanned, m, violations, review_count) = audit_collection(&kv, name)?;
        total_violations += violations.len() as u64;
        let metric = |k: &str, v: f64| metric_row(name, k, v, scanned, lang);
        metrics_rows.extend([
            metric("nodes", m.nodes as f64),
            metric("edges", m.edges as f64),
            metric("components", m.components as f64),
            metric("largest_component", m.largest_component as f64),
            metric("density", m.density),
            metric("avg_degree", m.avg_degree),
            metric("isolated_pct", m.isolated_pct),
            metric(
                "functional_conflicts",
                violations
                    .iter()
                    .filter(|v| v.code == "KG-FUNCTIONAL")
                    .count() as f64,
            ),
            metric("review_pairs", review_count as f64),
        ]);
        let mut by_code: BTreeMap<&str, u64> = CODES.iter().map(|c| (*c, 0)).collect();
        for v in &violations {
            *by_code.entry(v.code).or_default() += 1;
        }
        for code in CODES {
            let count = *by_code.get(code).unwrap_or(&0);
            metrics_rows.push(metric(&format!("violations_by_code.{code}"), count as f64));
        }
        for v in &violations {
            violation_rows.push(violation_row(name, v, scanned, lang));
        }
        let state = load_state(&kv, name)?;
        let mut pairs = state.review.clone();
        pairs.sort_by(|x, y| {
            y.score
                .total_cmp(&x.score)
                .then(x.a.cmp(&y.a))
                .then(x.b.cmp(&y.b))
        });
        for p in pairs {
            review_rows.push(review_row(name, &p.a, &p.b, p.score, scanned, lang));
        }
    }
    let mut rows = Vec::new();
    if kind == "metrics" || kind == "all" {
        rows.extend(metrics_rows);
    }
    if kind == "violations" || kind == "all" {
        rows.extend(violation_rows);
    }
    if kind == "review" || kind == "all" {
        rows.extend(review_rows);
    }
    rows.truncate(top);
    let n = rows.len() as u64;
    let mut out = Outcome::new(ctx.verbosity);
    crate::engine::admin::rows(&mut out, CHECK_COLUMNS, rows);
    Ok(out
        .count("rows", n)
        .count("violations", total_violations)
        .summary("summary.check_graph", &[("count", n.to_string())]))
}

/// `SHOW ONTOLOGY [ON c]`: the static, versioned ontology catalog.
pub(crate) fn show_ontology(ctx: &Ctx<'_>, coll: Option<&str>) -> Result<Outcome, DbError> {
    let kv = kv::read(&ctx.engine.db)?;
    if let Some(c) = coll {
        records::collection(&kv, c)?;
    }
    let rows = ontology::show_rows();
    let n = rows.len() as u64;
    let mut out = Outcome::new(ctx.verbosity);
    crate::engine::admin::rows(
        &mut out,
        &[
            "kind",
            "name",
            "from",
            "to",
            "cardinality",
            "flags",
            "version",
        ],
        rows,
    );
    Ok(out
        .count("rows", n)
        .summary("summary.show_ontology", &[("count", n.to_string())]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::kg::ontology::{VEdge, VGraph, VNode, validate_graph};
    use serde_json::json as j;

    fn node(id: &str, label: &str, props: Value) -> VNode {
        VNode {
            id: id.into(),
            labels: vec![label.into()],
            props: props.as_object().cloned().unwrap_or_default(),
        }
    }

    fn concept(id: &str, key: &str) -> VNode {
        node(
            id,
            "Concept",
            j!({"key": key, "surface": key, "kind": "term"}),
        )
    }

    fn edge(from: &str, rel: &str, to: &str, props: Value) -> VEdge {
        VEdge {
            rel: rel.into(),
            from: from.into(),
            to: to.into(),
            props: props.as_object().cloned().unwrap_or_default(),
        }
    }

    // @id TEST-UNIT-kg-060 @fr FR-139 @type UNIT
    #[test]
    fn validator_detects_domain_range_cardinality_functional_acyclic_and_datatype() {
        let g = VGraph {
            nodes: vec![
                node("self", "Record", j!({})),
                concept("a", "alpha"),
                concept("b", "beta"),
                node("e", "Entity", j!({"key": "x"})),
                node("l1", "Language", j!({"code": "pt-BR"})),
                node("l2", "Language", j!({"code": "en-US"})),
            ],
            edges: vec![
                edge("self", "MENTIONS", "e", j!({"count": 1, "first": 0})),
                edge("self", "IN_LANGUAGE", "l1", j!({})),
                edge("self", "IN_LANGUAGE", "l2", j!({})),
                edge("a", "IS_A", "b", j!({"pattern": "p", "confidence": 1.0})),
                edge("b", "IS_A", "a", j!({"pattern": "p", "confidence": "x"})),
            ],
        };
        let got: BTreeSet<&str> = validate_graph(&g).into_iter().map(|v| v.code).collect();
        for code in [
            "KG-RANGE",
            "KG-CARD",
            "KG-FUNCTIONAL",
            "KG-ACYCLIC",
            "KG-DATATYPE",
        ] {
            assert!(got.contains(code), "{code} missing in {got:?}");
        }
    }

    // @id TEST-UNIT-kg-061 @fr FR-139 @type UNIT
    #[test]
    fn metrics_match_a_small_known_graph() {
        let nodes: BTreeSet<u64> = [1, 2, 3, 4].into_iter().collect();
        let edges = [(1, 2), (2, 3)];
        let m = metrics_of(&nodes, &edges);
        assert_eq!(m.nodes, 4);
        assert_eq!(m.edges, 2);
        assert_eq!(m.components, 2);
        assert_eq!(m.largest_component, 3);
        assert_eq!(m.density, 0.1667);
        assert_eq!(m.avg_degree, 1.0);
        assert_eq!(m.isolated_pct, 25.0);
        // Empty graph is safe.
        let empty = metrics_of(&BTreeSet::new(), &[]);
        assert_eq!((empty.nodes, empty.edges, empty.components), (0, 0, 0));
    }
}
