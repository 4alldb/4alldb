// SPDX-License-Identifier: AGPL-3.0-only
//! Recursive-descent parser and subset validation.

use super::ast::*;
use super::lexer::{Tok, Token, lex};
use super::{CypherError, codes};

crate::flag::flag_enum! {
    /// `OPTIONAL MATCH` versus `MATCH`.
    enum Optional { /** Plain MATCH. */ No, /** OPTIONAL MATCH. */ Yes }
}
use serde_json::{Number, Value};

const UNSUPPORTED_CLAUSES: [&str; 6] = ["CALL", "UNWIND", "FOREACH", "LOAD", "UNION", "ON"];
const FUNCTIONS: [&str; 12] = [
    "count", "collect", "min", "max", "sum", "avg", "id", "labels", "type", "size", "tolower",
    "toupper",
];

struct P<'s> {
    src: &'s str,
    toks: Vec<Token>,
    pos: usize,
}

type R<T> = Result<T, CypherError>;

pub(crate) fn parse(src: &str) -> R<Query> {
    let toks = lex(src)?;
    let mut p = P { src, toks, pos: 0 };
    let mut clauses = Vec::new();
    while !p.done() {
        if p.eat_sym(";") {
            continue;
        }
        clauses.push(p.clause()?);
    }
    if clauses.is_empty() {
        return Err(CypherError::new(
            codes::SYNTAX,
            "empty graph statement",
            0,
            src.len(),
        ));
    }
    Ok(Query { clauses })
}

impl P<'_> {
    fn done(&self) -> bool {
        self.pos >= self.toks.len()
    }
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }
    fn peek_at(&self, k: usize) -> Option<&Token> {
        self.toks.get(self.pos + k)
    }
    fn here(&self) -> (usize, usize) {
        match self.peek() {
            Some(t) => (t.at, t.len),
            None => (self.src.len(), 0),
        }
    }
    fn err<T>(&self, msg: &str) -> R<T> {
        let (at, len) = self.here();
        let found = self
            .peek()
            .map(|t| &self.src[t.at..t.at + t.len])
            .unwrap_or("end of text");
        Err(CypherError::new(
            codes::SYNTAX,
            format!("{msg}, found {found}"),
            at,
            len,
        ))
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Ident(s), .. }) if s.eq_ignore_ascii_case(kw))
    }
    fn is_kw_at(&self, k: usize, kw: &str) -> bool {
        matches!(self.peek_at(k), Some(Token { tok: Tok::Ident(s), .. }) if s.eq_ignore_ascii_case(kw))
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_kw(&mut self, kw: &str) -> R<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            self.err(&format!("{kw} expected"))
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Sym(x), .. }) if *x == s)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_sym(&mut self, s: &str) -> R<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(&format!("'{s}' expected"))
        }
    }
    fn ident(&mut self) -> R<String> {
        match self.peek() {
            Some(Token {
                tok: Tok::Ident(s), ..
            }) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.err("name expected"),
        }
    }
    fn unsupported<T>(&self, what: &str) -> R<T> {
        let (at, len) = self.here();
        Err(CypherError::new(
            codes::UNSUPPORTED,
            format!("{what} is not supported in 4alldb Cypher"),
            at,
            len,
        ))
    }

    fn clause(&mut self) -> R<Clause> {
        let at = self.here().0;
        for kw in UNSUPPORTED_CLAUSES {
            if self.is_kw(kw) {
                return self.unsupported(kw);
            }
        }
        if self.eat_kw("OPTIONAL") {
            self.expect_kw("MATCH")?;
            return self.match_rest(Optional::Yes);
        }
        if self.eat_kw("MATCH") {
            return self.match_rest(Optional::No);
        }
        if self.eat_kw("WITH") {
            let distinct = self.eat_kw("DISTINCT");
            let items = self.items()?;
            let filter = if self.eat_kw("WHERE") {
                Some(self.expr()?)
            } else {
                None
            };
            return Ok(Clause::With {
                distinct,
                items,
                filter,
            });
        }
        if self.eat_kw("DETACH") {
            self.expect_kw("DELETE")?;
            return Ok(Clause::Delete {
                var: self.ident()?,
                detach: true,
                at,
            });
        }
        if self.eat_kw("DELETE") {
            return Ok(Clause::Delete {
                var: self.ident()?,
                detach: false,
                at,
            });
        }
        if self.eat_kw("REMOVE") {
            let var = self.ident()?;
            let (mut props, mut labels) = (Vec::new(), Vec::new());
            loop {
                if self.eat_sym(".") {
                    props.push(self.ident()?);
                } else if self.is_sym(":") {
                    self.expect_sym(":")?;
                    labels.push(self.ident()?);
                } else {
                    return self.err("property or label expected after REMOVE");
                }
                if !self.eat_sym(",") {
                    break;
                }
                let v = self.ident()?;
                if v != var {
                    return self.err("REMOVE operates on a single variable");
                }
            }
            return Ok(Clause::Remove {
                var,
                props,
                labels,
                at,
            });
        }
        if self.eat_kw("CREATE") {
            return Ok(Clause::Create(self.patterns()?));
        }
        if self.eat_kw("MERGE") {
            let p = self.pattern()?;
            if self.is_kw("ON") {
                return self.unsupported("ON CREATE / ON MATCH");
            }
            return Ok(Clause::Merge(p));
        }
        if self.eat_kw("SET") {
            let mut items = vec![self.set_item()?];
            while self.eat_sym(",") {
                items.push(self.set_item()?);
            }
            return Ok(Clause::Set(items));
        }
        if self.eat_kw("RETURN") {
            let distinct = self.eat_kw("DISTINCT");
            let items = self.items()?;
            let mut order = Vec::new();
            if self.eat_kw("ORDER") {
                self.expect_kw("BY")?;
                loop {
                    let e = self.expr()?;
                    let desc = if self.eat_kw("DESC") || self.eat_kw("DESCENDING") {
                        true
                    } else {
                        let _ = self.eat_kw("ASC") || self.eat_kw("ASCENDING");
                        false
                    };
                    order.push((e, desc));
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            let skip = if self.eat_kw("SKIP") {
                Some(self.expr()?)
            } else {
                None
            };
            let limit = if self.eat_kw("LIMIT") {
                Some(self.expr()?)
            } else {
                None
            };
            return Ok(Clause::Return {
                distinct,
                items,
                order,
                skip,
                limit,
            });
        }
        self.err("clause expected (MATCH, OPTIONAL MATCH, WITH, CREATE, MERGE, SET, RETURN)")
    }

    fn match_rest(&mut self, optional: Optional) -> R<Clause> {
        let patterns = self.patterns()?;
        let filter = if self.eat_kw("WHERE") {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Clause::Match {
            optional: optional.is_on(),
            patterns,
            filter,
        })
    }

    fn patterns(&mut self) -> R<Vec<Pattern>> {
        let mut v = vec![self.pattern()?];
        while self.eat_sym(",") {
            v.push(self.pattern()?);
        }
        Ok(v)
    }

    fn pattern(&mut self) -> R<Pattern> {
        if matches!(
            self.peek(),
            Some(Token {
                tok: Tok::Ident(_),
                ..
            })
        ) && matches!(
            self.peek_at(1),
            Some(Token {
                tok: Tok::Sym("="),
                ..
            })
        ) {
            return self.unsupported("path variable (p = ...)");
        }
        if self.is_kw("shortestPath") || self.is_kw("allShortestPaths") {
            return self.unsupported("shortestPath");
        }
        let mut nodes = vec![self.node()?];
        let mut rels = Vec::new();
        while self.is_sym("-") || self.is_sym("<-") {
            rels.push(self.rel()?);
            nodes.push(self.node()?);
        }
        Ok(Pattern { nodes, rels })
    }

    fn node(&mut self) -> R<NodePat> {
        self.expect_sym("(")?;
        let var = if matches!(
            self.peek(),
            Some(Token {
                tok: Tok::Ident(_),
                ..
            })
        ) {
            Some(self.ident()?)
        } else {
            None
        };
        let mut labels = Vec::new();
        while self.eat_sym(":") {
            labels.push(self.ident()?);
        }
        let props = if self.is_sym("{") {
            self.map_entries()?
        } else {
            Vec::new()
        };
        self.expect_sym(")")?;
        Ok(NodePat { var, labels, props })
    }

    fn rel(&mut self) -> R<RelPat> {
        let at = self.here().0;
        let left = self.eat_sym("<-");
        if !left {
            self.expect_sym("-")?;
        }
        let (mut var, mut types, mut props, mut hops) = (None, Vec::new(), Vec::new(), None);
        if self.eat_sym("[") {
            if matches!(
                self.peek(),
                Some(Token {
                    tok: Tok::Ident(_),
                    ..
                })
            ) {
                var = Some(self.ident()?);
            }
            if self.eat_sym(":") {
                types.push(self.ident()?);
                while self.eat_sym("|") {
                    let _ = self.eat_sym(":");
                    types.push(self.ident()?);
                }
            }
            if self.eat_sym("*") {
                let min = self.opt_int()?;
                if self.eat_sym("..") {
                    let max = self.opt_int()?;
                    hops = Some((min.unwrap_or(1), max));
                } else {
                    hops = Some(match min {
                        Some(n) => (n, Some(n)),
                        None => (1, None),
                    });
                }
            }
            if self.is_sym("{") {
                props = self.map_entries()?;
            }
            self.expect_sym("]")?;
        }
        let dir = if self.eat_sym("->") {
            if left {
                return self.err("relationship cannot point both ways");
            }
            Direction::Right
        } else if self.eat_sym("-") {
            if left {
                Direction::Left
            } else {
                Direction::Both
            }
        } else {
            return self.err("'-' or '->' expected after relationship");
        };
        Ok(RelPat {
            var,
            types,
            props,
            dir,
            hops,
            at,
        })
    }

    fn opt_int(&mut self) -> R<Option<u32>> {
        if let Some(Token {
            tok: Tok::Int(n), ..
        }) = self.peek()
        {
            let n = u32::try_from(*n).or_else(|_| self.err("hop count too large"))?;
            self.pos += 1;
            return Ok(Some(n));
        }
        Ok(None)
    }

    fn map_entries(&mut self) -> R<Vec<(String, Expr)>> {
        self.expect_sym("{")?;
        let mut v = Vec::new();
        if !self.is_sym("}") {
            loop {
                let k = match self.peek() {
                    Some(Token {
                        tok: Tok::Str(s), ..
                    }) => {
                        let s = s.clone();
                        self.pos += 1;
                        s
                    }
                    _ => self.ident()?,
                };
                self.expect_sym(":")?;
                v.push((k, self.expr()?));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        self.expect_sym("}")?;
        Ok(v)
    }

    fn set_item(&mut self) -> R<SetItem> {
        let at = self.here().0;
        let var = self.ident()?;
        if self.eat_sym(".") {
            let key = self.ident()?;
            self.expect_sym("=")?;
            return Ok(SetItem::Prop {
                var,
                key,
                value: self.expr()?,
                at,
            });
        }
        if self.eat_sym("+=") {
            return Ok(SetItem::Map {
                var,
                value: self.expr()?,
                replace: false,
                at,
            });
        }
        if self.eat_sym("=") {
            return Ok(SetItem::Map {
                var,
                value: self.expr()?,
                replace: true,
                at,
            });
        }
        if self.is_sym(":") {
            let mut labels = Vec::new();
            while self.eat_sym(":") {
                labels.push(self.ident()?);
            }
            return Ok(SetItem::Labels { var, labels, at });
        }
        self.err("'.', '=', '+=' or ':' expected in SET")
    }

    fn items(&mut self) -> R<Vec<Item>> {
        let mut v = Vec::new();
        loop {
            let start = self.here().0;
            if self.eat_sym("*") {
                return self.unsupported("RETURN *");
            }
            let expr = self.expr()?;
            let end = self
                .toks
                .get(self.pos.wrapping_sub(1))
                .map(|t| t.at + t.len)
                .unwrap_or(start);
            let alias = if self.eat_kw("AS") {
                self.ident()?
            } else {
                self.src[start..end].trim().to_owned()
            };
            v.push(Item { expr, alias });
            if !self.eat_sym(",") {
                return Ok(v);
            }
        }
    }

    pub(crate) fn expr(&mut self) -> R<Expr> {
        self.or()
    }
    fn or(&mut self) -> R<Expr> {
        let mut l = self.xor()?;
        while self.eat_kw("OR") {
            l = Expr::Bin(BinOp::Or, Box::new(l), Box::new(self.xor()?));
        }
        Ok(l)
    }
    fn xor(&mut self) -> R<Expr> {
        let mut l = self.and()?;
        while self.eat_kw("XOR") {
            l = Expr::Bin(BinOp::Xor, Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> R<Expr> {
        let mut l = self.not()?;
        while self.eat_kw("AND") {
            l = Expr::Bin(BinOp::And, Box::new(l), Box::new(self.not()?));
        }
        Ok(l)
    }
    fn not(&mut self) -> R<Expr> {
        if self.eat_kw("NOT") {
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> R<Expr> {
        let mut l = self.add()?;
        loop {
            let op = if self.eat_sym("=") {
                BinOp::Eq
            } else if self.eat_sym("<>") {
                BinOp::Ne
            } else if self.eat_sym("<=") {
                BinOp::Le
            } else if self.eat_sym(">=") {
                BinOp::Ge
            } else if self.eat_sym("<") {
                BinOp::Lt
            } else if self.eat_sym(">") {
                BinOp::Gt
            } else if self.eat_kw("IN") {
                BinOp::In
            } else if self.eat_kw("CONTAINS") {
                BinOp::Contains
            } else if self.is_kw("STARTS") && self.is_kw_at(1, "WITH") {
                self.pos += 2;
                BinOp::StartsWith
            } else if self.is_kw("ENDS") && self.is_kw_at(1, "WITH") {
                self.pos += 2;
                BinOp::EndsWith
            } else if self.eat_kw("IS") {
                let not = self.eat_kw("NOT");
                self.expect_kw("NULL")?;
                l = Expr::IsNull(Box::new(l), not);
                continue;
            } else {
                return Ok(l);
            };
            l = Expr::Bin(op, Box::new(l), Box::new(self.add()?));
        }
    }
    fn add(&mut self) -> R<Expr> {
        let mut l = self.mul()?;
        loop {
            let op = if self.eat_sym("+") {
                BinOp::Add
            } else if self.eat_sym("-") {
                BinOp::Sub
            } else {
                return Ok(l);
            };
            l = Expr::Bin(op, Box::new(l), Box::new(self.mul()?));
        }
    }
    fn mul(&mut self) -> R<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                BinOp::Mul
            } else if self.eat_sym("/") {
                BinOp::Div
            } else if self.eat_sym("%") {
                BinOp::Mod
            } else {
                return Ok(l);
            };
            l = Expr::Bin(op, Box::new(l), Box::new(self.unary()?));
        }
    }
    fn unary(&mut self) -> R<Expr> {
        if self.eat_sym("-") {
            return Ok(Expr::Neg(Box::new(self.unary()?)));
        }
        let mut e = self.atom()?;
        while self.eat_sym(".") {
            e = Expr::Prop(Box::new(e), self.ident()?);
        }
        Ok(e)
    }
    fn atom(&mut self) -> R<Expr> {
        let Some(t) = self.peek().cloned() else {
            return self.err("expression expected");
        };
        match t.tok {
            Tok::Int(n) => {
                self.pos += 1;
                Ok(Expr::Lit(Value::from(n)))
            }
            Tok::Float(f) => {
                self.pos += 1;
                Ok(Expr::Lit(
                    Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null),
                ))
            }
            Tok::Str(s) => {
                self.pos += 1;
                Ok(Expr::Lit(Value::String(s)))
            }
            Tok::Param(p) => {
                self.pos += 1;
                Ok(Expr::Param(p, t.at))
            }
            Tok::Sym("(") => {
                self.pos += 1;
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            Tok::Sym("[") => {
                if matches!(
                    self.peek_at(1),
                    Some(Token {
                        tok: Tok::Ident(_),
                        ..
                    })
                ) && self.is_kw_at(2, "IN")
                {
                    return self.unsupported("list comprehension");
                }
                self.pos += 1;
                let mut v = Vec::new();
                if !self.is_sym("]") {
                    loop {
                        v.push(self.expr()?);
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.expect_sym("]")?;
                Ok(Expr::List(v))
            }
            Tok::Sym("{") => Ok(Expr::Map(self.map_entries()?)),
            Tok::Ident(name) => {
                let lower = name.to_ascii_lowercase();
                match lower.as_str() {
                    "true" => {
                        self.pos += 1;
                        return Ok(Expr::Lit(Value::Bool(true)));
                    }
                    "false" => {
                        self.pos += 1;
                        return Ok(Expr::Lit(Value::Bool(false)));
                    }
                    "null" => {
                        self.pos += 1;
                        return Ok(Expr::Lit(Value::Null));
                    }
                    "case" | "exists" => return self.unsupported(&name.to_uppercase()),
                    _ => {}
                }
                if matches!(
                    self.peek_at(1),
                    Some(Token {
                        tok: Tok::Sym("("),
                        ..
                    })
                ) {
                    if !FUNCTIONS.contains(&lower.as_str()) {
                        return self.unsupported(&format!("function {name}()"));
                    }
                    self.pos += 2;
                    if self.eat_sym("*") {
                        self.expect_sym(")")?;
                        return Ok(Expr::Call {
                            name: lower,
                            distinct: false,
                            args: Vec::new(),
                            star: true,
                        });
                    }
                    let distinct = self.eat_kw("DISTINCT");
                    let mut args = Vec::new();
                    if !self.is_sym(")") {
                        loop {
                            args.push(self.expr()?);
                            if !self.eat_sym(",") {
                                break;
                            }
                        }
                    }
                    self.expect_sym(")")?;
                    return Ok(Expr::Call {
                        name: lower,
                        distinct,
                        args,
                        star: false,
                    });
                }
                self.pos += 1;
                Ok(Expr::Var(name))
            }
            Tok::Sym(_) => self.err("expression expected"),
        }
    }
}
