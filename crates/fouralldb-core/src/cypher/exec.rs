// SPDX-License-Identifier: AGPL-3.0-only
//! Executor: pattern matching over a [`GraphSource`] plus an overlay of pending writes.

use super::ast::*;
use super::{
    CypherError, Dir, GraphDelta, GraphSource, Limits, Mode, NodeData, Params, RelData, Statement,
    Table, Uuid, codes,
};
use serde_json::{Map, Number, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

crate::flag::flag_enum! {
    /// `DISTINCT` in a projection or aggregate.
    enum Distinct { /** All rows. */ All, /** Duplicates dropped. */ Unique }
}
crate::flag::flag_enum! {
    /// `count(*)`-style aggregate over whole rows.
    enum CountAll { /** An argument is given. */ No, /** `*`. */ Yes }
}
crate::flag::flag_enum! {
    /// `DETACH DELETE` takes the node's relationships along.
    enum Detach { /** Plain DELETE. */ Plain, /** DETACH DELETE. */ Detach }
}

type R<T> = Result<T, CypherError>;

/// Labels and relationship types reserved for 4alldb (FR-61).
const RESERVED_LABELS: [&str; 1] = ["Record"];
const RESERVED_TYPES: [&str; 5] = [
    "HAS_BINARY",
    "OF_TYPE",
    "REFERS_TO",
    "LINKS_TO",
    "IN_LANGUAGE",
];

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Null,
    J(Value),
    Node(u64),
    Rel(u64),
    Rels(Vec<u64>),
}

type Row = BTreeMap<String, Val>;

struct Overlay<'a> {
    base: &'a dyn GraphSource,
    nodes: BTreeMap<u64, NodeData>,
    rels: BTreeMap<u64, RelData>,
    created_n: BTreeSet<u64>,
    created_r: BTreeSet<u64>,
    dirty_n: BTreeSet<u64>,
    dirty_r: BTreeSet<u64>,
    out_new: HashMap<u64, Vec<u64>>,
    in_new: HashMap<u64, Vec<u64>>,
    deleted_n: BTreeSet<u64>,
    deleted_r: BTreeSet<u64>,
    next_n: u64,
    next_r: u64,
}

impl<'a> Overlay<'a> {
    fn new(base: &'a dyn GraphSource) -> Self {
        let (next_n, next_r) = base.next_ids();
        Overlay {
            base,
            nodes: BTreeMap::new(),
            rels: BTreeMap::new(),
            created_n: BTreeSet::new(),
            created_r: BTreeSet::new(),
            dirty_n: BTreeSet::new(),
            dirty_r: BTreeSet::new(),
            out_new: HashMap::new(),
            deleted_n: BTreeSet::new(),
            deleted_r: BTreeSet::new(),
            in_new: HashMap::new(),
            next_n,
            next_r,
        }
    }
    fn node(&self, id: u64) -> Option<NodeData> {
        if self.deleted_n.contains(&id) {
            return None;
        }
        self.nodes.get(&id).cloned().or_else(|| self.base.node(id))
    }
    fn rel(&self, id: u64) -> Option<RelData> {
        if self.deleted_r.contains(&id) {
            return None;
        }
        self.rels.get(&id).cloned().or_else(|| self.base.rel(id))
    }
    fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        let mut s: BTreeSet<u64> = self.base.nodes_with_label(label).into_iter().collect();
        s.extend(
            self.nodes
                .iter()
                .filter(|(_, n)| n.labels.iter().any(|l| l == label))
                .map(|(i, _)| *i),
        );
        s.retain(|i| !self.deleted_n.contains(i));
        s.into_iter().collect()
    }
    fn all_nodes(&self) -> Vec<u64> {
        let mut v = self.base.all_nodes();
        v.extend(self.created_n.iter().copied());
        v.retain(|i| !self.deleted_n.contains(i));
        v
    }
    fn rels_of(&self, node: u64, dir: Dir) -> Vec<u64> {
        let mut v = self.base.rels_of(node, dir);
        let extra = match dir {
            Dir::Out => self.out_new.get(&node),
            Dir::In => self.in_new.get(&node),
        };
        if let Some(e) = extra {
            v.extend(e.iter().copied());
        }
        v.retain(|r| !self.deleted_r.contains(r));
        v
    }
}

struct Ctx<'a> {
    g: Overlay<'a>,
    params: &'a Params,
    lim: &'a Limits,
    steps: u64,
    owner: Option<Uuid>,
    /// Non-optional MATCH clauses that found nothing for some input row (a02).
    unmatched: usize,
    /// `(var, id)` when the running MATCH requires `id(var) = id`: its only candidate.
    seed: Option<(String, u64)>,
}

/// `(var, value)` of an `id(var) = value` term that every kept row must satisfy.
fn id_equality(e: &Expr) -> Option<(&str, &Expr)> {
    let Expr::Bin(op, a, b) = e else {
        return None;
    };
    match op {
        BinOp::And => id_equality(a).or_else(|| id_equality(b)),
        BinOp::Eq => [(a, b), (b, a)].into_iter().find_map(|(call, value)| {
            let Expr::Call { name, args, .. } = call.as_ref() else {
                return None;
            };
            let [Expr::Var(v)] = args.as_slice() else {
                return None;
            };
            (name == "id" && matches!(value.as_ref(), Expr::Lit(_) | Expr::Param(..)))
                .then(|| (v.as_str(), value.as_ref()))
        }),
        _ => None,
    }
}

/// Rejects variable-length paths without an upper bound or above the limit (FR-21), before any work.
fn check_hops(q: &Query, lim: &Limits) -> R<()> {
    for c in &q.clauses {
        let pats: &[Pattern] = match c {
            Clause::Match { patterns, .. } | Clause::Create(patterns) => patterns,
            Clause::Merge(p) => std::slice::from_ref(p),
            _ => &[],
        };
        for rp in pats.iter().flat_map(|p| &p.rels) {
            if let Some((_, max)) = rp.hops
                && max.is_none_or(|m| m > lim.max_hops)
            {
                return Err(CypherError::new(
                    codes::HOPS,
                    format!(
                        "variable-length path needs an upper bound of at most {}",
                        lim.max_hops
                    ),
                    rp.at,
                    1,
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn run_write(
    st: &Statement,
    g: &dyn GraphSource,
    anchor: u64,
    owner: Uuid,
    params: &Params,
    lim: &Limits,
) -> R<GraphDelta> {
    debug_assert_eq!(st.mode, Mode::Write);
    check_hops(&st.query, lim)?;
    let mut cx = Ctx {
        g: Overlay::new(g),
        params,
        lim,
        steps: 0,
        owner: Some(owner),
        unmatched: 0,
        seed: None,
    };
    let mut rows = vec![Row::from([("self".to_owned(), Val::Node(anchor))])];
    for c in &st.query.clauses {
        rows = cx.clause(c, rows)?.0;
    }
    let unmatched = cx.unmatched;
    let o = cx.g;
    let mut d = GraphDelta {
        unmatched_matches: unmatched,
        ..GraphDelta::default()
    };
    for (id, n) in o.nodes {
        if o.created_n.contains(&id) {
            d.created_nodes.insert(id, n);
        } else if o.dirty_n.contains(&id) {
            d.updated_nodes.insert(id, n);
        }
    }
    for (id, r) in o.rels {
        if o.created_r.contains(&id) {
            d.created_rels.insert(id, r);
        } else if o.dirty_r.contains(&id) {
            d.updated_rels.insert(id, r);
        }
    }
    Ok(d)
}

pub(crate) fn run_read(
    st: &Statement,
    g: &dyn GraphSource,
    self_node: Option<u64>,
    params: &Params,
    lim: &Limits,
) -> R<Table> {
    check_hops(&st.query, lim)?;
    let mut cx = Ctx {
        g: Overlay::new(g),
        params,
        lim,
        steps: 0,
        owner: None,
        unmatched: 0,
        seed: None,
    };
    let mut rows = vec![match self_node {
        Some(n) => Row::from([("self".to_owned(), Val::Node(n))]),
        None => Row::new(),
    }];
    let mut table = Table::default();
    for c in &st.query.clauses {
        let (r, t) = cx.clause(c, rows)?;
        rows = r;
        if let Some(t) = t {
            table = t;
        }
    }
    Ok(table)
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn json_num(f: f64) -> Value {
    Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn key_of(v: &Val) -> String {
    match v {
        Val::Null => "null".into(),
        Val::J(j) => format!("j{j}"),
        Val::Node(n) => format!("n{n}"),
        Val::Rel(r) => format!("r{r}"),
        Val::Rels(v) => format!("p{v:?}"),
    }
}

impl Ctx<'_> {
    fn tick(&mut self) -> R<()> {
        self.steps += 1;
        // Looking at an atomic every step would cost; every 1 024 steps is prompt enough.
        if self.steps.is_multiple_of(1024)
            && self
                .lim
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(CypherError::new(
                codes::TIMEOUT,
                "graph query cancelled",
                0,
                0,
            ));
        }
        if self.steps > self.lim.max_steps {
            return Err(CypherError::new(
                codes::TIMEOUT,
                "graph query exceeded its step budget",
                0,
                0,
            ));
        }
        Ok(())
    }

    fn clause(&mut self, c: &Clause, rows: Vec<Row>) -> R<(Vec<Row>, Option<Table>)> {
        match c {
            Clause::Delete { var, at, .. } | Clause::Remove { var, at, .. } => {
                Err(CypherError::new(
                    codes::SYNTAX,
                    format!("{var}: deletion handled by run_graph"),
                    *at,
                    6,
                ))
            }
            Clause::Match {
                optional,
                patterns,
                filter,
            } => {
                let mut out = Vec::new();
                for row in rows {
                    self.seed = match filter.as_ref().and_then(id_equality) {
                        Some((var, value)) => match self.eval(value, &row)? {
                            Val::J(j) => j.as_u64().map(|id| (var.to_owned(), id)),
                            _ => None,
                        },
                        None => None,
                    };
                    let mut cur = vec![row.clone()];
                    for p in patterns {
                        let mut next = Vec::new();
                        for r in &cur {
                            next.extend(self.match_pattern(p, r)?);
                        }
                        cur = next;
                    }
                    self.seed = None;
                    if let Some(f) = filter {
                        let mut kept = Vec::new();
                        for r in cur {
                            if self.truthy(f, &r)? {
                                kept.push(r);
                            }
                        }
                        cur = kept;
                    }
                    if cur.is_empty() && !*optional {
                        self.unmatched += 1;
                    }
                    if cur.is_empty() && *optional {
                        let mut r = row;
                        for p in patterns {
                            for v in pattern_vars(p) {
                                r.entry(v).or_insert(Val::Null);
                            }
                        }
                        cur.push(r);
                    }
                    out.extend(cur);
                }
                Ok((out, None))
            }
            Clause::With {
                distinct,
                items,
                filter,
            } => {
                let projected = self.project(items, (*distinct).into(), rows)?;
                let mut out = Vec::new();
                for (p, _) in projected {
                    if filter.as_ref().map_or(Ok(true), |f| self.truthy(f, &p))? {
                        out.push(p);
                    }
                }
                Ok((out, None))
            }
            Clause::Create(patterns) => {
                let mut out = Vec::with_capacity(rows.len());
                for mut row in rows {
                    for p in patterns {
                        self.create_pattern(p, &mut row)?;
                    }
                    out.push(row);
                }
                Ok((out, None))
            }
            Clause::Merge(p) => {
                let mut out = Vec::new();
                for mut row in rows {
                    let found = self.match_pattern(p, &row)?;
                    if found.is_empty() {
                        self.create_pattern(p, &mut row)?;
                        out.push(row);
                    } else {
                        out.extend(found);
                    }
                }
                Ok((out, None))
            }
            Clause::Set(items) => {
                for row in &rows {
                    for it in items {
                        self.set_item(it, row)?;
                    }
                }
                Ok((rows, None))
            }
            Clause::Return {
                distinct,
                items,
                order,
                skip,
                limit,
            } => {
                let mut projected = self.project(items, (*distinct).into(), rows)?;
                if !order.is_empty() {
                    let mut keyed = Vec::with_capacity(projected.len());
                    for (p, src) in projected {
                        let mut merged = src.clone();
                        merged.extend(p.clone());
                        let mut ks = Vec::new();
                        for (e, _) in order {
                            // An ORDER BY key equal to a RETURN item reuses its projected value (a01).
                            match items
                                .iter()
                                .find(|i| i.expr == *e)
                                .and_then(|i| p.get(&i.alias))
                            {
                                Some(v) => ks.push(v.clone()),
                                None => ks.push(self.eval(e, &merged)?),
                            }
                        }
                        keyed.push((ks, p, src));
                    }
                    keyed.sort_by(|a, b| {
                        for (i, (_, desc)) in order.iter().enumerate() {
                            let o = cmp_order(&a.0[i], &b.0[i]);
                            let o = if *desc { o.reverse() } else { o };
                            if o != Ordering::Equal {
                                return o;
                            }
                        }
                        Ordering::Equal
                    });
                    projected = keyed.into_iter().map(|(_, p, s)| (p, s)).collect();
                }
                let skip_n = match skip {
                    Some(e) => self.count_arg(e)?,
                    None => 0,
                };
                let limit_n = match limit {
                    Some(e) => self.count_arg(e)?,
                    None => usize::MAX,
                };
                let columns: Vec<String> = items.iter().map(|i| i.alias.clone()).collect();
                let rows_out: Vec<Vec<Value>> = projected
                    .into_iter()
                    .skip(skip_n)
                    .take(limit_n)
                    .map(|(p, _)| {
                        columns
                            .iter()
                            .map(|c| self.to_json(p.get(c).unwrap_or(&Val::Null)))
                            .collect()
                    })
                    .collect();
                Ok((
                    Vec::new(),
                    Some(Table {
                        columns,
                        rows: rows_out,
                    }),
                ))
            }
        }
    }

    fn count_arg(&mut self, e: &Expr) -> R<usize> {
        match self.eval(e, &Row::new())? {
            Val::J(v) => v.as_u64().map(|n| n as usize).ok_or_else(|| {
                CypherError::new(
                    codes::VALUE,
                    "SKIP/LIMIT must be a non-negative integer",
                    0,
                    0,
                )
            }),
            _ => Err(CypherError::new(
                codes::VALUE,
                "SKIP/LIMIT must be a non-negative integer",
                0,
                0,
            )),
        }
    }

    fn project(
        &mut self,
        items: &[Item],
        distinct: Distinct,
        rows: Vec<Row>,
    ) -> R<Vec<(Row, Row)>> {
        let agg = items.iter().any(|i| i.expr.is_aggregate());
        let mut out: Vec<(Row, Row)> = Vec::new();
        if !agg {
            for r in rows {
                let mut p = Row::new();
                for it in items {
                    p.insert(it.alias.clone(), self.eval(&it.expr, &r)?);
                }
                out.push((p, r));
            }
        } else {
            let mut order: Vec<String> = Vec::new();
            let mut groups: HashMap<String, (Row, Vec<Row>)> = HashMap::new();
            for r in rows {
                let mut key_vals = Row::new();
                let mut key = String::new();
                for it in items.iter().filter(|i| !i.expr.is_aggregate()) {
                    let v = self.eval(&it.expr, &r)?;
                    key.push_str(&key_of(&v));
                    key.push('\u{1f}');
                    key_vals.insert(it.alias.clone(), v);
                }
                match groups.get_mut(&key) {
                    Some(g) => g.1.push(r),
                    None => {
                        order.push(key.clone());
                        groups.insert(key, (key_vals, vec![r]));
                    }
                }
            }
            if groups.is_empty() && items.iter().all(|i| i.expr.is_aggregate()) {
                order.push(String::new());
                groups.insert(String::new(), (Row::new(), Vec::new()));
            }
            for k in order {
                let Some((mut p, members)) = groups.remove(&k) else {
                    continue;
                };
                let first = members.first().cloned().unwrap_or_default();
                for it in items.iter().filter(|i| i.expr.is_aggregate()) {
                    let e = self.subst_aggregates(&it.expr, &members)?;
                    p.insert(it.alias.clone(), self.eval(&e, &first)?);
                }
                out.push((p, first));
            }
        }
        if distinct.is_on() {
            let mut seen = HashSet::new();
            out.retain(|(p, _)| {
                seen.insert(p.values().map(key_of).collect::<Vec<_>>().join("\u{1f}"))
            });
        }
        Ok(out)
    }

    fn subst_aggregates(&mut self, e: &Expr, rows: &[Row]) -> R<Expr> {
        Ok(match e {
            Expr::Call {
                name,
                distinct,
                args,
                star,
            } if matches!(
                name.as_str(),
                "count" | "collect" | "min" | "max" | "sum" | "avg"
            ) =>
            {
                Expr::Lit(self.aggregate(
                    name,
                    (*distinct).into(),
                    args.first(),
                    (*star).into(),
                    rows,
                )?)
            }
            Expr::Call {
                name,
                distinct,
                args,
                star,
            } => Expr::Call {
                name: name.clone(),
                distinct: *distinct,
                args: args
                    .iter()
                    .map(|a| self.subst_aggregates(a, rows))
                    .collect::<R<_>>()?,
                star: *star,
            },
            Expr::Bin(op, a, b) => Expr::Bin(
                *op,
                Box::new(self.subst_aggregates(a, rows)?),
                Box::new(self.subst_aggregates(b, rows)?),
            ),
            Expr::Not(a) => Expr::Not(Box::new(self.subst_aggregates(a, rows)?)),
            Expr::Neg(a) => Expr::Neg(Box::new(self.subst_aggregates(a, rows)?)),
            Expr::IsNull(a, n) => Expr::IsNull(Box::new(self.subst_aggregates(a, rows)?), *n),
            Expr::Prop(a, k) => Expr::Prop(Box::new(self.subst_aggregates(a, rows)?), k.clone()),
            Expr::List(v) => Expr::List(
                v.iter()
                    .map(|a| self.subst_aggregates(a, rows))
                    .collect::<R<_>>()?,
            ),
            Expr::Map(v) => Expr::Map(
                v.iter()
                    .map(|(k, a)| Ok((k.clone(), self.subst_aggregates(a, rows)?)))
                    .collect::<R<_>>()?,
            ),
            other => other.clone(),
        })
    }

    fn aggregate(
        &mut self,
        name: &str,
        distinct: Distinct,
        arg: Option<&Expr>,
        star: CountAll,
        rows: &[Row],
    ) -> R<Value> {
        if star.is_on() {
            return Ok(Value::from(rows.len()));
        }
        let Some(arg) = arg else {
            return Err(CypherError::new(
                codes::VALUE,
                format!("{name}() needs an argument"),
                0,
                0,
            ));
        };
        let mut vals = Vec::new();
        let mut seen = HashSet::new();
        for r in rows {
            let v = self.eval(arg, r)?;
            if v == Val::Null || (distinct.is_on() && !seen.insert(key_of(&v))) {
                continue;
            }
            vals.push(v);
        }
        Ok(match name {
            "count" => Value::from(vals.len()),
            "collect" => Value::Array(vals.iter().map(|v| self.to_json(v)).collect()),
            "min" | "max" => {
                let mut best: Option<Val> = None;
                for v in vals {
                    best = Some(match best {
                        None => v,
                        Some(b) => {
                            let o = cmp_order(&v, &b);
                            if (name == "min" && o == Ordering::Less)
                                || (name == "max" && o == Ordering::Greater)
                            {
                                v
                            } else {
                                b
                            }
                        }
                    });
                }
                best.map_or(Value::Null, |v| self.to_json(&v))
            }
            "sum" | "avg" => {
                let nums: Vec<&Value> = vals
                    .iter()
                    .map(|v| match v {
                        Val::J(j) if j.is_number() => Ok(j),
                        _ => Err(CypherError::new(
                            codes::VALUE,
                            format!("{name}() needs numbers"),
                            0,
                            0,
                        )),
                    })
                    .collect::<R<_>>()?;
                if name == "avg" {
                    if nums.is_empty() {
                        Value::Null
                    } else {
                        json_num(
                            nums.iter().filter_map(|v| num(v)).sum::<f64>() / nums.len() as f64,
                        )
                    }
                } else if nums.iter().all(|v| v.is_i64()) {
                    Value::from(
                        nums.iter()
                            .filter_map(|v| v.as_i64())
                            .fold(0i64, i64::saturating_add),
                    )
                } else {
                    json_num(nums.iter().filter_map(|v| num(v)).sum())
                }
            }
            _ => Value::Null,
        })
    }

    fn truthy(&mut self, e: &Expr, row: &Row) -> R<bool> {
        Ok(matches!(self.eval(e, row)?, Val::J(Value::Bool(true))))
    }

    fn eval(&mut self, e: &Expr, row: &Row) -> R<Val> {
        Ok(match e {
            Expr::Lit(v) => from_json(v.clone()),
            Expr::Param(p, at) => match self.params.get(p) {
                Some(v) => from_json(v.clone()),
                None => {
                    return Err(CypherError::new(
                        codes::PARAM,
                        format!("parameter ${p} has no value"),
                        *at,
                        p.len() + 1,
                    ));
                }
            },
            Expr::Var(v) => row.get(v).cloned().unwrap_or(Val::Null),
            Expr::Prop(base, key) => match self.eval(base, row)? {
                Val::Node(id) => self
                    .g
                    .node(id)
                    .and_then(|n| n.props.get(key).cloned())
                    .map_or(Val::Null, from_json),
                Val::Rel(id) => self
                    .g
                    .rel(id)
                    .and_then(|r| r.props.get(key).cloned())
                    .map_or(Val::Null, from_json),
                Val::J(Value::Object(m)) => m.get(key).cloned().map_or(Val::Null, from_json),
                _ => Val::Null,
            },
            Expr::Not(a) => match self.eval(a, row)? {
                Val::J(Value::Bool(b)) => Val::J(Value::Bool(!b)),
                _ => Val::Null,
            },
            Expr::Neg(a) => match self.eval(a, row)? {
                Val::J(v) if v.is_i64() => v
                    .as_i64()
                    .and_then(i64::checked_neg)
                    .map_or(Val::Null, |n| Val::J(Value::from(n))),
                Val::J(v) if v.is_number() => num(&v).map_or(Val::Null, |f| Val::J(json_num(-f))),
                _ => Val::Null,
            },
            Expr::IsNull(a, not) => {
                let is_null = self.eval(a, row)? == Val::Null;
                Val::J(Value::Bool(is_null != *not))
            }
            Expr::List(items) => {
                let mut v = Vec::new();
                for i in items {
                    let x = self.eval(i, row)?;
                    v.push(self.to_json(&x));
                }
                Val::J(Value::Array(v))
            }
            Expr::Map(items) => {
                let mut m = Map::new();
                for (k, i) in items {
                    let x = self.eval(i, row)?;
                    m.insert(k.clone(), self.to_json(&x));
                }
                Val::J(Value::Object(m))
            }
            Expr::Call {
                name,
                args,
                star,
                distinct,
            } => {
                if matches!(
                    name.as_str(),
                    "count" | "collect" | "min" | "max" | "sum" | "avg"
                ) {
                    let rows = [row.clone()];
                    return Ok(from_json(self.aggregate(
                        name,
                        (*distinct).into(),
                        args.first(),
                        (*star).into(),
                        &rows,
                    )?));
                }
                let a = match args.first() {
                    Some(x) => self.eval(x, row)?,
                    None => Val::Null,
                };
                match (name.as_str(), a) {
                    ("id", Val::Node(n) | Val::Rel(n)) => Val::J(Value::from(n)),
                    ("labels", Val::Node(n)) => Val::J(Value::from(
                        self.g.node(n).map(|d| d.labels).unwrap_or_default(),
                    )),
                    ("type", Val::Rel(r)) => self
                        .g
                        .rel(r)
                        .map_or(Val::Null, |d| Val::J(Value::from(d.rel_type))),
                    ("size", Val::J(Value::Array(v))) => Val::J(Value::from(v.len())),
                    ("size", Val::J(Value::String(s))) => Val::J(Value::from(s.chars().count())),
                    ("size", Val::Rels(v)) => Val::J(Value::from(v.len())),
                    ("tolower", Val::J(Value::String(s))) => {
                        Val::J(Value::String(s.to_lowercase()))
                    }
                    ("toupper", Val::J(Value::String(s))) => {
                        Val::J(Value::String(s.to_uppercase()))
                    }
                    _ => Val::Null,
                }
            }
            Expr::Bin(op, a, b) => {
                let x = self.eval(a, row)?;
                // Short-circuit-free three-valued logic.
                let y = self.eval(b, row)?;
                binop(*op, x, y)
            }
        })
    }

    fn node_ok(&mut self, id: u64, np: &NodePat, row: &Row) -> R<bool> {
        let Some(n) = self.g.node(id) else {
            return Ok(false);
        };
        if !np.labels.iter().all(|l| n.labels.contains(l)) {
            return Ok(false);
        }
        for (k, e) in &np.props {
            let want = self.eval(e, row)?;
            let have = n.props.get(k).cloned().map_or(Val::Null, from_json);
            if binop(BinOp::Eq, have, want) != Val::J(Value::Bool(true)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn rel_ok(&mut self, id: u64, rp: &RelPat, row: &Row) -> R<Option<RelData>> {
        let Some(r) = self.g.rel(id) else {
            return Ok(None);
        };
        if !rp.types.is_empty() && !rp.types.contains(&r.rel_type) {
            return Ok(None);
        }
        for (k, e) in &rp.props {
            let want = self.eval(e, row)?;
            let have = r.props.get(k).cloned().map_or(Val::Null, from_json);
            if binop(BinOp::Eq, have, want) != Val::J(Value::Bool(true)) {
                return Ok(None);
            }
        }
        Ok(Some(r))
    }

    fn start_candidates(&mut self, np: &NodePat, row: &Row) -> R<Vec<u64>> {
        if let Some(v) = &np.var {
            match row.get(v) {
                Some(Val::Node(id)) => return Ok(vec![*id]),
                Some(_) => return Ok(Vec::new()),
                None => {}
            }
            if let Some((var, id)) = &self.seed
                && var == v
            {
                return Ok(self.g.node(*id).map(|_| *id).into_iter().collect());
            }
        }
        if let (Some(label), Some((k, e))) = (np.labels.first(), np.props.first()) {
            let want = self.eval(e, row)?;
            if let Val::J(j) = &want
                && let Some(mut ids) = self.g.base.nodes_with_prop(label, k, j)
            {
                ids.extend(self.g.nodes.keys().copied());
                ids.sort_unstable();
                ids.dedup();
                return Ok(ids);
            }
        }
        Ok(match np.labels.first() {
            Some(l) => self.g.nodes_with_label(l),
            None => self.g.all_nodes(),
        })
    }

    fn match_pattern(&mut self, p: &Pattern, row: &Row) -> R<Vec<Row>> {
        let mut out = Vec::new();
        for id in self.start_candidates(&p.nodes[0], row)? {
            self.tick()?;
            if !self.node_ok(id, &p.nodes[0], row)? {
                continue;
            }
            let mut r = row.clone();
            if let Some(v) = &p.nodes[0].var {
                r.insert(v.clone(), Val::Node(id));
            }
            self.extend(p, 0, id, r, &mut Vec::new(), &mut out)?;
        }
        Ok(out)
    }

    fn neighbours(&mut self, node: u64, rp: &RelPat, row: &Row) -> R<Vec<(u64, u64)>> {
        let mut v = Vec::new();
        let dirs: &[Dir] = match rp.dir {
            Direction::Right => &[Dir::Out],
            Direction::Left => &[Dir::In],
            Direction::Both => &[Dir::Out, Dir::In],
        };
        for d in dirs {
            for rid in self.g.rels_of(node, *d) {
                self.tick()?;
                if let Some(r) = self.rel_ok(rid, rp, row)? {
                    v.push((rid, if *d == Dir::Out { r.to } else { r.from }));
                }
            }
        }
        Ok(v)
    }

    fn extend(
        &mut self,
        p: &Pattern,
        i: usize,
        cur: u64,
        row: Row,
        used: &mut Vec<u64>,
        out: &mut Vec<Row>,
    ) -> R<()> {
        if i == p.rels.len() {
            out.push(row);
            return Ok(());
        }
        let rp = &p.rels[i];
        let np = &p.nodes[i + 1];
        match rp.hops {
            None => {
                for (rid, other) in self.neighbours(cur, rp, &row)? {
                    if used.contains(&rid) || !self.end_ok(other, np, &row)? {
                        continue;
                    }
                    let mut r = row.clone();
                    if let Some(v) = &rp.var {
                        r.insert(v.clone(), Val::Rel(rid));
                    }
                    if let Some(v) = &np.var {
                        r.insert(v.clone(), Val::Node(other));
                    }
                    used.push(rid);
                    self.extend(p, i + 1, other, r, used, out)?;
                    used.pop();
                }
            }
            Some((min, max)) => {
                let max = match max {
                    Some(m) if m <= self.lim.max_hops => m,
                    _ => {
                        return Err(CypherError::new(
                            codes::HOPS,
                            format!(
                                "variable-length path needs an upper bound of at most {}",
                                self.lim.max_hops
                            ),
                            rp.at,
                            1,
                        ));
                    }
                };
                let mut ends = Vec::new();
                self.walk(cur, rp, &row, min, max, &mut Vec::new(), used, &mut ends)?;
                for (other, path) in ends {
                    if !self.end_ok(other, np, &row)? {
                        continue;
                    }
                    let mut r = row.clone();
                    if let Some(v) = &rp.var {
                        r.insert(v.clone(), Val::Rels(path.clone()));
                    }
                    if let Some(v) = &np.var {
                        r.insert(v.clone(), Val::Node(other));
                    }
                    let base = used.len();
                    used.extend(path);
                    self.extend(p, i + 1, other, r, used, out)?;
                    used.truncate(base);
                }
            }
        }
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one function per statement: scope, guard, actions, bounds and io are distinct inputs"
    )]
    fn walk(
        &mut self,
        cur: u64,
        rp: &RelPat,
        row: &Row,
        min: u32,
        max: u32,
        path: &mut Vec<u64>,
        used: &[u64],
        ends: &mut Vec<(u64, Vec<u64>)>,
    ) -> R<()> {
        let depth = path.len() as u32;
        if depth >= min {
            ends.push((cur, path.clone()));
        }
        if depth == max {
            return Ok(());
        }
        for (rid, other) in self.neighbours(cur, rp, row)? {
            if path.contains(&rid) || used.contains(&rid) {
                continue;
            }
            path.push(rid);
            self.walk(other, rp, row, min, max, path, used, ends)?;
            path.pop();
        }
        Ok(())
    }

    fn end_ok(&mut self, id: u64, np: &NodePat, row: &Row) -> R<bool> {
        if let Some(v) = &np.var
            && let Some(b) = row.get(v)
        {
            return Ok(*b == Val::Node(id) && self.node_ok(id, np, row)?);
        }
        self.node_ok(id, np, row)
    }

    fn create_pattern(&mut self, p: &Pattern, row: &mut Row) -> R<()> {
        let mut ids = Vec::with_capacity(p.nodes.len());
        for np in &p.nodes {
            if let Some(v) = &np.var
                && let Some(b) = row.get(v)
            {
                match b {
                    Val::Node(id) => {
                        ids.push(*id);
                        continue;
                    }
                    _ => {
                        return Err(CypherError::new(
                            codes::VALUE,
                            format!("variable {v} is not a node"),
                            0,
                            0,
                        ));
                    }
                }
            }
            if let Some(l) = np
                .labels
                .iter()
                .find(|l| RESERVED_LABELS.contains(&l.as_str()))
            {
                return Err(CypherError::new(
                    codes::VALUE,
                    format!("label {l} is reserved for 4alldb"),
                    0,
                    0,
                ));
            }
            let mut props = Map::new();
            for (k, e) in &np.props {
                let v = self.eval(e, row)?;
                let j = self.to_json(&v);
                if !j.is_null() {
                    props.insert(k.clone(), j);
                }
            }
            let id = self.g.next_n;
            self.g.next_n += 1;
            self.count_create()?;
            self.g.nodes.insert(
                id,
                NodeData {
                    labels: np.labels.clone(),
                    props,
                    owner: self.owner,
                },
            );
            self.g.created_n.insert(id);
            if let Some(v) = &np.var {
                row.insert(v.clone(), Val::Node(id));
            }
            ids.push(id);
        }
        for (i, rp) in p.rels.iter().enumerate() {
            if rp.types.len() != 1 || rp.hops.is_some() || rp.dir == Direction::Both {
                return Err(CypherError::new(
                    codes::SYNTAX,
                    "a created relationship needs one type and a direction",
                    rp.at,
                    1,
                ));
            }
            if RESERVED_TYPES.contains(&rp.types[0].as_str()) {
                return Err(CypherError::new(
                    codes::VALUE,
                    format!("relationship type {} is reserved for 4alldb", rp.types[0]),
                    rp.at,
                    1,
                ));
            }
            let (from, to) = if rp.dir == Direction::Right {
                (ids[i], ids[i + 1])
            } else {
                (ids[i + 1], ids[i])
            };
            let mut props = Map::new();
            for (k, e) in &rp.props {
                let v = self.eval(e, row)?;
                let j = self.to_json(&v);
                if !j.is_null() {
                    props.insert(k.clone(), j);
                }
            }
            let id = self.g.next_r;
            self.g.next_r += 1;
            self.count_create()?;
            self.g.rels.insert(
                id,
                RelData {
                    rel_type: rp.types[0].clone(),
                    from,
                    to,
                    props,
                    owner: self.owner,
                },
            );
            self.g.created_r.insert(id);
            self.g.out_new.entry(from).or_default().push(id);
            self.g.in_new.entry(to).or_default().push(id);
            if let Some(v) = &rp.var {
                row.insert(v.clone(), Val::Rel(id));
            }
        }
        Ok(())
    }

    fn count_create(&mut self) -> R<()> {
        if self.g.created_n.len() + self.g.created_r.len() >= self.lim.max_creates {
            return Err(CypherError::new(
                codes::LIMIT,
                format!(
                    "graph statement creates more than {} elements",
                    self.lim.max_creates
                ),
                0,
                0,
            ));
        }
        Ok(())
    }

    fn set_item(&mut self, it: &SetItem, row: &Row) -> R<()> {
        let (var, at) = match it {
            SetItem::Prop { var, at, .. }
            | SetItem::Map { var, at, .. }
            | SetItem::Labels { var, at, .. } => (var, *at),
        };
        let target = row.get(var).cloned().unwrap_or(Val::Null);
        let owner = match &target {
            Val::Node(id) => self.g.node(*id).map(|n| n.owner),
            Val::Rel(id) => self.g.rel(*id).map(|r| r.owner),
            Val::Null => return Ok(()),
            _ => {
                return Err(CypherError::new(
                    codes::VALUE,
                    format!("{var} is not a node or relationship"),
                    at,
                    var.len(),
                ));
            }
        };
        // GRAPH WRITE ownership is enforced by the engine guard (which knows FORCE);
        // this check only protects record G statements (FR-19).
        if self.owner != Some(Uuid::nil())
            && (owner.flatten() != self.owner || self.owner.is_none())
        {
            return Err(CypherError::new(
                codes::OWNERSHIP,
                format!("{var} belongs to another record"),
                at,
                var.len(),
            ));
        }
        let new_value = match it {
            SetItem::Prop { value, .. } | SetItem::Map { value, .. } => {
                let v = self.eval(value, row)?;
                Some(self.to_json(&v))
            }
            SetItem::Labels { .. } => None,
        };
        let edit = |props: &mut Map<String, Value>| -> R<()> {
            let check = |k: &str| {
                if k.starts_with('_') || k == "collection" && props.contains_key("_id") {
                    Err(CypherError::new(
                        codes::VALUE,
                        format!("property {k} is reserved"),
                        at,
                        var.len(),
                    ))
                } else {
                    Ok(())
                }
            };
            match (it, &new_value) {
                (SetItem::Prop { key, .. }, Some(v)) => {
                    check(key)?;
                    if v.is_null() {
                        props.remove(key);
                    } else {
                        props.insert(key.clone(), v.clone());
                    }
                }
                (SetItem::Map { replace, .. }, Some(Value::Object(m))) => {
                    for k in m.keys() {
                        check(k)?;
                    }
                    if *replace {
                        props.retain(|k, _| k.starts_with('_'));
                    }
                    for (k, v) in m {
                        if v.is_null() {
                            props.remove(k);
                        } else {
                            props.insert(k.clone(), v.clone());
                        }
                    }
                }
                (SetItem::Map { .. }, _) => {
                    return Err(CypherError::new(
                        codes::VALUE,
                        "SET with = or += needs a map",
                        at,
                        var.len(),
                    ));
                }
                _ => {}
            }
            Ok(())
        };
        match target {
            Val::Node(id) => {
                let mut n = self
                    .g
                    .node(id)
                    .ok_or_else(|| CypherError::new(codes::VALUE, "unknown node", at, 1))?;
                let is_anchor = n.props.contains_key("_id");
                if let SetItem::Labels { labels, .. } = it {
                    for l in labels {
                        if RESERVED_LABELS.contains(&l.as_str()) {
                            return Err(CypherError::new(
                                codes::VALUE,
                                format!("label {l} is reserved for 4alldb"),
                                at,
                                var.len(),
                            ));
                        }
                        if !n.labels.contains(l) {
                            n.labels.push(l.clone());
                        }
                    }
                } else {
                    let keep: Vec<(String, Value)> = if is_anchor {
                        n.props
                            .iter()
                            .filter(|(k, _)| k.starts_with('_') || *k == "collection")
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    edit(&mut n.props)?;
                    for (k, v) in keep {
                        n.props.insert(k, v);
                    }
                }
                self.g.nodes.insert(id, n);
                if !self.g.created_n.contains(&id) {
                    self.g.dirty_n.insert(id);
                }
            }
            Val::Rel(id) => {
                let mut r = self
                    .g
                    .rel(id)
                    .ok_or_else(|| CypherError::new(codes::VALUE, "unknown relationship", at, 1))?;
                if matches!(it, SetItem::Labels { .. }) {
                    return Err(CypherError::new(
                        codes::VALUE,
                        "relationships have no labels",
                        at,
                        var.len(),
                    ));
                }
                edit(&mut r.props)?;
                self.g.rels.insert(id, r);
                if !self.g.created_r.contains(&id) {
                    self.g.dirty_r.insert(id);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn to_json(&self, v: &Val) -> Value {
        match v {
            Val::Null => Value::Null,
            Val::J(j) => j.clone(),
            Val::Node(id) => {
                let n = self.g.node(*id);
                serde_json::json!({
                    "_node": id,
                    "labels": n.as_ref().map(|n| n.labels.clone()).unwrap_or_default(),
                    "properties": n.map(|n| Value::Object(n.props)).unwrap_or(Value::Null),
                })
            }
            Val::Rel(id) => {
                let r = self.g.rel(*id);
                serde_json::json!({
                    "_rel": id,
                    "type": r.as_ref().map(|r| r.rel_type.clone()),
                    "properties": r.map(|r| Value::Object(r.props)).unwrap_or(Value::Null),
                })
            }
            Val::Rels(v) => Value::Array(v.iter().map(|r| self.to_json(&Val::Rel(*r))).collect()),
        }
    }
}

fn pattern_vars(p: &Pattern) -> Vec<String> {
    p.nodes
        .iter()
        .filter_map(|n| n.var.clone())
        .chain(p.rels.iter().filter_map(|r| r.var.clone()))
        .collect()
}

fn from_json(v: Value) -> Val {
    if v.is_null() { Val::Null } else { Val::J(v) }
}

fn cmp_json(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => num(a)?.partial_cmp(&num(b)?),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// Total order for ORDER BY / min / max: nulls last, then by type, then by value.
fn cmp_order(a: &Val, b: &Val) -> Ordering {
    fn rank(v: &Val) -> u8 {
        match v {
            Val::J(Value::Bool(_)) => 0,
            Val::J(Value::Number(_)) => 1,
            Val::J(Value::String(_)) => 2,
            Val::J(_) => 3,
            Val::Node(_) | Val::Rel(_) | Val::Rels(_) => 4,
            Val::Null => 5,
        }
    }
    match (a, b) {
        (Val::J(x), Val::J(y)) => cmp_json(x, y).unwrap_or_else(|| rank(a).cmp(&rank(b))),
        (Val::Node(x), Val::Node(y)) | (Val::Rel(x), Val::Rel(y)) => x.cmp(y),
        _ => rank(a).cmp(&rank(b)),
    }
}

fn binop(op: BinOp, x: Val, y: Val) -> Val {
    use BinOp::*;
    let b = |v: bool| Val::J(Value::Bool(v));
    match op {
        And | Or | Xor => {
            let tb = |v: &Val| match v {
                Val::J(Value::Bool(t)) => Some(*t),
                _ => None,
            };
            match (op, tb(&x), tb(&y)) {
                (And, Some(false), _) | (And, _, Some(false)) => b(false),
                (And, Some(true), Some(true)) => b(true),
                (Or, Some(true), _) | (Or, _, Some(true)) => b(true),
                (Or, Some(false), Some(false)) => b(false),
                (Xor, Some(p), Some(q)) => b(p != q),
                _ => Val::Null,
            }
        }
        _ if x == Val::Null || y == Val::Null => Val::Null,
        Eq | Ne => {
            let eq = match (&x, &y) {
                (Val::J(p), Val::J(q)) if p.is_number() && q.is_number() => num(p) == num(q),
                _ => x == y,
            };
            b(if op == Eq { eq } else { !eq })
        }
        Lt | Le | Gt | Ge => match (&x, &y) {
            (Val::J(p), Val::J(q)) => match cmp_json(p, q) {
                Some(o) => b(match op {
                    Lt => o == Ordering::Less,
                    Le => o != Ordering::Greater,
                    Gt => o == Ordering::Greater,
                    _ => o != Ordering::Less,
                }),
                None => Val::Null,
            },
            _ => Val::Null,
        },
        In => match (&x, &y) {
            (Val::J(p), Val::J(Value::Array(list))) => b(list
                .iter()
                .any(|q| binop(Eq, Val::J(p.clone()), from_json(q.clone())) == b(true))),
            _ => Val::Null,
        },
        StartsWith | EndsWith | Contains => match (&x, &y) {
            (Val::J(Value::String(p)), Val::J(Value::String(q))) => b(match op {
                StartsWith => p.starts_with(q.as_str()),
                EndsWith => p.ends_with(q.as_str()),
                _ => p.contains(q.as_str()),
            }),
            _ => Val::Null,
        },
        Add | Sub | Mul | Div | Mod => match (&x, &y) {
            (Val::J(Value::String(p)), Val::J(Value::String(q))) if op == Add => {
                Val::J(Value::String(format!("{p}{q}")))
            }
            (Val::J(Value::Array(p)), Val::J(Value::Array(q))) if op == Add => {
                Val::J(Value::Array(p.iter().chain(q).cloned().collect()))
            }
            (Val::J(p), Val::J(q)) if p.is_i64() && q.is_i64() => {
                let (Some(m), Some(n)) = (p.as_i64(), q.as_i64()) else {
                    return Val::Null;
                };
                let r = match op {
                    Add => m.checked_add(n),
                    Sub => m.checked_sub(n),
                    Mul => m.checked_mul(n),
                    Div => m.checked_div(n),
                    _ => m.checked_rem(n),
                };
                r.map_or(Val::Null, |v| Val::J(Value::from(v)))
            }
            (Val::J(p), Val::J(q)) if p.is_number() && q.is_number() => {
                let (Some(m), Some(n)) = (num(p), num(q)) else {
                    return Val::Null;
                };
                let r = match op {
                    Add => m + n,
                    Sub => m - n,
                    Mul => m * n,
                    Div => m / n,
                    _ => m % n,
                };
                if r.is_finite() {
                    Val::J(json_num(r))
                } else {
                    Val::Null
                }
            }
            _ => Val::Null,
        },
    }
}

impl<'a> Overlay<'a> {
    /// Marks a node deleted (FR-73 tombstone). Plain DELETE keeps relationships;
    /// DETACH DELETE takes them along.
    fn delete_node(&mut self, id: u64, detach: Detach, at: usize) -> R<()> {
        let incident: Vec<u64> = self
            .rels_of(id, Dir::Out)
            .into_iter()
            .chain(self.rels_of(id, Dir::In))
            .collect();
        if !detach.is_on() && !incident.is_empty() {
            return Err(CypherError::new(
                codes::SYNTAX,
                "node still has relationships; use DETACH DELETE",
                at,
                6,
            ));
        }
        for r in incident {
            self.delete_rel(r);
        }
        self.deleted_n.insert(id);
        self.nodes.remove(&id);
        self.dirty_n.remove(&id);
        self.created_n.remove(&id);
        Ok(())
    }

    fn delete_rel(&mut self, id: u64) {
        self.rels.remove(&id);
        self.dirty_r.remove(&id);
        self.created_r.remove(&id);
        self.deleted_r.insert(id);
    }

    /// REMOVE of properties and labels on one node.
    fn remove_from_node(&mut self, id: u64, props: &[String], labels: &[String]) -> R<()> {
        let mut n = self
            .node(id)
            .ok_or_else(|| CypherError::new(codes::SYNTAX, "node not found for REMOVE", 0, 1))?;
        for p in props {
            n.props.remove(p);
        }
        n.labels.retain(|l| !labels.contains(l));
        self.nodes.insert(id, n);
        self.dirty_n.insert(id);
        Ok(())
    }
}

/// DELETE/REMOVE clauses of a GRAPH WRITE (FR-72/FR-73): engine-side permission
/// checks happen in `engine::graph::apply_graph_write`.
fn delete_clause(cx: &mut Ctx<'_>, c: &Clause, rows: &mut [Row]) -> R<()> {
    match c {
        Clause::Delete { var, detach, at } => {
            let mut seen: Vec<u64> = Vec::new();
            for row in rows.iter() {
                if let Some(Val::Node(id)) = row.get(var)
                    && !seen.contains(id)
                {
                    seen.push(*id);
                    cx.g.delete_node(*id, (*detach).into(), *at)?;
                }
            }
            Ok(())
        }
        Clause::Remove {
            var, props, labels, ..
        } => {
            let mut seen: Vec<u64> = Vec::new();
            for row in rows.iter() {
                if let Some(Val::Node(id)) = row.get(var)
                    && !seen.contains(id)
                {
                    seen.push(*id);
                    cx.g.remove_from_node(*id, props, labels)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub(crate) fn run_graph(
    st: &Statement,
    g: &dyn GraphSource,
    params: &Params,
    lim: &Limits,
) -> R<GraphDelta> {
    debug_assert_eq!(st.mode, Mode::Graph);
    check_hops(&st.query, lim)?;
    let mut cx = Ctx {
        g: Overlay::new(g),
        params,
        lim,
        steps: 0,
        owner: Some(Uuid::nil()),
        unmatched: 0,
        seed: None,
    };
    let mut rows = vec![Row::new()];
    for c in &st.query.clauses {
        match c {
            Clause::Delete { .. } | Clause::Remove { .. } => {
                delete_clause(&mut cx, c, &mut rows)?;
            }
            _ => rows = cx.clause(c, rows)?.0,
        }
    }
    let o = cx.g;
    let mut d = GraphDelta::default();
    for (id, n) in o.nodes {
        if o.deleted_n.contains(&id) {
            continue;
        }
        if o.created_n.contains(&id) {
            d.created_nodes.insert(id, n);
        } else if o.dirty_n.contains(&id) {
            d.updated_nodes.insert(id, n);
        }
    }
    for (id, r) in o.rels {
        if o.deleted_r.contains(&id) {
            continue;
        }
        if o.created_r.contains(&id) {
            d.created_rels.insert(id, r);
        } else if o.dirty_r.contains(&id) {
            d.updated_rels.insert(id, r);
        }
    }
    d.deleted_nodes = o.deleted_n;
    d.deleted_rels = o.deleted_r;
    Ok(d)
}
