// SPDX-License-Identifier: AGPL-3.0-only
//! 4QL recursive-descent parser.

use super::FqlError;
use super::ast::*;
use super::lexer::{Tok, Token, err, lex};
use crate::blob::Level;
use crate::doc::DocPath;
use serde_json::{Number, Value};

type R<T> = Result<T, FqlError>;

struct P<'s> {
    src: &'s str,
    toks: Vec<Token>,
    pos: usize,
    /// Alias of the root collection, once declared (FR-133).
    root: Option<String>,
    /// Aliases of the joined collections, in order.
    aliases: Vec<String>,
}

/// Words an alias cannot be: they start a path or a projection.
const RESERVED_ALIASES: [&str; 13] = [
    "D",
    "V",
    "G",
    "B",
    "DOC",
    "NOTE",
    "GRAPH",
    "BINARY",
    "META",
    "ID",
    "SCORE",
    "COLLECTION",
    "OWNER",
];
/// What may follow `alias.` in WHERE, ORDER BY and RETURN.
const AFTER_ALIAS: [&str; 12] = [
    "DOC",
    "D",
    "META",
    "NOTE",
    "V",
    "GRAPH",
    "G",
    "BINARY",
    "B",
    "ID",
    "SCORE",
    "COLLECTION",
];

pub(crate) fn parse(src: &str) -> R<Statement> {
    let toks = lex(src)?;
    let mut p = P {
        src,
        toks,
        pos: 0,
        root: None,
        aliases: Vec::new(),
    };
    if p.done() {
        return Err(err("4QL-SYNTAX-004", "empty statement", 0, 0));
    }
    let explain = p.eat_kw("EXPLAIN");
    // `IN DATABASE d <statement>`: runs the statement in another database, explicitly (FR-86).
    let database = if p.eat_kw("IN") {
        p.kw("DATABASE")?;
        Some(p.ident("database name")?)
    } else {
        None
    };
    let explain = explain || p.eat_kw("EXPLAIN");
    let kind = p.statement()?;
    let options = p.options()?;
    let _ = p.eat_sym(";");
    if !p.done() {
        let (at, len) = p.here();
        let code = if matches!(
            p.prev(),
            Some(Token {
                tok: Tok::Sym(";"),
                ..
            })
        ) {
            "4QL-SYNTAX-005"
        } else {
            "4QL-SYNTAX-001"
        };
        return Err(err(code, format!("unexpected {}", p.frag()), at, len));
    }
    Ok(Statement {
        explain,
        database,
        kind,
        options,
    })
}

impl P<'_> {
    fn done(&self) -> bool {
        self.pos >= self.toks.len()
    }
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }
    fn prev(&self) -> Option<&Token> {
        self.pos.checked_sub(1).and_then(|i| self.toks.get(i))
    }
    fn here(&self) -> (usize, usize) {
        match self.peek() {
            Some(t) => (t.at, t.len),
            None => (self.src.len(), 0),
        }
    }
    fn frag(&self) -> &str {
        let (at, len) = self.here();
        if len == 0 {
            "end of statement"
        } else {
            &self.src[at..at + len]
        }
    }
    fn fail<T>(&self, expected: &str) -> R<T> {
        let (at, len) = self.here();
        let mut e = err(
            "4QL-SYNTAX-001",
            format!("{expected} expected, found {}", self.frag()),
            at,
            len,
        );
        e.args.push((
            "detail".into(),
            format!("{expected} expected, found {}", self.frag()),
        ));
        Err(e)
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Ident(s), .. }) if s.eq_ignore_ascii_case(kw))
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        let yes = self.is_kw(kw);
        if yes {
            self.pos += 1;
        }
        yes
    }
    fn kw(&mut self, kw: &str) -> R<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            self.fail(kw)
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Sym(x), .. }) if *x == s)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        let yes = self.is_sym(s);
        if yes {
            self.pos += 1;
        }
        yes
    }
    /// `alias.` before a part word, when `alias` was declared: consumed, with its offset.
    fn alias_prefix(&mut self) -> Option<(String, usize)> {
        let Some(Token {
            tok: Tok::Ident(a),
            at,
            ..
        }) = self.peek()
        else {
            return None;
        };
        if self.root.as_ref() != Some(a) && !self.aliases.contains(a) {
            return None;
        }
        let dot = matches!(
            self.toks.get(self.pos + 1),
            Some(Token {
                tok: Tok::Sym("."),
                ..
            })
        );
        let part = matches!(self.toks.get(self.pos + 2), Some(Token { tok: Tok::Ident(w), .. })
            if AFTER_ALIAS.iter().any(|p| w.eq_ignore_ascii_case(p)));
        if !(dot && part) {
            return None;
        }
        let found = (a.clone(), *at);
        self.pos += 2;
        Some(found)
    }

    /// A joined alias not followed by `.`: consumed.
    fn alias_alone(&mut self) -> Option<String> {
        let Some(Token {
            tok: Tok::Ident(a), ..
        }) = self.peek()
        else {
            return None;
        };
        let next = self.toks.get(self.pos + 1).map(|t| &t.tok);
        if !self.aliases.contains(a) || next == Some(&Tok::Sym(".")) {
            return None;
        }
        let a = a.clone();
        self.pos += 1;
        Some(a)
    }

    /// An alias name at `at`, refused when reserved or already taken.
    fn check_alias(&self, name: &str, at: usize, len: usize) -> R<()> {
        let code = if RESERVED_ALIASES
            .iter()
            .any(|r| name.eq_ignore_ascii_case(r))
        {
            "4QL-JOIN-ALIAS-RESERVED"
        } else if self.root.as_deref() == Some(name) || self.aliases.iter().any(|a| a == name) {
            "4QL-JOIN-ALIAS-DUP"
        } else {
            return Ok(());
        };
        let mut e = err(code, format!("alias {name}"), at, len);
        e.args.push(("name".into(), name.to_owned()));
        Err(e)
    }

    /// `[AS a] {[LEFT] JOIN c [AS a] [ON ...] [USING ...]}` after the root collection (FR-133).
    fn joins(&mut self, scope: &Scope) -> R<Option<Box<JoinSpec>>> {
        let name_at = self.prev().map_or((0, 0), |t| (t.at, t.len));
        let root = if self.eat_kw("AS") {
            let at = self.here();
            Some((self.ident("alias")?, at))
        } else {
            None
        };
        let joining = self.is_kw("JOIN") || self.is_kw("LEFT");
        if !joining {
            if let Some((a, (at, len))) = root {
                self.check_alias(&a, at, len)?;
                self.root = Some(a);
            }
            return Ok(None);
        }
        let Scope::One(name) = scope else {
            let (at, len) = self.here();
            return Err(err("4QL-JOIN-SCOPE", "JOIN needs one collection", at, len));
        };
        if name.contains('.') {
            return Err(err(
                "4QL-JOIN-SCOPE",
                "JOIN within one database",
                name_at.0,
                name.len(),
            ));
        }
        let (root, (at, len)) = root.unwrap_or_else(|| (name.clone(), name_at));
        self.check_alias(&root, at, len)?;
        self.root = Some(root.clone());
        let mut joins = Vec::new();
        loop {
            let (start, start_len) = self.here();
            let left = self.eat_kw("LEFT");
            if left {
                self.kw("JOIN")?;
            } else if !self.eat_kw("JOIN") {
                break;
            }
            if joins.len() == MAX_JOINS {
                let mut e = err("4QL-JOIN-LIMIT", "too many joins", start, start_len);
                e.args.push(("limit".into(), MAX_JOINS.to_string()));
                return Err(e);
            }
            let coll_at = self.here().0;
            let collection = self.coll_name("collection name")?;
            if collection.contains('.') {
                return Err(err(
                    "4QL-JOIN-SCOPE",
                    "JOIN within one database",
                    coll_at,
                    collection.len(),
                ));
            }
            let (alias, (at, len)) = if self.eat_kw("AS") {
                let at = self.here();
                (self.ident("alias")?, at)
            } else {
                (collection.clone(), (coll_at, collection.len()))
            };
            self.check_alias(&alias, at, len)?;
            self.aliases.push(alias.clone());
            let mut on = Vec::new();
            if self.eat_kw("ON") {
                loop {
                    let a = self.on_side()?;
                    self.sym("=")?;
                    let b = self.on_side()?;
                    let earlier =
                        |x: &str| x != alias && (x == root || self.aliases.iter().any(|y| y == x));
                    let (outer, outer_path, inner_path) = if a.0 == alias && earlier(&b.0) {
                        (b.0, b.1, a.1)
                    } else if b.0 == alias && earlier(&a.0) {
                        (a.0, a.1, b.1)
                    } else {
                        let (at, len) = b.2;
                        return Err(err(
                            "4QL-JOIN-ON",
                            "ON compares this join with an earlier one",
                            at,
                            len,
                        ));
                    };
                    on.push(JoinOn {
                        outer,
                        outer_path,
                        inner_path,
                    });
                    if !self.eat_kw("AND") {
                        break;
                    }
                }
            }
            let (using, min_score) = if self.eat_kw("USING") {
                let using = if self.eat_kw("FUZZY") {
                    JoinUsing::Fuzzy
                } else {
                    self.kw("NEAR")?;
                    JoinUsing::Near
                };
                let min = if self.eat_kw("MIN") {
                    self.kw("SCORE")?;
                    Some(self.value()?)
                } else {
                    None
                };
                (using, min)
            } else {
                (JoinUsing::Exact, None)
            };
            // One outer per join keeps it a tree; an approximate match compares one value.
            let mixed = on.iter().any(|o| o.outer != on[0].outer);
            if mixed || (using != JoinUsing::Exact && on.len() > 1) {
                let detail = "ON compares one earlier alias; FUZZY and NEAR one value";
                return Err(err("4QL-JOIN-ON", detail, start, start_len));
            }
            joins.push(Join {
                left,
                collection,
                alias,
                on,
                using,
                min_score,
                at: start,
            });
        }
        Ok(Some(Box::new(JoinSpec { root, joins })))
    }

    /// `alias.DOC.path` (or `META`) of an `ON`: alias, path and span.
    fn on_side(&mut self) -> R<(String, DocPath, (usize, usize))> {
        let (at, len) = self.here();
        let alias = match self.peek() {
            Some(Token {
                tok: Tok::Ident(a), ..
            }) if !RESERVED_ALIASES.iter().any(|r| a.eq_ignore_ascii_case(r)) => a.clone(),
            _ => return Err(err("4QL-JOIN-ON", "ON sides are alias.DOC.path", at, len)),
        };
        self.pos += 1;
        self.sym(".")?;
        let path = if self.eat_kw("META") {
            self.meta_path()?
        } else {
            self.part("DOC")?;
            self.sym(".")?;
            self.doc_path()?
        };
        let end = self.prev().map_or(at, |t| t.at + t.len);
        let known = self.root.as_ref() == Some(&alias) || self.aliases.contains(&alias);
        if !known {
            return Err(err("4QL-JOIN-ON", "unknown alias", at, end - at));
        }
        Ok((alias, path, (at, end - at)))
    }

    /// `WHERE` with joins: each conjunct is about one alias (FR-135).
    fn where_cond(&mut self) -> R<Cond> {
        let c = self.cond()?;
        if self.aliases.is_empty() {
            return Ok(c);
        }
        group_joined(c)
    }

    /// `DOC`, `NOTE`, `GRAPH` or `BINARY`, or its alias `D`, `V`, `G` or `B` (FR-141).
    fn eat_part(&mut self, long: &str) -> bool {
        let short = match long {
            "DOC" => "D",
            "NOTE" => "V",
            "GRAPH" => "G",
            _ => "B",
        };
        self.eat_kw(long) || self.eat_kw(short)
    }
    fn part(&mut self, long: &str) -> R<()> {
        if self.eat_part(long) {
            Ok(())
        } else {
            self.fail(long)
        }
    }
    fn sym(&mut self, s: &str) -> R<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.fail(&format!("'{s}'"))
        }
    }
    /// Optional `REQUIRE MATCH` after a GRAPH text.
    fn require_match(&mut self) -> R<RequireMatch> {
        if self.eat_kw("REQUIRE") {
            self.kw("MATCH")?;
            Ok(RequireMatch::Yes)
        } else {
            Ok(RequireMatch::No)
        }
    }

    /// What follows `FIND` (also the body of `PROVE FIND`).
    fn find_after_keyword(&mut self) -> R<Find> {
        let kind = self.find_kind()?;
        let scope = if kind.is_none() {
            self.kw("IN")?;
            self.scope("collection name")?
        } else {
            Scope::All
        };
        let join = if kind.is_none() {
            self.joins(&scope)?
        } else {
            None
        };
        let filter = if self.eat_kw("WHERE") {
            Some(self.where_cond()?)
        } else {
            None
        };
        let ret = self.ret()?;
        let mut order = Vec::new();
        if self.eat_kw("ORDER") {
            self.kw("BY")?;
            loop {
                if let Some((alias, at)) = self.alias_prefix()
                    && self.root.as_ref() != Some(&alias)
                {
                    let mut e = err(
                        "4QL-JOIN-ORDER",
                        "ORDER BY only by the root",
                        at,
                        alias.len(),
                    );
                    e.args.push(("name".into(), alias));
                    return Err(e);
                }
                let key = if self.eat_kw("SCORE") {
                    OrderKey::Score
                } else if self.eat_kw("ID") {
                    OrderKey::Id
                } else {
                    OrderKey::Path(self.cond_path()?)
                };
                let desc = if self.eat_kw("DESC") {
                    true
                } else {
                    let _ = self.eat_kw("ASC");
                    false
                };
                order.push((key, desc));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let skip = if self.eat_kw("SKIP") {
            Some(self.int_arg()?)
        } else {
            None
        };
        let limit = if self.eat_kw("LIMIT") {
            Some(self.int_arg()?)
        } else {
            None
        };
        Ok(Find {
            scope,
            kind,
            filter,
            ret,
            order,
            skip,
            limit,
            join,
        })
    }

    fn with_payload(&mut self) -> R<bool> {
        if self.eat_kw("WITH") {
            self.kw("PAYLOAD")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn no_auto(&mut self) -> R<bool> {
        if self.eat_kw("NO") {
            self.kw("AUTO")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn prev_is_dot(&self) -> bool {
        matches!(
            self.prev(),
            Some(Token {
                tok: Tok::Sym("."),
                ..
            })
        )
    }

    /// Collection name, optionally qualified by a database: `coll` or `db.coll` (FR-85).
    fn coll_name(&mut self, what: &str) -> R<String> {
        let first = self.ident(what)?;
        if !self.eat_sym(".") {
            return Ok(first);
        }
        let coll = self.ident(what)?;
        if self.eat_sym(".") {
            let (at, len) = self.here();
            return Err(err(
                "4QL-SYNTAX-001",
                "a name has at most database.collection",
                at,
                len,
            ));
        }
        Ok(format!("{first}.{coll}"))
    }

    fn ident(&mut self, what: &str) -> R<String> {
        match self.peek() {
            Some(Token {
                tok: Tok::Ident(s), ..
            }) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.fail(what),
        }
    }

    fn statement(&mut self) -> R<Stmt> {
        let first = self.peek().cloned();
        if self.eat_kw("CHECK") {
            self.kw("GRAPH")?;
            let collection = self.on_collection()?;
            let kind = if self.eat_kw("KIND") {
                match self.peek() {
                    Some(Token {
                        tok: Tok::Ident(s), ..
                    }) => {
                        let k = s.to_ascii_lowercase();
                        self.pos += 1;
                        Some(k)
                    }
                    _ => return self.fail("a kind such as metrics or violations"),
                }
            } else {
                None
            };
            let top = if self.eat_kw("TOP") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Stmt::CheckGraph {
                collection,
                kind,
                top,
            });
        }
        if self.eat_kw("CREATE") {
            if self.eat_kw("DATABASE") {
                let if_not_exists = if self.eat_kw("IF") {
                    self.kw("NOT")?;
                    self.kw("EXISTS")?;
                    true
                } else {
                    false
                };
                return Ok(Stmt::CreateDatabase {
                    name: self.ident("database name")?,
                    if_not_exists,
                });
            }
            if self.eat_kw("COLLECTION") {
                let if_not_exists = if self.eat_kw("IF") {
                    self.kw("NOT")?;
                    self.kw("EXISTS")?;
                    true
                } else {
                    false
                };
                let name = self.coll_name("collection name")?;
                let compression = self.opt_compression()?;
                return Ok(Stmt::CreateCollection {
                    name,
                    if_not_exists,
                    compression,
                });
            }
            let unique = self.eat_kw("UNIQUE");
            if self.eat_kw("INDEX") {
                let name = if self.is_kw("ON") {
                    None
                } else {
                    Some(self.ident("index name")?)
                };
                self.kw("ON")?;
                let collection = self.coll_name("collection name")?;
                self.sym("(")?;
                let path = self.doc_path()?;
                self.sym(")")?;
                return Ok(Stmt::CreateIndex {
                    unique,
                    name,
                    collection,
                    path,
                });
            }
            if !unique && self.eat_kw("USER") {
                let name = self.ident("user name")?;
                self.kw("PASSWORD")?;
                let password = self.text_arg()?;
                self.kw("ROLE")?;
                let role = self.role()?;
                return Ok(Stmt::CreateUser {
                    name,
                    password,
                    role,
                });
            }
            if !unique && self.eat_kw("TOKEN") {
                self.kw("FOR")?;
                let user = self.ident("user name")?;
                let expires = if self.eat_kw("EXPIRES") {
                    Some(self.text_arg()?)
                } else {
                    None
                };
                return Ok(Stmt::CreateToken { user, expires });
            }
            return self.fail("COLLECTION, INDEX, USER or TOKEN");
        }
        if self.eat_kw("ALTER") {
            if self.eat_kw("COLLECTION") {
                let name = self.coll_name("collection name")?;
                self.kw("SET")?;
                let Some(compression) = self.opt_compression()? else {
                    return self.fail("COMPRESSION");
                };
                return Ok(Stmt::AlterCollection { name, compression });
            }
            self.kw("USER")?;
            let name = self.ident("user name")?;
            self.kw("SET")?;
            if self.eat_kw("ROLE") {
                return Ok(Stmt::AlterUserRole {
                    name,
                    role: self.role()?,
                });
            }
            self.kw("PASSWORD")?;
            return Ok(Stmt::AlterUserPassword {
                name,
                password: self.text_arg()?,
            });
        }
        if self.eat_kw("DROP") {
            if self.is_kw("GRAPH") {
                return self.graph_rule(false);
            }
            if self.eat_kw("DATABASE") {
                let name = self.ident("database name")?;
                // Destructive: the name must be repeated (DB-CONFIRM checks it matches).
                self.kw("CONFIRM")?;
                return Ok(Stmt::DropDatabase {
                    name,
                    confirm: self.text_arg()?,
                });
            }
            if self.eat_kw("COLLECTION") {
                let if_exists = if self.eat_kw("IF") {
                    self.kw("EXISTS")?;
                    true
                } else {
                    false
                };
                return Ok(Stmt::DropCollection {
                    name: self.coll_name("collection name")?,
                    if_exists,
                });
            }
            if self.eat_kw("INDEX") {
                let name = self.ident("index name")?;
                self.kw("ON")?;
                return Ok(Stmt::DropIndex {
                    name,
                    collection: self.coll_name("collection name")?,
                });
            }
            self.kw("USER")?;
            return Ok(Stmt::DropUser {
                name: self.ident("user name")?,
            });
        }
        if self.eat_kw("REBUILD") {
            self.kw("INDEX")?;
            let name = self.ident("index name")?;
            self.kw("ON")?;
            return Ok(Stmt::RebuildIndex {
                name,
                collection: self.coll_name("collection name")?,
            });
        }
        if self.eat_kw("SHOW") {
            if self.eat_kw("ONTOLOGY") {
                let collection = self.on_collection()?;
                return Ok(Stmt::ShowOntology { collection });
            }
            if self.eat_kw("SECRETS") {
                let collection = self.on_collection()?;
                return Ok(Stmt::Derive(DeriveCmd::ShowSecrets { collection }));
            }
            if self.eat_kw("GRAPH") {
                self.kw("RULES")?;
                let collection = self.on_collection()?;
                return Ok(Stmt::Derive(DeriveCmd::ShowRules { collection }));
            }
            if self.eat_kw("DATABASES") {
                return Ok(Stmt::ShowDatabases);
            }
            if self.eat_kw("SLOW") {
                return Ok(Stmt::ShowSlow);
            }
            if self.eat_kw("COLLECTIONS") {
                return Ok(Stmt::ShowCollections);
            }
            if self.eat_kw("INDEXES") {
                self.kw("ON")?;
                return Ok(Stmt::ShowIndexes {
                    collection: self.coll_name("collection name")?,
                });
            }
            if self.eat_kw("USERS") {
                return Ok(Stmt::ShowUsers);
            }
            self.kw("TOKENS")?;
            let user = if self.eat_kw("FOR") {
                Some(self.ident("user name")?)
            } else {
                None
            };
            return Ok(Stmt::ShowTokens { user });
        }
        if self.eat_kw("DESCRIBE") {
            return Ok(Stmt::Describe {
                name: self.coll_name("collection name")?,
            });
        }
        if self.eat_kw("INSERT") {
            self.kw("INTO")?;
            let collection = self.coll_name("collection name")?;
            let mut records = vec![self.record_parts()?];
            while self.eat_sym(",") {
                records.push(self.record_parts()?);
            }
            return Ok(Stmt::Insert {
                collection,
                records,
            });
        }
        if self.eat_kw("FIND") {
            return Ok(Stmt::Find(self.find_after_keyword()?));
        }
        if self.eat_kw("GET") {
            self.kw("FROM")?;
            let collection = self.coll_name("collection name")?;
            self.kw("ID")?;
            let id = self.text_arg()?;
            let ret = self.ret()?;
            return Ok(Stmt::Get {
                collection,
                id,
                ret,
            });
        }
        if self.eat_kw("UPDATE") {
            let scope = self.scope("collection name")?;
            let join = self.joins(&scope)?;
            let target = self.target("4QL-UNSAFE-UPDATE", scope.one().unwrap_or_default())?;
            let if_version = if self.eat_kw("IF") {
                self.kw("VERSION")?;
                Some(self.int_arg()?)
            } else {
                None
            };
            let mut actions = vec![self.update_action()?];
            while self.eat_sym(",") {
                actions.push(self.update_action()?);
            }
            let expect = if self.eat_kw("EXPECT") {
                Some(self.int_arg()?)
            } else {
                None
            };
            let max = if self.eat_kw("MAX") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Stmt::Update {
                scope,
                target,
                if_version,
                actions,
                expect,
                max,
                join,
            });
        }
        if self.eat_kw("DELETE") {
            self.kw("FROM")?;
            let scope = self.scope("collection name")?;
            let join = self.joins(&scope)?;
            let target = self.target("4QL-UNSAFE-DELETE", scope.one().unwrap_or_default())?;
            let expect = if self.eat_kw("EXPECT") {
                Some(self.int_arg()?)
            } else {
                None
            };
            let max = if self.eat_kw("MAX") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Stmt::Delete {
                scope,
                target,
                expect,
                max,
                join,
            });
        }
        if self.eat_kw("GRAPH") {
            self.kw("WRITE")?;
            let at = self.here().0;
            let text = Text {
                arg: self.text_arg()?,
                offset: at,
            };
            let expect = if self.eat_kw("EXPECT") {
                Some(self.int_arg()?)
            } else {
                None
            };
            let max = if self.eat_kw("MAX") {
                Some(self.int_arg()?)
            } else {
                None
            };
            let force = self.eat_kw("FORCE");
            return Ok(Stmt::GraphWrite {
                text,
                expect,
                max,
                force,
            });
        }
        if self.eat_kw("FETCH") {
            self.part("BINARY")?;
            self.kw("FROM")?;
            let collection = self.coll_name("collection name")?;
            self.kw("ID")?;
            let id = self.text_arg()?;
            let range = if self.eat_kw("RANGE") {
                let a = self.int_arg()?;
                self.sym("..")?;
                Some((a, self.int_arg()?))
            } else {
                None
            };
            let to = if self.eat_kw("TO") {
                Some(self.text_arg()?)
            } else {
                None
            };
            return Ok(Stmt::FetchBinary {
                collection,
                id,
                range,
                to,
            });
        }
        if self.eat_kw("CYPHER") {
            let text = self.text()?;
            let derived = self.with_derived()?;
            return Ok(Stmt::Cypher { text, derived });
        }
        if self.eat_kw("USE") {
            return Ok(Stmt::Use {
                name: self.ident("database name")?,
            });
        }
        if self.eat_kw("GRANT") {
            let role = self.role()?;
            self.kw("ON")?;
            self.kw("DATABASE")?;
            let database = self.ident("database name")?;
            self.kw("TO")?;
            return Ok(Stmt::Grant {
                role,
                database,
                user: self.ident("user name")?,
            });
        }
        if self.eat_kw("REVOKE") {
            if self.eat_kw("ON") {
                self.kw("DATABASE")?;
                let database = self.ident("database name")?;
                self.kw("FROM")?;
                return Ok(Stmt::Revoke {
                    database,
                    user: self.ident("user name")?,
                });
            }
            self.kw("TOKEN")?;
            return Ok(Stmt::RevokeToken {
                id: self.text_arg()?,
            });
        }
        if self.eat_kw("SET") {
            if self.eat_kw("VERBOSITY") {
                return Ok(Stmt::Set(Setting::Verbosity(self.verbosity()?)));
            }
            if self.eat_kw("LANGUAGE") {
                return Ok(Stmt::Set(Setting::Language(self.plain_string()?)));
            }
            if self.eat_kw("FORMAT") {
                return Ok(Stmt::Set(Setting::Format(self.format()?)));
            }
            return self.fail("VERBOSITY, LANGUAGE or FORMAT");
        }
        if self.eat_kw("HELP") {
            let topic = match self.peek() {
                Some(Token {
                    tok: Tok::Ident(s), ..
                }) => {
                    let mut t = s.to_ascii_uppercase();
                    self.pos += 1;
                    // Two-word topics such as HELP CREATE COLLECTION or HELP FETCH BINARY.
                    if let Some(Token {
                        tok: Tok::Ident(s2),
                        ..
                    }) = self.peek()
                        && !["VERBOSITY", "LANGUAGE", "FORMAT"]
                            .contains(&s2.to_ascii_uppercase().as_str())
                    {
                        t = format!("{t} {}", s2.to_ascii_uppercase());
                        self.pos += 1;
                    }
                    Some(t)
                }
                _ => None,
            };
            return Ok(Stmt::Help { topic });
        }
        if self.eat_kw("STATS") {
            return Ok(Stmt::Stats);
        }
        if self.eat_kw("DISCOVER") {
            let collection = if self.eat_kw("ON") {
                Some(self.coll_name("collection name")?)
            } else {
                None
            };
            let kind = if self.eat_kw("KIND") {
                match self.peek() {
                    Some(Token {
                        tok: Tok::Ident(s), ..
                    }) => {
                        let k = s.to_ascii_lowercase();
                        self.pos += 1;
                        Some(k)
                    }
                    _ => return self.fail("a kind such as entity or dependency"),
                }
            } else {
                None
            };
            let top = if self.eat_kw("TOP") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Stmt::Discover {
                collection,
                kind,
                top,
            });
        }
        if self.eat_kw("RELATED") {
            self.kw("TO")?;
            let collection = self.coll_name("collection name")?;
            self.kw("ID")?;
            let id = self.text_arg()?;
            let top = if self.eat_kw("TOP") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Stmt::Related {
                collection,
                id,
                top,
            });
        }
        if self.eat_kw("REGENERATE") {
            self.kw("GRAPH")?;
            let collection = self.on_collection()?;
            return Ok(Stmt::Derive(DeriveCmd::Regenerate { collection }));
        }
        let mark = self.is_kw("MARK");
        if self.eat_kw("MARK") || self.eat_kw("UNMARK") {
            self.kw("SECRET")?;
            let collection = self.coll_name("collection name")?;
            self.sym("(")?;
            let path = self.doc_path()?.as_string();
            self.sym(")")?;
            return Ok(Stmt::Derive(DeriveCmd::Secret {
                collection,
                path,
                mark,
            }));
        }
        if self.eat_kw("DERIVE") {
            if self.eat_kw("STATUS") {
                return Ok(Stmt::Derive(DeriveCmd::Status));
            }
            self.kw("REBUILD")?;
            let collection = if matches!(self.peek(), Some(Token { tok: Tok::Ident(s), .. }) if !is_option_kw(s))
            {
                Some(self.coll_name("collection name")?)
            } else {
                None
            };
            return Ok(Stmt::Derive(DeriveCmd::Rebuild { collection }));
        }
        let pin = self.is_kw("PIN");
        if self.eat_kw("PIN") {
            return self.graph_rule(pin);
        }
        if self.eat_kw("EVIDENCE") {
            let cmd = if self.eat_kw("STATUS") {
                EvidenceCmd::Status
            } else if self.eat_kw("CHECKPOINT") {
                EvidenceCmd::Checkpoint
            } else if self.eat_kw("CHECK") {
                let coll = matches!(self.peek(), Some(Token { tok: Tok::Ident(s), .. }) if !is_option_kw(s));
                EvidenceCmd::Check(if coll {
                    Some(self.coll_name("collection name")?)
                } else {
                    None
                })
            } else {
                return self.fail("STATUS, CHECKPOINT or CHECK");
            };
            return Ok(Stmt::Evidence(cmd));
        }
        if self.eat_kw("PROVE") {
            if self.eat_kw("FIND") {
                let find = self.find_after_keyword()?;
                let payload = self.with_payload()?;
                return Ok(Stmt::ProveFind { find, payload });
            }
            if self.eat_kw("INSIGHT") {
                let id = self.text_arg()?;
                self.kw("ON")?;
                let collection = self.coll_name("collection name")?;
                return Ok(Stmt::ProveInsight { collection, id });
            }
            let absence = self.eat_kw("ABSENCE");
            self.kw("RECORD")?;
            self.kw("FROM")?;
            let collection = self.coll_name("collection name")?;
            self.kw("ID")?;
            let id = self.text_arg()?;
            if absence {
                return Ok(Stmt::ProveAbsence { collection, id });
            }
            let payload = self.with_payload()?;
            return Ok(Stmt::ProveRecord {
                collection,
                id,
                payload,
            });
        }
        if self.eat_kw("REINDEX") {
            let collection = if matches!(self.peek(), Some(Token { tok: Tok::Ident(s), .. }) if !is_option_kw(s))
            {
                Some(self.coll_name("collection name")?)
            } else {
                None
            };
            return Ok(Stmt::Reindex { collection });
        }
        if self.eat_kw("COMPACT") {
            return Ok(Stmt::Compact);
        }
        if self.eat_kw("EXPORT") {
            let scope = if self.is_kw("TO") || self.is_kw("WHERE") {
                None
            } else {
                Some(self.scope("collection name")?)
            };
            let filter = if self.eat_kw("WHERE") {
                Some(self.cond()?)
            } else {
                None
            };
            self.kw("TO")?;
            return Ok(Stmt::Export {
                scope,
                filter,
                target: self.text_arg()?,
            });
        }
        if self.eat_kw("IMPORT") {
            self.kw("FROM")?;
            let source = self.text_arg()?;
            let mut renames = Vec::new();
            while self.eat_kw("RENAME") {
                self.kw("COLLECTION")?;
                let from = self.ident("collection name")?;
                self.kw("TO")?;
                renames.push((from, self.ident("collection name")?));
            }
            let dry_run = if self.eat_kw("DRY") {
                self.kw("RUN")?;
                true
            } else {
                false
            };
            return Ok(Stmt::Import {
                source,
                renames,
                dry_run,
            });
        }
        if self.eat_kw("BACKUP") {
            self.kw("TO")?;
            let target = self.text_arg()?;
            let binaries = if self.eat_kw("BINARIES") {
                self.kw("TO")?;
                Some(self.text_arg()?)
            } else {
                None
            };
            return Ok(Stmt::Backup { target, binaries });
        }
        let (at, len) = first.map_or((0, 0), |t| (t.at, t.len));
        Err(err("4QL-SYNTAX-004", "unknown statement", at, len))
    }

    fn options(&mut self) -> R<Options> {
        let mut o = Options::default();
        loop {
            if self.eat_kw("VERBOSITY") {
                o.verbosity = Some(self.verbosity()?);
            } else if self.eat_kw("LANGUAGE") {
                o.language = Some(self.plain_string()?);
            } else if self.eat_kw("FORMAT") {
                o.format = Some(self.format()?);
            } else {
                return Ok(o);
            }
        }
    }

    fn verbosity(&mut self) -> R<Verbosity> {
        let (at, len) = self.here();
        let name = self.ident("verbosity")?;
        Verbosity::parse(&name)
            .ok_or_else(|| with_name(err("4QL-VERBOSITY", "unknown verbosity", at, len), &name))
    }

    fn format(&mut self) -> R<Format> {
        let (at, len) = self.here();
        let name = self.ident("format")?;
        match name.to_ascii_lowercase().as_str() {
            "text" => Ok(Format::Text),
            "json" => Ok(Format::Json),
            _ => Err(with_name(
                err("4QL-FORMAT", "unknown format", at, len),
                &name,
            )),
        }
    }

    fn role(&mut self) -> R<Role> {
        let (at, len) = self.here();
        let name = self.ident("role")?;
        Role::parse(&name)
            .ok_or_else(|| with_name(err("AUTH-ROLE", "unknown role", at, len), &name))
    }

    fn opt_compression(&mut self) -> R<Option<Level>> {
        if !self.eat_kw("COMPRESSION") {
            return Ok(None);
        }
        let (at, len) = self.here();
        let name = self.ident("compression level")?;
        Level::parse(&name).map(Some).ok_or_else(|| {
            with_name(
                err("4QL-COMPRESSION", "unknown compression level", at, len),
                &name,
            )
        })
    }

    fn plain_string(&mut self) -> R<String> {
        match self.peek() {
            Some(Token {
                tok: Tok::Str(s), ..
            }) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.fail("quoted text"),
        }
    }

    /// A string, `$$` text or parameter.
    fn text(&mut self) -> R<Text> {
        match self.peek().cloned() {
            Some(Token {
                tok: Tok::Str(s),
                at,
                ..
            }) => {
                self.pos += 1;
                Ok(Text {
                    arg: Arg::Lit(Value::String(s)),
                    offset: at + 1,
                })
            }
            Some(Token {
                tok: Tok::Dollar(s),
                at,
                ..
            }) => {
                self.pos += 1;
                Ok(Text {
                    arg: Arg::Lit(Value::String(s)),
                    offset: at + 2,
                })
            }
            Some(Token {
                tok: Tok::Param(n),
                at,
                ..
            }) => {
                self.pos += 1;
                Ok(Text {
                    arg: Arg::Param(n, at),
                    offset: at,
                })
            }
            _ => self.fail("text, $$ text $$ or $parameter"),
        }
    }

    fn text_arg(&mut self) -> R<Arg> {
        Ok(self.text()?.arg)
    }

    fn int_arg(&mut self) -> R<Arg> {
        match self.peek().cloned() {
            Some(Token {
                tok: Tok::Int(n), ..
            }) if n >= 0 => {
                self.pos += 1;
                Ok(Arg::Lit(Value::from(n)))
            }
            Some(Token {
                tok: Tok::Param(n),
                at,
                ..
            }) => {
                self.pos += 1;
                Ok(Arg::Param(n, at))
            }
            _ => self.fail("non-negative integer or $parameter"),
        }
    }

    /// JSON object (raw text parsed with serde_json) or parameter.
    fn json_or_param(&mut self) -> R<Arg> {
        if let Some(Token {
            tok: Tok::Param(n),
            at,
            ..
        }) = self.peek().cloned()
        {
            self.pos += 1;
            return Ok(Arg::Param(n, at));
        }
        if !self.is_sym("{") {
            return self.fail("JSON object or $parameter");
        }
        Ok(Arg::Lit(self.raw_json()?))
    }

    fn raw_json(&mut self) -> R<Value> {
        let start = self.here().0;
        let end = json_end(self.src, start);
        let text = &self.src[start..end];
        let v: Value = serde_json::from_str(text).map_err(|e| {
            let mut x = err("4QL-DOC-JSON", e.to_string(), start, end - start);
            x.args.push(("detail".into(), e.to_string()));
            x
        })?;
        while self.peek().is_some_and(|t| t.at < end) {
            self.pos += 1;
        }
        Ok(v)
    }

    /// Any JSON value or parameter (SET DOC.x = value, conditions).
    fn value(&mut self) -> R<Arg> {
        let Some(t) = self.peek().cloned() else {
            return self.fail("value");
        };
        let v = match t.tok {
            Tok::Param(n) => {
                self.pos += 1;
                return Ok(Arg::Param(n, t.at));
            }
            Tok::Sym("{") | Tok::Sym("[") if self.is_json_start() => {
                return Ok(Arg::Lit(self.raw_json()?));
            }
            Tok::Sym("[") => {
                self.pos += 1;
                let mut items = Vec::new();
                if !self.is_sym("]") {
                    loop {
                        match self.value()? {
                            Arg::Lit(v) => items.push(v),
                            Arg::Param(..) => {
                                return self
                                    .fail("literal (use one $parameter for the whole list)");
                            }
                        }
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.sym("]")?;
                return Ok(Arg::Lit(Value::Array(items)));
            }
            Tok::Str(s) => Value::String(s),
            Tok::Int(n) => Value::from(n),
            Tok::Float(f) => Number::from_f64(f).map_or(Value::Null, Value::Number),
            Tok::Sym("-") => {
                self.pos += 1;
                return match self.peek().map(|t| t.tok.clone()) {
                    Some(Tok::Int(n)) => {
                        self.pos += 1;
                        Ok(Arg::Lit(Value::from(-n)))
                    }
                    Some(Tok::Float(f)) => {
                        self.pos += 1;
                        Ok(Arg::Lit(
                            Number::from_f64(-f).map_or(Value::Null, Value::Number),
                        ))
                    }
                    _ => self.fail("number"),
                };
            }
            Tok::Ident(ref s) if s.eq_ignore_ascii_case("true") => Value::Bool(true),
            Tok::Ident(ref s) if s.eq_ignore_ascii_case("false") => Value::Bool(false),
            Tok::Ident(ref s) if s.eq_ignore_ascii_case("null") => Value::Null,
            Tok::Ident(ref s)
                if ["doc", "meta", "binary"]
                    .iter()
                    .any(|k| s.eq_ignore_ascii_case(k)) =>
            {
                return self.fail("literal or $parameter (field-to-field comparison is not supported; use CYPHER)");
            }
            _ => return self.fail("value"),
        };
        self.pos += 1;
        Ok(Arg::Lit(v))
    }

    /// A `{` or `[` that starts strict JSON (double-quoted keys/strings).
    fn is_json_start(&self) -> bool {
        let start = self.here().0;
        let end = json_end(self.src, start);
        serde_json::from_str::<Value>(&self.src[start..end]).is_ok() || self.is_sym("{")
    }

    /// A path segment after a dot: an identifier, or a digit-led key such as `1_conexao`.
    fn segment(&mut self) -> R<String> {
        let Some(Token {
            tok: Tok::Int(_),
            at,
            len,
        }) = self.peek().cloned()
        else {
            return self.ident("field name");
        };
        let mut end = at + len;
        self.pos += 1;
        while let Some(Token {
            tok: Tok::Ident(_) | Tok::Int(_),
            at: a,
            len: l,
        }) = self.peek().cloned()
        {
            if a != end {
                break;
            }
            end = a + l;
            self.pos += 1;
        }
        Ok(self.src[at..end].to_owned())
    }

    /// `[ON c]`.
    fn on_collection(&mut self) -> R<Option<String>> {
        if self.eat_kw("ON") {
            self.coll_name("collection name").map(Some)
        } else {
            Ok(None)
        }
    }

    /// `GRAPH RULE path ON c`, after `PIN` or `DROP`.
    fn graph_rule(&mut self, pin: bool) -> R<Stmt> {
        self.kw("GRAPH")?;
        self.kw("RULE")?;
        let path = self.doc_path()?.as_string();
        self.kw("ON")?;
        let collection = self.coll_name("collection name")?;
        Ok(Stmt::Derive(DeriveCmd::Rule {
            path,
            collection,
            pin,
        }))
    }

    fn doc_path(&mut self) -> R<DocPath> {
        let (at, _) = self.here();
        let mut parts = vec![self.ident("field name")?];
        while self.eat_sym(".") {
            parts.push(self.segment()?);
        }
        let end = self.prev().map_or(at, |t| t.at + t.len);
        DocPath::parse(&parts.join(".")).map_err(|_| {
            with_name(
                err("4QL-PATH", "invalid path", at, end - at),
                &parts.join("."),
            )
        })
    }

    /// `DOC.path`.
    fn doc_ref(&mut self) -> R<DocPath> {
        self.part("DOC")?;
        self.sym(".")?;
        self.doc_path()
    }

    fn record_parts(&mut self) -> R<RecordParts> {
        let start = self.here();
        let (mut doc, mut note, mut graph, mut binary) = (None, None, None, None);
        let mut require = RequireMatch::No;
        let mut no_auto = false;
        loop {
            if self.eat_part("DOC") {
                doc = Some(self.json_or_param()?);
            } else if self.eat_part("NOTE") {
                note = Some(self.text()?);
            } else if self.eat_part("GRAPH") {
                graph = Some(self.text()?);
                require = self.require_match()?;
                no_auto = self.no_auto()?;
            } else if self.eat_part("BINARY") {
                self.kw("STREAM")?;
                let source = self.text_arg()?;
                binary = Some(BinarySpec {
                    source,
                    compression: self.opt_compression()?,
                });
            } else {
                break;
            }
        }
        let missing = |name: &str| {
            let end = self.prev().map_or(start.0, |t| t.at + t.len);
            let mut e = err(
                "4QL-RECORD-MISSING-PART",
                format!("record without {name}"),
                start.0,
                end.saturating_sub(start.0),
            );
            e.args.push(("name".into(), name.into()));
            e
        };
        let doc = doc.ok_or_else(|| missing("DOC"))?;
        let note = note.ok_or_else(|| missing("NOTE"))?;
        Ok(RecordParts {
            doc,
            note,
            graph,
            no_auto,
            binary,
            require,
            origin: None,
        })
    }

    fn ret(&mut self) -> R<Vec<Projection>> {
        let mut v = Vec::new();
        if !self.eat_kw("RETURN") {
            return Ok(v);
        }
        loop {
            let (alias, p) = if let Some((a, _)) = self.alias_prefix() {
                (Some(a), self.projection()?)
            } else if let Some(a) = self.alias_alone() {
                // A joined alias alone: the documents of its records.
                (Some(a), Projection::Doc)
            } else {
                (None, self.projection()?)
            };
            v.push(match alias {
                Some(a) if self.root.as_ref() != Some(&a) => Projection::Joined(a, Box::new(p)),
                _ => p,
            });
            if !self.eat_sym(",") {
                return Ok(v);
            }
        }
    }

    /// One `RETURN` item.
    fn projection(&mut self) -> R<Projection> {
        Ok({
            if self.eat_part("DOC") {
                if self.eat_sym(".") {
                    Projection::Path(self.doc_path()?)
                } else {
                    Projection::Doc
                }
            } else if self.eat_kw("META") {
                Projection::Path(self.meta_path()?)
            } else if self.eat_part("NOTE") {
                if self.eat_sym(".") {
                    if !self.eat_kw("passages") {
                        return self.fail("passages");
                    }
                    Projection::NotePassages
                } else {
                    Projection::Note
                }
            } else if self.eat_part("GRAPH") {
                Projection::Graph
            } else if self.eat_kw("SCORE") {
                Projection::Score
            } else if self.eat_kw("ID") {
                Projection::Id
            } else if self.eat_part("BINARY") {
                if self.eat_sym(".") {
                    Projection::Binary(Some(self.ident("binary field")?))
                } else {
                    Projection::Binary(None)
                }
            } else if self.eat_kw("COLLECTION") {
                Projection::Collection
            } else if self.eat_kw("OWNER") {
                Projection::Owner
            } else if matches!(self.peek().map(|t| &t.tok), Some(Tok::Ident(_))) {
                // Bare field (FR-74): `FIND COLLECTIONS RETURN name`.
                Projection::Path(self.doc_path()?)
            } else {
                return self
                    .fail("DOC, DOC.field, META.field, NOTE, GRAPH, SCORE, ID, COLLECTION, OWNER or BINARY");
            }
        })
    }

    /// Contextual word after `FIND` (FR-74): `COLLECTIONS | BINARIES | INDEXES |`
    /// `NODES | RELATIONSHIPS | PASSAGES | CHUNKS`; anything else keeps `FIND IN`.
    fn find_kind(&mut self) -> R<Option<FindKind>> {
        let Some(t) = self.peek() else {
            return Ok(None);
        };
        let Tok::Ident(k) = &t.tok else {
            return Ok(None);
        };
        let kind = match k.to_ascii_uppercase().as_str() {
            "COLLECTIONS" => FindKind::Collections,
            "BINARIES" => FindKind::Binaries,
            "INDEXES" => FindKind::Indexes,
            "NODES" => FindKind::Nodes,
            "RELATIONSHIPS" => FindKind::Relationships,
            "PASSAGES" => FindKind::Passages,
            "CHUNKS" => FindKind::Chunks,
            _ => return Ok(None),
        };
        self.pos += 1;
        Ok(Some(kind))
    }

    /// `.x` after `META`: the reserved key `_x` (FR-75), shared by WHERE, ORDER BY and RETURN.
    fn meta_path(&mut self) -> R<DocPath> {
        self.sym(".")?;
        let mut f = self.ident("metadata field")?;
        // `META.binary.size` ≡ `DOC._binary.size`: only the first segment gets the `_`.
        while self.eat_sym(".") {
            f.push('.');
            f.push_str(&self.ident("metadata field")?);
        }
        let (at, _) = self.here();
        let start = at.saturating_sub(f.len());
        DocPath::parse(&format!("_{f}")).map_err(|_| {
            with_name(
                err("4QL-PATH", "invalid path", start, f.len()),
                &format!("META.{f}"),
            )
        })
    }

    /// Path of a WHERE/ORDER BY atom (FR-74/FR-75): `DOC.x`, `META.x` ≡ `DOC._x`,
    /// `BINARY.x`, or a bare dotted path for `FIND <kind>`.
    fn cond_path(&mut self) -> R<DocPath> {
        if self.eat_part("DOC") {
            self.sym(".")?;
            return self.doc_path();
        }
        if self.eat_kw("META") {
            return self.meta_path();
        }
        if self.eat_part("BINARY") {
            self.sym(".")?;
            let f = self.ident("binary field")?;
            let (at, _) = self.here();
            let start = at.saturating_sub(f.len());
            return DocPath::parse(&format!("binary.{f}")).map_err(|_| {
                with_name(
                    err("4QL-PATH", "invalid path", start, f.len()),
                    &format!("BINARY.{f}"),
                )
            });
        }
        self.doc_path()
    }

    fn target(&mut self, unsafe_code: &str, collection: &str) -> R<Target> {
        if self.eat_kw("ID") {
            return Ok(Target::Id(self.text_arg()?));
        }
        if self.eat_kw("WHERE") {
            return Ok(Target::Where(self.where_cond()?));
        }
        if self.eat_kw("ALL") {
            return Ok(Target::All);
        }
        let (at, len) = self.here();
        let mut e = err(unsafe_code, "statement without ID, WHERE or ALL", at, len);
        e.args.push(("collection".into(), collection.to_owned()));
        Err(e)
    }

    /// Scope selector (FR-66): `*` | collection list | quoted pattern / $param.
    fn scope(&mut self, what: &str) -> R<Scope> {
        if self.eat_sym("*") {
            return Ok(Scope::All);
        }
        let is_pattern = match self.peek() {
            Some(t) => matches!(
                t.tok,
                super::lexer::Tok::Str(_) | super::lexer::Tok::Param(_)
            ),
            None => false,
        };
        if is_pattern {
            let at = self.peek().map(|t| t.at).unwrap_or(0);
            let a = self.text_arg()?;
            return Ok(match a {
                Arg::Lit(Value::String(s)) => Scope::Pattern(s),
                Arg::Param(n, _) => Scope::PatternArg(n),
                other => {
                    return Err(super::lexer::err(
                        "4QL-SYNTAX-001",
                        format!("collection pattern expected, got {other:?}"),
                        at,
                        1,
                    ));
                }
            });
        }
        let db = self.ident(what)?;
        if self.eat_sym(".") && self.eat_sym("*") {
            // `db.*`: every collection of one named database (FR-86).
            return Ok(Scope::Pattern(format!("{db}.*")));
        }
        self.pos -= usize::from(self.prev_is_dot());
        self.pos -= 1;
        let first = self.coll_name(what)?;
        if self.eat_sym(",") {
            let mut list = vec![first];
            loop {
                list.push(self.coll_name(what)?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            Ok(Scope::List(list))
        } else {
            Ok(Scope::One(first))
        }
    }

    fn update_action(&mut self) -> R<UpdateAction> {
        if self.eat_kw("SET") {
            let path = self.doc_ref()?;
            self.sym("=")?;
            return Ok(UpdateAction::Set(path, self.value()?));
        }
        if self.eat_kw("UNSET") {
            return Ok(UpdateAction::Unset(self.doc_ref()?));
        }
        if self.eat_kw("REPLACE") {
            self.part("DOC")?;
            return Ok(UpdateAction::ReplaceDoc(self.json_or_param()?));
        }
        if self.eat_part("NOTE") {
            return Ok(UpdateAction::Note(self.text()?));
        }
        if self.eat_part("GRAPH") {
            let text = self.text()?;
            let require = self.require_match()?;
            return Ok(UpdateAction::Graph(text, require, self.no_auto()?));
        }
        if self.eat_part("BINARY") {
            self.kw("STREAM")?;
            let source = self.text_arg()?;
            return Ok(UpdateAction::Binary(BinarySpec {
                source,
                compression: self.opt_compression()?,
            }));
        }
        if self.eat_kw("REMOVE") {
            self.part("BINARY")?;
            return Ok(UpdateAction::RemoveBinary);
        }
        self.fail("SET, UNSET, REPLACE DOC, NOTE, GRAPH, BINARY STREAM or REMOVE BINARY")
    }

    fn cond(&mut self) -> R<Cond> {
        let mut parts = vec![self.and_cond()?];
        while self.eat_kw("OR") {
            parts.push(self.and_cond()?);
        }
        Ok(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Cond::Or(parts)
        })
    }

    fn and_cond(&mut self) -> R<Cond> {
        let mut parts = vec![self.not_cond()?];
        while self.eat_kw("AND") {
            parts.push(self.not_cond()?);
        }
        Ok(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Cond::And(parts)
        })
    }

    fn not_cond(&mut self) -> R<Cond> {
        if self.eat_kw("NOT") {
            return Ok(Cond::Not(Box::new(self.not_cond()?)));
        }
        self.atom_cond()
    }

    fn atom_cond(&mut self) -> R<Cond> {
        if let Some((alias, at)) = self.alias_prefix() {
            let cond = self.atom_cond()?;
            return Ok(if self.root.as_ref() == Some(&alias) {
                cond
            } else {
                Cond::Joined {
                    alias,
                    cond: Box::new(cond),
                    at,
                }
            });
        }
        if self.eat_sym("(") {
            let c = self.cond()?;
            self.sym(")")?;
            return Ok(c);
        }
        if self.eat_kw("ID") {
            self.sym("=")?;
            return Ok(Cond::IdEq(self.text_arg()?));
        }
        if self.eat_part("NOTE") {
            self.kw("NEAR")?;
            let text = self.text_arg()?;
            let mode = if !self.eat_kw("USING") || self.eat_kw("HYBRID") {
                NearMode::Hybrid
            } else if self.eat_kw("VECTOR") {
                NearMode::Vector
            } else {
                self.kw("LEXICAL")?;
                NearMode::Lexical
            };
            let min_score = if self.eat_kw("MIN") {
                self.kw("SCORE")?;
                Some(self.value()?)
            } else {
                None
            };
            let top = if self.eat_kw("TOP") {
                Some(self.int_arg()?)
            } else {
                None
            };
            return Ok(Cond::Near {
                text,
                mode,
                min_score,
                top,
            });
        }
        if self.eat_part("GRAPH") {
            self.kw("MATCH")?;
            return self.graph_pattern();
        }
        let path = self.cond_path()?;
        if self.eat_kw("EXISTS") {
            return Ok(Cond::Exists(path));
        }
        if self.eat_kw("CONTAINS") {
            return Ok(Cond::Contains(path, self.value()?));
        }
        if self.eat_kw("IN") {
            self.sym("[")?;
            let mut v = Vec::new();
            loop {
                v.push(self.value()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.sym("]")?;
            return Ok(Cond::In(path, v));
        }
        let op = match self.peek().map(|t| t.tok.clone()) {
            Some(Tok::Sym("=")) => CmpOp::Eq,
            Some(Tok::Sym("!=")) | Some(Tok::Sym("<>")) => CmpOp::Ne,
            Some(Tok::Sym("<")) => CmpOp::Lt,
            Some(Tok::Sym("<=")) => CmpOp::Le,
            Some(Tok::Sym(">")) => CmpOp::Gt,
            Some(Tok::Sym(">=")) => CmpOp::Ge,
            _ => return self.fail("comparison, IN, CONTAINS or EXISTS"),
        };
        self.pos += 1;
        Ok(Cond::Cmp(path, op, self.value()?))
    }

    /// Captures a Cypher pattern `(..)-[..]->(..)...` as raw text.
    fn graph_pattern(&mut self) -> R<Cond> {
        let start = self.here().0;
        self.skip_group("(", ")")?;
        loop {
            if self.eat_sym("<-") || self.eat_sym("-") {
                if self.is_sym("[") {
                    self.skip_group("[", "]")?;
                }
                if !(self.eat_sym("->") || self.eat_sym("-")) {
                    return self.fail("'-' or '->'");
                }
                self.skip_group("(", ")")?;
            } else {
                break;
            }
        }
        let end = self.prev().map_or(start, |t| t.at + t.len);
        let pattern = self.src[start..end].to_owned();
        let derived = self.with_derived()?;
        Ok(Cond::GraphMatch {
            pattern,
            derived,
            offset: start,
        })
    }

    /// `[WITH DERIVED [FRESH]]`. The layer is built by the query itself, so `FRESH` holds
    /// already; it is accepted as written.
    fn with_derived(&mut self) -> R<bool> {
        let next_is_derived = matches!(self.toks.get(self.pos + 1), Some(Token { tok: Tok::Ident(s), .. }) if s.eq_ignore_ascii_case("DERIVED"));
        if !(self.is_kw("WITH") && next_is_derived) {
            return Ok(false);
        }
        self.pos += 2;
        self.eat_kw("FRESH");
        Ok(true)
    }

    fn skip_group(&mut self, open: &str, close: &str) -> R<()> {
        self.sym(open)?;
        let mut depth = 1;
        while depth > 0 {
            match self.peek() {
                None => return self.fail(&format!("'{close}'")),
                Some(Token {
                    tok: Tok::Sym(s), ..
                }) if *s == open => depth += 1,
                Some(Token {
                    tok: Tok::Sym(s), ..
                }) if *s == close => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }
        Ok(())
    }
}

fn is_option_kw(s: &str) -> bool {
    ["VERBOSITY", "LANGUAGE", "FORMAT"]
        .iter()
        .any(|k| s.eq_ignore_ascii_case(k))
}

fn with_name(mut e: FqlError, name: &str) -> FqlError {
    e.args.push(("name".into(), name.to_owned()));
    e
}

/// End offset of a JSON value starting at `start` (balanced braces/brackets, strings respected).
fn json_end(src: &str, start: usize) -> usize {
    let b = src.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_str = false;
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    b.len()
}

/// Conjuncts of nested `AND`s.
fn conjuncts(c: Cond, out: &mut Vec<Cond>) {
    match c {
        Cond::And(v) => v.into_iter().for_each(|x| conjuncts(x, out)),
        other => out.push(other),
    }
}

/// The aliases a condition reads (`None` = the root), with the offset of each joined one.
fn leaves(c: &Cond, out: &mut Vec<(Option<String>, usize)>) {
    match c {
        Cond::Or(v) | Cond::And(v) => v.iter().for_each(|x| leaves(x, out)),
        Cond::Not(x) => leaves(x, out),
        Cond::Joined { alias, at, .. } => out.push((Some(alias.clone()), *at)),
        _ => out.push((None, 0)),
    }
}

/// The condition with its joined markers removed (all of one alias).
fn strip(c: Cond) -> Cond {
    match c {
        Cond::Or(v) => Cond::Or(v.into_iter().map(strip).collect()),
        Cond::And(v) => Cond::And(v.into_iter().map(strip).collect()),
        Cond::Not(x) => Cond::Not(Box::new(strip(*x))),
        Cond::Joined { cond, .. } => strip(*cond),
        other => other,
    }
}

/// Groups each conjunct under the one alias it reads; a conjunct mixing aliases is an error.
fn group_joined(c: Cond) -> R<Cond> {
    let mut flat = Vec::new();
    conjuncts(c, &mut flat);
    let mut out = Vec::with_capacity(flat.len());
    for part in flat {
        let mut found = Vec::new();
        leaves(&part, &mut found);
        let Some((Some(alias), at)) = found.iter().find(|(a, _)| a.is_some()).cloned() else {
            out.push(part);
            continue;
        };
        if found
            .iter()
            .any(|(a, _)| a.as_deref() != Some(alias.as_str()))
        {
            let mut e = err(
                "4QL-JOIN-WHERE",
                "a condition mixes aliases",
                at,
                alias.len(),
            );
            e.args.push(("name".into(), alias));
            return Err(e);
        }
        out.push(match part {
            j @ Cond::Joined { .. } => j,
            other => Cond::Joined {
                alias,
                cond: Box::new(strip(other)),
                at,
            },
        });
    }
    Ok(if out.len() == 1 {
        out.remove(0)
    } else {
        Cond::And(out)
    })
}
