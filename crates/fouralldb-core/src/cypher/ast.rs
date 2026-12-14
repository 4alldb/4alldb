// SPDX-License-Identifier: AGPL-3.0-only
//! Abstract syntax tree of the Cypher subset.

use serde_json::Value;

/// A whole query: a sequence of clauses.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Clauses in order.
    pub clauses: Vec<Clause>,
}

/// One clause.
#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    /// `[OPTIONAL] MATCH patterns [WHERE expr]`.
    Match {
        /// OPTIONAL MATCH.
        optional: bool,
        /// Comma-separated patterns.
        patterns: Vec<Pattern>,
        /// Filter.
        filter: Option<Expr>,
    },
    /// `WITH [DISTINCT] items [WHERE expr]`.
    With {
        /// DISTINCT.
        distinct: bool,
        /// Projections.
        items: Vec<Item>,
        /// Filter after projection.
        filter: Option<Expr>,
    },
    /// `CREATE patterns`.
    Create(Vec<Pattern>),
    /// `MERGE pattern`.
    Merge(Pattern),
    /// `SET items`.
    Set(Vec<SetItem>),
    /// `DETACH? DELETE var` (FR-73; GRAPH WRITE only).
    Delete {
        /// Variable bound to a node.
        var: String,
        /// `DETACH DELETE` also removes incident relationships.
        detach: bool,
        /// Source offset.
        at: usize,
    },
    /// `REMOVE v.prop, v:Label` (FR-73; GRAPH WRITE only, single variable).
    Remove {
        /// Variable bound to a node.
        var: String,
        /// Properties to remove.
        props: Vec<String>,
        /// Labels to remove.
        labels: Vec<String>,
        /// Source offset.
        at: usize,
    },
    /// `RETURN [DISTINCT] items [ORDER BY ...] [SKIP n] [LIMIT n]`.
    Return {
        /// DISTINCT.
        distinct: bool,
        /// Projections.
        items: Vec<Item>,
        /// Sort keys (expression, descending).
        order: Vec<(Expr, bool)>,
        /// Rows to skip.
        skip: Option<Expr>,
        /// Maximum rows.
        limit: Option<Expr>,
    },
}

/// Projection `expr [AS alias]` or `*`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Expression.
    pub expr: Expr,
    /// Output name.
    pub alias: String,
}

/// `SET` item.
#[derive(Debug, Clone, PartialEq)]
pub enum SetItem {
    /// `v.key = expr`.
    Prop {
        /// Variable.
        var: String,
        /// Property key.
        key: String,
        /// Value.
        value: Expr,
        /// Source offset.
        at: usize,
    },
    /// `v += map` (or `v = map`, replace when `replace`).
    Map {
        /// Variable.
        var: String,
        /// Map expression.
        value: Expr,
        /// True for `=`, false for `+=`.
        replace: bool,
        /// Source offset.
        at: usize,
    },
    /// `v:Label:Other`.
    Labels {
        /// Variable.
        var: String,
        /// Labels to add.
        labels: Vec<String>,
        /// Source offset.
        at: usize,
    },
}

/// A path pattern: nodes joined by relationships (`nodes.len() == rels.len() + 1`).
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    /// Node patterns.
    pub nodes: Vec<NodePat>,
    /// Relationship patterns.
    pub rels: Vec<RelPat>,
}

/// `(var:Label {k: v})`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodePat {
    /// Variable.
    pub var: Option<String>,
    /// Labels.
    pub labels: Vec<String>,
    /// Property constraints.
    pub props: Vec<(String, Expr)>,
}

/// Relationship direction in a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// `-[]->`
    Right,
    /// `<-[]-`
    Left,
    /// `-[]-`
    Both,
}

/// `-[var:TYPE|OTHER *min..max {k: v}]->`.
#[derive(Debug, Clone, PartialEq)]
pub struct RelPat {
    /// Variable.
    pub var: Option<String>,
    /// Allowed types (empty = any).
    pub types: Vec<String>,
    /// Property constraints.
    pub props: Vec<(String, Expr)>,
    /// Direction.
    pub dir: Direction,
    /// Variable length: (min, max); `max` None means unbounded (rejected at run time).
    pub hops: Option<(u32, Option<u32>)>,
    /// Source offset (for errors).
    pub at: usize,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    /// `OR`
    Or,
    /// `XOR`
    Xor,
    /// `AND`
    And,
    /// `=`
    Eq,
    /// `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `IN`
    In,
    /// `STARTS WITH`
    StartsWith,
    /// `ENDS WITH`
    EndsWith,
    /// `CONTAINS`
    Contains,
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Mod,
}

/// Expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Literal JSON value.
    Lit(Value),
    /// `$name`.
    Param(String, usize),
    /// Variable.
    Var(String),
    /// `expr.key`.
    Prop(Box<Expr>, String),
    /// Binary operation.
    Bin(BinOp, Box<Expr>, Box<Expr>),
    /// `NOT expr`.
    Not(Box<Expr>),
    /// `-expr`.
    Neg(Box<Expr>),
    /// `expr IS [NOT] NULL` (true for IS NOT NULL).
    IsNull(Box<Expr>, bool),
    /// `[a, b]`.
    List(Vec<Expr>),
    /// `{k: v}`.
    Map(Vec<(String, Expr)>),
    /// Function call; `count(*)` has `star`.
    Call {
        /// Lowercase function name.
        name: String,
        /// DISTINCT argument.
        distinct: bool,
        /// Arguments.
        args: Vec<Expr>,
        /// `count(*)`.
        star: bool,
    },
}

impl Expr {
    /// True when the expression contains an aggregate function.
    pub fn is_aggregate(&self) -> bool {
        match self {
            Expr::Call { name, args, .. } => {
                matches!(
                    name.as_str(),
                    "count" | "collect" | "min" | "max" | "sum" | "avg"
                ) || args.iter().any(Expr::is_aggregate)
            }
            Expr::Prop(e, _) | Expr::Not(e) | Expr::Neg(e) | Expr::IsNull(e, _) => e.is_aggregate(),
            Expr::Bin(_, a, b) => a.is_aggregate() || b.is_aggregate(),
            Expr::List(v) => v.iter().any(Expr::is_aggregate),
            Expr::Map(v) => v.iter().any(|(_, e)| e.is_aggregate()),
            Expr::Lit(_) | Expr::Param(..) | Expr::Var(_) => false,
        }
    }
}
