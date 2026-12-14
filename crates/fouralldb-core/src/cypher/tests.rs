// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::ast::Clause;
use super::mem::MemGraph;
use super::*;
use serde_json::json;

fn params(v: Value) -> Params {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A graph with one anchor per record; returns (graph, anchor ids).
fn graph_with_anchors(owners: &[Uuid]) -> (MemGraph, Vec<u64>) {
    let mut g = MemGraph::default();
    let ids = owners.iter().map(|o| g.add_anchor(*o, "books")).collect();
    (g, ids)
}

fn write(
    g: &mut MemGraph,
    anchor: u64,
    owner: Uuid,
    src: &str,
    p: Value,
) -> Result<GraphDelta, CypherError> {
    let st = parse(src, Mode::Write)?;
    let d = st.run_write(g, anchor, owner, &params(p), &Limits::default())?;
    g.apply(&d);
    Ok(d)
}

fn read(g: &MemGraph, src: &str) -> Table {
    parse(src, Mode::Read)
        .unwrap()
        .run_read(g, None, &Params::new(), &Limits::default())
        .unwrap()
}

// @id TEST-UNIT-cy-020 @fr FR-16 @type UNIT
#[test]
fn the_supported_subset_parses() {
    let write_ok = [
        "SET self:Book",
        "SET self:Book:Novel, self.title = 'Dune', self += {year: 1965}",
        "MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a)",
        "MATCH (a:Author) WHERE a.name STARTS WITH 'F' AND NOT a.dead CREATE (self)-[:CITES {page: 3}]->(a)",
        "MATCH (x:Tag {name: $t}) WITH x CREATE (self)-[:TAGGED]->(x)",
        "OPTIONAL MATCH (s:Series) WHERE s.name = 'Dune' CREATE (self)-[:PART_OF]->(:Series {name: 'Dune'})",
        "CREATE (self)<-[:REVIEWS]-(:Review {stars: 5, tags: ['a', 'b'], meta: {x: null}})",
        "MATCH (a)-[r:KNOWS*1..3]-(b) WHERE id(a) <> id(b) AND b.age >= 18 OR b.age IS NULL CREATE (self)-[:SEES]->(b)",
    ];
    for s in write_ok {
        parse(s, Mode::Write).unwrap_or_else(|e| panic!("{s}: {e:?}"));
    }
    let read_ok = [
        "MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) ORDER BY a.name",
        "MATCH (n) RETURN DISTINCT labels(n) AS l SKIP 1 LIMIT 2",
        "MATCH (n:Book) WITH n.year AS y, count(*) AS c WHERE c > 1 RETURN y, c ORDER BY c DESC, y",
        "MATCH (n) WHERE n.title CONTAINS 'un' OR n.title ENDS WITH 'e' RETURN toLower(n.title), size(n.tags), n.x % 2 + 1 * -3",
        "match (n:Book) return collect(n.title), min(n.year), max(n.year), sum(n.year), avg(n.year)",
    ];
    for s in read_ok {
        parse(s, Mode::Read).unwrap_or_else(|e| panic!("{s}: {e:?}"));
    }
}

// @id TEST-UNIT-cy-021 @fr FR-18 @surface UC-03-EXCEPTION-5C @type UNIT
#[test]
fn write_statement_without_self_is_rejected() {
    let e = parse("MERGE (a:Author {name: 'X'})", Mode::Write).unwrap_err();
    assert_eq!(e.code, codes::NO_SELF);
    // `myself` or a string containing self do not count.
    assert_eq!(
        parse("MERGE (myself:A {n: 'self'})", Mode::Write)
            .unwrap_err()
            .code,
        codes::NO_SELF
    );
    assert!(parse("MATCH (a:A) CREATE (a)-[:R]->(self)", Mode::Write).is_ok());
}

// @id TEST-UNIT-cy-022 @fr FR-19 @surface UC-03-EXCEPTION-5B @type UNIT
#[test]
fn features_outside_the_subset_are_named_in_the_error() {
    for (src, feature) in [
        ("MATCH (n) DELETE n SET self:X", "DELETE"),
        ("MATCH (n) DETACH DELETE n SET self:X", "DETACH"),
        ("REMOVE self:Book", "REMOVE"),
        ("CALL db.labels() SET self:X", "CALL"),
        ("UNWIND [1,2] AS x SET self:X", "UNWIND"),
        ("FOREACH (x IN [1] | SET self:X)", "FOREACH"),
        ("LOAD CSV FROM 'f' AS l SET self:X", "LOAD"),
        ("SET self:X RETURN self", "RETURN"),
        ("MERGE (self)-[:R]->(a:A) ON CREATE SET a.x = 1", "ON"),
    ] {
        let e = parse(src, Mode::Write).unwrap_err();
        assert_eq!(e.code, codes::UNSUPPORTED, "{src}");
        assert!(e.detail.contains(feature), "{src}: {}", e.detail);
    }
    let e = parse("MATCH p = (a)-->(b) RETURN p", Mode::Read).unwrap_err();
    assert_eq!(e.code, codes::UNSUPPORTED);
    let e = parse("MATCH (a) RETURN a UNION MATCH (b) RETURN b", Mode::Read).unwrap_err();
    assert_eq!(e.code, codes::UNSUPPORTED);
}

// @id TEST-UNIT-cy-023 @fr FR-52 @surface UC-03-EXCEPTION-5A @type UNIT
#[test]
fn syntax_errors_point_at_the_offending_token() {
    let src = "CREATE (self)-[:X->(n)";
    let e = parse(src, Mode::Write).unwrap_err();
    assert_eq!(e.code, codes::SYNTAX);
    assert_eq!(&src[e.offset..e.offset + e.len], "->");
    let src2 = "SET self:Book\nMERGE (a:Author {name: 'X')";
    let e2 = parse(src2, Mode::Write).unwrap_err();
    assert_eq!(e2.code, codes::SYNTAX);
    assert_eq!(&src2[e2.offset..e2.offset + e2.len], ")");
    let e3 = parse("SET self:Book 'unterminated", Mode::Write).unwrap_err();
    assert_eq!(e3.code, codes::SYNTAX);
}

// @id TEST-UNIT-cy-024 @fr FR-21 @surface UC-06-EXCEPTION-1C @type UNIT
#[test]
fn variable_length_paths_need_an_upper_bound_within_the_limit() {
    let lim = Limits::default();
    let g = MemGraph::default();
    for bad in [
        "MATCH (a)-[*]->(b) RETURN b",
        "MATCH (a)-[*2..]->(b) RETURN b",
        "MATCH (a)-[*1..11]->(b) RETURN b",
    ] {
        let r = parse(bad, Mode::Read).and_then(|s| s.run_read(&g, None, &Params::new(), &lim));
        assert_eq!(r.unwrap_err().code, codes::HOPS, "{bad}");
    }
    let ok = parse("MATCH (a)-[*1..10]->(b) RETURN b", Mode::Read).unwrap();
    assert!(ok.run_read(&g, None, &Params::new(), &lim).is_ok());
}

// @id TEST-UNIT-cy-025 @surface UC-11-EXCEPTION-1A @type UNIT
#[test]
fn write_clauses_are_rejected_in_read_queries() {
    for src in [
        "CREATE (n:X) RETURN n",
        "MATCH (n) SET n.x = 1 RETURN n",
        "MERGE (n:X) RETURN n",
    ] {
        assert_eq!(
            parse(src, Mode::Read).unwrap_err().code,
            codes::READONLY,
            "{src}"
        );
    }
}

// @id TEST-UNIT-cy-026 @fr FR-43 @type UNIT
#[test]
fn parameters_are_values_never_code() {
    let owner = crate::id::new_id();
    let (mut g, a) = graph_with_anchors(&[owner]);
    let evil = "x'}) DETACH DELETE n //";
    write(
        &mut g,
        a[0],
        owner,
        "MERGE (t:Tag {name: $n}) CREATE (self)-[:TAGGED]->(t)",
        json!({"n": evil}),
    )
    .unwrap();
    let t = read(&g, "MATCH (t:Tag) RETURN t.name");
    assert_eq!(t.rows, vec![vec![json!(evil)]]);
    let missing = parse("SET self.x = $nope", Mode::Write).unwrap().run_write(
        &g,
        a[0],
        owner,
        &Params::new(),
        &Limits::default(),
    );
    assert_eq!(missing.unwrap_err().code, codes::PARAM);
}

// @id TEST-INT-insert-001 @fr FR-17 @fr FR-20 @type INTEGRATION
// @id TEST-INT-insert-006 @surface UC-03-EXCEPTION-6B @type INTEGRATION
#[test]
fn created_elements_are_owned_and_merge_found_nodes_stay_shared() {
    let (r1, r2) = (crate::id::new_id(), crate::id::new_id());
    let (mut g, a) = graph_with_anchors(&[r1, r2]);
    let d1 = write(
        &mut g,
        a[0],
        r1,
        "SET self:Book MERGE (au:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(au)",
        json!({}),
    )
    .unwrap();
    assert_eq!(d1.created_nodes.len(), 1);
    assert_eq!(d1.created_rels.len(), 1);
    assert!(d1.created_nodes.values().all(|n| n.owner == Some(r1)));
    assert!(d1.created_rels.values().all(|r| r.owner == Some(r1)));
    assert!(g.node(a[0]).unwrap().labels.contains(&"Book".to_owned()));
    // FR-20 / TEST-INT-insert-006: second record merges the same author: no new node, author keeps its owner.
    let d2 = write(
        &mut g,
        a[1],
        r2,
        "MERGE (au:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(au)",
        json!({}),
    )
    .unwrap();
    assert_eq!(d2.created_nodes.len(), 0);
    assert_eq!(d2.created_rels.len(), 1);
    assert_eq!(
        read(&g, "MATCH (a:Author) RETURN count(a)").rows,
        vec![vec![json!(1)]]
    );
    let author = g.nodes_with_label("Author")[0];
    assert_eq!(g.node(author).unwrap().owner, Some(r1));
}

// @id TEST-INT-insert-007 @fr FR-19 @surface UC-03-EXCEPTION-6A @type INTEGRATION
#[test]
fn changing_another_records_element_is_refused() {
    let (r1, r2) = (crate::id::new_id(), crate::id::new_id());
    let (mut g, a) = graph_with_anchors(&[r1, r2]);
    write(
        &mut g,
        a[0],
        r1,
        "CREATE (self)-[:WRITTEN_BY]->(:Author {name: 'X'})",
        json!({}),
    )
    .unwrap();
    let e = write(
        &mut g,
        a[1],
        r2,
        "MATCH (au:Author) SET au.x = 1, self:Book",
        json!({}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::OWNERSHIP);
    let e = write(
        &mut g,
        a[1],
        r2,
        "MATCH (other:Record) WHERE id(other) <> id(self) SET other:Hacked",
        json!({}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::OWNERSHIP);
    // Reading and linking to it is allowed.
    write(
        &mut g,
        a[1],
        r2,
        "MATCH (au:Author {name: 'X'}) CREATE (self)-[:CITES]->(au)",
        json!({}),
    )
    .unwrap();
}

// @id TEST-INT-insert-008 @fr FR-22 @surface UC-03-EXCEPTION-6C @type INTEGRATION
#[test]
fn creating_more_elements_than_the_limit_fails_without_partial_output() {
    let owner = crate::id::new_id();
    let (mut g, a) = graph_with_anchors(&[owner]);
    for i in 0..20 {
        let id = g.add_node(&["N"], json!({"i": i}), None);
        let _ = id;
    }
    let st = parse("MATCH (n:N) CREATE (self)-[:R]->(n)", Mode::Write).unwrap();
    let lim = Limits {
        max_creates: 10,
        ..Limits::default()
    };
    assert_eq!(
        st.run_write(&g, a[0], owner, &Params::new(), &lim)
            .unwrap_err()
            .code,
        codes::LIMIT
    );
    let ok = st
        .run_write(&g, a[0], owner, &Params::new(), &Limits::default())
        .unwrap();
    assert_eq!(ok.created_rels.len(), 20);
    g.apply(&ok);
}

// @id TEST-INT-cy-049 @fr FR-21 @surface UC-11-MAIN @type INTEGRATION
#[test]
fn read_queries_aggregate_order_skip_and_limit() {
    let mut g = MemGraph::default();
    let a1 = g.add_node(&["Author"], json!({"name": "Ann"}), None);
    let a2 = g.add_node(&["Author"], json!({"name": "Bob"}), None);
    for (t, y, au) in [("B1", 1960, a1), ("B2", 1970, a1), ("B3", 1980, a2)] {
        let b = g.add_node(&["Book"], json!({"title": t, "year": y}), None);
        g.add_rel(b, au, "WRITTEN_BY", json!({}), None);
    }
    let t = read(
        &g,
        "MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name AS author, count(b) AS n ORDER BY n DESC",
    );
    assert_eq!(t.columns, vec!["author", "n"]);
    assert_eq!(
        t.rows,
        vec![vec![json!("Ann"), json!(2)], vec![json!("Bob"), json!(1)]]
    );
    let t = read(
        &g,
        "MATCH (b:Book) RETURN b.title ORDER BY b.year DESC SKIP 1 LIMIT 1",
    );
    assert_eq!(t.rows, vec![vec![json!("B2")]]);
    let t = read(
        &g,
        "MATCH (b:Book) RETURN min(b.year), max(b.year), sum(b.year), avg(b.year), collect(b.title)",
    );
    assert_eq!(
        t.rows[0][0..4],
        [json!(1960), json!(1980), json!(5910), json!(1970.0)]
    );
    assert_eq!(t.rows[0][4].as_array().unwrap().len(), 3);
    let t = read(
        &g,
        "MATCH (a:Author) OPTIONAL MATCH (a)<-[:REVIEWS]-(r) RETURN a.name, r ORDER BY a.name",
    );
    assert_eq!(
        t.rows,
        vec![
            vec![json!("Ann"), Value::Null],
            vec![json!("Bob"), Value::Null]
        ]
    );
    let t = read(
        &g,
        "MATCH (b:Book) WITH b.year > 1965 AS recent, count(*) AS c RETURN recent, c ORDER BY recent",
    );
    assert_eq!(
        t.rows,
        vec![vec![json!(false), json!(1)], vec![json!(true), json!(2)]]
    );
}

// @id TEST-INT-cy-050 @fr FR-21 @type INTEGRATION
#[test]
fn variable_length_paths_stop_at_their_bound() {
    let mut g = MemGraph::default();
    let ids: Vec<u64> = (0..15)
        .map(|i| g.add_node(&["C"], json!({"i": i}), None))
        .collect();
    for w in ids.windows(2) {
        g.add_rel(w[0], w[1], "NEXT", json!({}), None);
    }
    let t = read(
        &g,
        "MATCH (s:C {i: 0})-[:NEXT*1..10]->(e) RETURN max(e.i), count(e)",
    );
    assert_eq!(t.rows, vec![vec![json!(10), json!(10)]]);
    let t = read(
        &g,
        "MATCH (s:C {i: 0})-[:NEXT*2..3]->(e) RETURN e.i ORDER BY e.i",
    );
    assert_eq!(t.rows, vec![vec![json!(2)], vec![json!(3)]]);
}

#[test]
fn graph_match_binds_self_to_the_candidate_anchor() {
    let (r1, r2) = (crate::id::new_id(), crate::id::new_id());
    let (mut g, a) = graph_with_anchors(&[r1, r2]);
    write(
        &mut g,
        a[0],
        r1,
        "MERGE (au:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(au)",
        json!({}),
    )
    .unwrap();
    write(
        &mut g,
        a[1],
        r2,
        "MERGE (au:Author {name: 'Other'}) CREATE (self)-[:WRITTEN_BY]->(au)",
        json!({}),
    )
    .unwrap();
    let st = parse(
        "MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'}) RETURN 1 LIMIT 1",
        Mode::Read,
    )
    .unwrap();
    let hit = |n| {
        !st.run_read(&g, Some(n), &Params::new(), &Limits::default())
            .unwrap()
            .rows
            .is_empty()
    };
    assert!(hit(a[0]));
    assert!(!hit(a[1]));
}

#[test]
fn runaway_matching_hits_the_step_budget() {
    let mut g = MemGraph::default();
    let ids: Vec<u64> = (0..40)
        .map(|_| g.add_node(&["K"], json!({}), None))
        .collect();
    for &x in &ids {
        for &y in &ids {
            if x != y {
                g.add_rel(x, y, "E", json!({}), None);
            }
        }
    }
    let st = parse("MATCH (a)-[*1..10]->(b) RETURN count(b)", Mode::Read).unwrap();
    let lim = Limits {
        max_steps: 100_000,
        ..Limits::default()
    };
    assert_eq!(
        st.run_read(&g, None, &Params::new(), &lim)
            .unwrap_err()
            .code,
        codes::TIMEOUT
    );
}

// --- Graph first class: DELETE/DETACH DELETE/REMOVE in Mode::Graph (FR-72/FR-73; ADR-0014) ---

// @id TEST-UNIT-cypher-free-100 @fr FR-73 @type UNIT
#[test]
fn graph_mode_parses_delete_detach_delete_and_remove() {
    let s = parse("DELETE n", Mode::Graph).unwrap();
    assert_eq!(
        s.query.clauses,
        vec![Clause::Delete {
            var: "n".into(),
            detach: false,
            at: 0
        }]
    );
    let s = parse("DETACH DELETE n", Mode::Graph).unwrap();
    assert_eq!(
        s.query.clauses,
        vec![Clause::Delete {
            var: "n".into(),
            detach: true,
            at: 0
        }]
    );
    let s = parse("REMOVE n.old, n:Tag", Mode::Graph).unwrap();
    match &s.query.clauses[0] {
        Clause::Remove {
            var, props, labels, ..
        } => {
            assert_eq!(var, "n");
            assert_eq!(props, &["old".to_owned()][..]);
            assert_eq!(labels, &["Tag".to_owned()][..]);
        }
        other => panic!("expected remove, got {other:?}"),
    }
}

// @id TEST-UNIT-cypher-free-101 @fr FR-73 @type UNIT
#[test]
fn write_and_read_modes_still_reject_delete_and_remove() {
    for mode in [Mode::Write, Mode::Read] {
        let e = parse("MATCH (n) DELETE n", mode).unwrap_err();
        assert_eq!(e.code, codes::UNSUPPORTED, "{mode:?}: {e:?}");
        let e = parse("MATCH (n) REMOVE n.x", mode).unwrap_err();
        assert_eq!(e.code, codes::UNSUPPORTED, "{mode:?}: {e:?}");
    }
}

// @id TEST-UNIT-cypher-free-102 @fr FR-73 @type UNIT
#[test]
fn graph_mode_rejects_return() {
    let e = parse("MATCH (n) DELETE n RETURN 1", Mode::Graph).unwrap_err();
    assert_eq!(e.code, codes::UNSUPPORTED);
}

// @id TEST-UNIT-cypher-free-103 @fr FR-72 @fr FR-73 @type UNIT
#[test]
fn graph_write_deletes_a_free_node_and_its_relationships() {
    let mut g = MemGraph::default();
    let free = g.add_node(&["Tag"], json!({"name": "old"}), None);
    let owner = crate::id::new_id();
    let anchor = g.add_anchor(owner, "books");
    let rel = g.add_rel(anchor, free, "LINKS", json!({}), Some(owner));
    // MATCH (n) would also bind the anchor; the label scopes the delete (justified in diff).
    let st = parse("MATCH (n:Tag) DETACH DELETE n", Mode::Graph).unwrap();
    let d = st
        .run_graph(&g, &params(json!({})), &Limits::default())
        .unwrap();
    assert!(d.deleted_nodes.contains(&free), "free node deleted");
    assert!(
        d.deleted_rels.contains(&rel),
        "incident rel deleted with DETACH"
    );
    assert!(!d.deleted_nodes.contains(&anchor), "anchor untouched");
}

// @id TEST-UNIT-cypher-free-104 @fr FR-73 @type UNIT
#[test]
fn delete_without_detach_rejects_a_node_with_relationships() {
    let mut g = MemGraph::default();
    let a = g.add_node(&[], json!({}), None);
    let b = g.add_node(&[], json!({}), None);
    let _rel = g.add_rel(a, b, "E", json!({}), None);
    let st = parse("MATCH (n) DELETE n", Mode::Graph).unwrap();
    let e = st
        .run_graph(&g, &params(json!({})), &Limits::default())
        .unwrap_err();
    assert_eq!(e.code, codes::SYNTAX, "plain DELETE keeps relationships");
}

// @id TEST-INT-cy-100 @fr FR-21 @surface UC-11-MAIN @type INTEGRATION
// Regression for finding a01: ORDER BY on an aggregate expression (not only its alias) must sort.
#[test]
fn order_by_an_aggregate_expression_sorts_in_both_directions() {
    let mut g = MemGraph::default();
    let hub = |g: &mut MemGraph, name: &str, n: usize| {
        let c = g.add_node(&["Concept"], json!({ "name": name }), None);
        for i in 0..n {
            let a = g.add_node(&["Claim"], json!({ "i": i }), None);
            g.add_rel(a, c, "ABOUT", json!({}), None);
        }
    };
    for (name, n) in [("c", 5), ("a", 2), ("e", 7), ("b", 1), ("d", 5)] {
        hub(&mut g, name, n);
    }
    let names = |q: &str| -> Vec<serde_json::Value> {
        read(&g, q).rows.into_iter().map(|r| r[1].clone()).collect()
    };
    let desc = names(
        "MATCH (a:Claim)-[:ABOUT]->(c:Concept) RETURN c.name, count(a) ORDER BY count(a) DESC",
    );
    assert_eq!(desc, vec![json!(7), json!(5), json!(5), json!(2), json!(1)]);
    let asc = names(
        "MATCH (a:Claim)-[:ABOUT]->(c:Concept) RETURN c.name, count(a) ORDER BY count(a) ASC",
    );
    assert_eq!(asc, vec![json!(1), json!(2), json!(5), json!(5), json!(7)]);
    let aliased = names(
        "MATCH (a:Claim)-[:ABOUT]->(c:Concept) RETURN c.name, count(a) AS n ORDER BY n DESC LIMIT 2",
    );
    assert_eq!(aliased, vec![json!(7), json!(5)]);
}

/// A graph that must not be walked node by node.
struct NoScan(MemGraph);

impl GraphSource for NoScan {
    fn node(&self, id: u64) -> Option<NodeData> {
        self.0.node(id)
    }
    fn rel(&self, id: u64) -> Option<RelData> {
        self.0.rel(id)
    }
    fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        self.0.nodes_with_label(label)
    }
    fn all_nodes(&self) -> Vec<u64> {
        panic!("a MATCH by id() scanned every node")
    }
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64> {
        self.0.rels_of(node, dir)
    }
    fn next_ids(&self) -> (u64, u64) {
        self.0.next_ids()
    }
}

// @id TEST-PERF-cy-090 @fr NFR-02 @type PERF
// Why: restoring or importing links matches by id(); a scan per link makes it quadratic.
#[test]
fn match_by_id_goes_straight_to_the_node() {
    let (g, a) = graph_with_anchors(&[crate::id::new_id(), crate::id::new_id()]);
    let g = NoScan(g);
    let run = |src: &str, id: Value| {
        parse(src, Mode::Read)
            .unwrap()
            .run_read(&g, None, &params(json!({ "i": id })), &Limits::default())
            .unwrap()
            .rows
    };
    let found = run(
        "MATCH (n) WHERE id(n) = $i AND n.collection = 'books' RETURN id(n)",
        json!(a[1]),
    );
    assert_eq!(found, vec![vec![json!(a[1])]]);
    assert!(run("MATCH (n) WHERE $i = id(n) RETURN id(n)", json!(9999)).is_empty());
    assert!(
        run(
            "MATCH (n) WHERE id(n) = $i AND n.collection = 'films' RETURN id(n)",
            json!(a[0])
        )
        .is_empty()
    );
}
