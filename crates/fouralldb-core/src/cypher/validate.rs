// SPDX-License-Identifier: AGPL-3.0-only
//! Static checks on a parsed graph statement: clause kinds per mode and the `self` reference.

use super::ast::*;
use super::{CypherError, Mode, codes};

type R<T> = Result<T, CypherError>;

/// Checks clause kinds for the mode and the `self` reference (write mode).
pub(crate) fn validate(q: &Query, mode: Mode, src: &str) -> R<()> {
    let first_kw = |kw: &str| {
        let lower = src.to_ascii_lowercase();
        lower.find(&kw.to_ascii_lowercase()).unwrap_or(0)
    };
    for c in &q.clauses {
        match (mode, c) {
            (Mode::Write, Clause::Return { .. }) => {
                return Err(CypherError::new(
                    codes::UNSUPPORTED,
                    "RETURN is not supported in a record graph statement",
                    first_kw("RETURN"),
                    6,
                ));
            }
            (Mode::Write | Mode::Read, Clause::Delete { .. }) => {
                return Err(CypherError::new(
                    codes::UNSUPPORTED,
                    "DELETE / DETACH DELETE only in a GRAPH WRITE statement",
                    first_kw("DELETE"),
                    6,
                ));
            }
            (Mode::Write | Mode::Read, Clause::Remove { .. }) => {
                return Err(CypherError::new(
                    codes::UNSUPPORTED,
                    "REMOVE only in a GRAPH WRITE statement",
                    first_kw("REMOVE"),
                    6,
                ));
            }
            (Mode::Graph, Clause::Return { .. }) => {
                return Err(CypherError::new(
                    codes::UNSUPPORTED,
                    "RETURN is not supported in a GRAPH WRITE statement",
                    first_kw("RETURN"),
                    6,
                ));
            }
            (Mode::Read, Clause::Create(_)) => {
                return Err(CypherError::new(
                    codes::READONLY,
                    "CREATE in a read-only query",
                    first_kw("CREATE"),
                    6,
                ));
            }
            (Mode::Read, Clause::Merge(_)) => {
                return Err(CypherError::new(
                    codes::READONLY,
                    "MERGE in a read-only query",
                    first_kw("MERGE"),
                    5,
                ));
            }
            (Mode::Read, Clause::Set(_)) => {
                return Err(CypherError::new(
                    codes::READONLY,
                    "SET in a read-only query",
                    first_kw("SET"),
                    3,
                ));
            }
            _ => {}
        }
    }
    if mode == Mode::Read && !matches!(q.clauses.last(), Some(Clause::Return { .. })) {
        return Err(CypherError::new(
            codes::SYNTAX,
            "a query must end with RETURN",
            src.len(),
            0,
        ));
    }
    if mode == Mode::Write && !mentions_self(q) {
        return Err(CypherError::new(
            codes::NO_SELF,
            "the graph statement does not reference self",
            0,
            src.len(),
        ));
    }
    Ok(())
}

fn mentions_self(q: &Query) -> bool {
    fn e(x: &Expr) -> bool {
        match x {
            Expr::Var(v) => v == "self",
            Expr::Prop(a, _) | Expr::Not(a) | Expr::Neg(a) | Expr::IsNull(a, _) => e(a),
            Expr::Bin(_, a, b) => e(a) || e(b),
            Expr::List(v) | Expr::Call { args: v, .. } => v.iter().any(e),
            Expr::Map(v) => v.iter().any(|(_, x)| e(x)),
            Expr::Lit(_) | Expr::Param(..) => false,
        }
    }
    let p = |p: &Pattern| p.nodes.iter().any(|n| n.var.as_deref() == Some("self"));
    q.clauses.iter().any(|c| match c {
        Clause::Match {
            patterns, filter, ..
        } => patterns.iter().any(p) || filter.as_ref().is_some_and(e),
        Clause::Create(ps) => ps.iter().any(p),
        Clause::Merge(x) => p(x),
        Clause::Delete { .. } | Clause::Remove { .. } => false,
        Clause::Set(items) => items.iter().any(|i| match i {
            SetItem::Prop { var, .. } | SetItem::Map { var, .. } | SetItem::Labels { var, .. } => {
                var == "self"
            }
        }),
        Clause::With { items, filter, .. } => {
            items.iter().any(|i| e(&i.expr)) || filter.as_ref().is_some_and(e)
        }
        Clause::Return { .. } => false,
    })
}
