// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::*;
use crate::blob::Level;
use crate::doc::DocPath;
use serde_json::json;

fn p(s: &str) -> Statement {
    parse(s).unwrap_or_else(|e| panic!("{s}\n{e:?}"))
}

fn path(s: &str) -> DocPath {
    DocPath::parse(s).unwrap()
}

fn err(s: &str) -> FqlError {
    parse(s).expect_err(s)
}

const VISION_EXAMPLES: [&str; 11] = [
    "CREATE COLLECTION books;",
    r#"INSERT INTO books
      DOC {"title": "Dune", "year": 1965, "tags": ["science fiction"]}
      NOTE "A science fiction novel about politics, religion and ecology on a desert planet."
      GRAPH $$
        SET self:Book
        MERGE (a:Author {name: 'Frank Herbert'})
        CREATE (self)-[:WRITTEN_BY]->(a)
      $$
      BINARY STREAM 'dune_cover.jpg' COMPRESSION fast;"#,
    r#"FIND IN books
      WHERE DOC.year < 1970
        AND NOTE NEAR "politics on a desert world" MIN SCORE 0.4
        AND GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'})
      RETURN DOC.title, SCORE, BINARY.size
      ORDER BY SCORE DESC
      LIMIT 10
      VERBOSITY brief;"#,
    "GET FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' VERBOSITY full;",
    "FETCH BINARY FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' RANGE 0..1048576 TO 'cover_part.jpg';",
    "UPDATE books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27' SET DOC.year = 1965;",
    "DELETE FROM books WHERE DOC.year < 1900;",
    "CYPHER $$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) $$;",
    r#"EXPLAIN FIND IN books WHERE NOTE NEAR "desert";"#,
    "DESCRIBE books;",
    "HELP FIND;",
];

// @id TEST-UNIT-fql-030 @fr FR-41 @type UNIT
#[test]
fn every_example_of_the_vision_parses_to_the_expected_tree() {
    for s in VISION_EXAMPLES {
        p(s);
    }
    let ins = p(VISION_EXAMPLES[1]);
    let Stmt::Insert {
        collection,
        records,
    } = ins.kind
    else {
        panic!()
    };
    assert_eq!(collection, "books");
    assert_eq!(
        records[0].doc,
        Arg::Lit(json!({"title": "Dune", "year": 1965, "tags": ["science fiction"]}))
    );
    assert_eq!(
        records[0].binary.as_ref().unwrap().compression,
        Some(Level::Fast)
    );
    // Por quê: GRAPH passou a ser opcional (ADR-0041), então o campo é `Option<Text>`.
    let Arg::Lit(g) = &records[0].graph.as_ref().unwrap().arg else {
        panic!()
    };
    assert!(
        g.as_str()
            .unwrap()
            .contains("MERGE (a:Author {name: 'Frank Herbert'})")
    );
    let f = p(VISION_EXAMPLES[2]);
    assert_eq!(f.options.verbosity, Some(Verbosity::Brief));
    let Stmt::Find(find) = f.kind else { panic!() };
    assert_eq!(
        find.ret,
        vec![
            Projection::Path(path("title")),
            Projection::Score,
            Projection::Binary(Some("size".into()))
        ]
    );
    assert_eq!(find.order, vec![(OrderKey::Score, true)]);
    assert_eq!(find.limit, Some(Arg::Lit(json!(10))));
    let Some(Cond::And(parts)) = find.filter else {
        panic!()
    };
    assert_eq!(
        parts[0],
        Cond::Cmp(path("year"), CmpOp::Lt, Arg::Lit(json!(1970)))
    );
    assert!(
        matches!(&parts[1], Cond::Near { min_score: Some(Arg::Lit(s)), .. } if *s == json!(0.4))
    );
    assert!(
        matches!(&parts[2], Cond::GraphMatch { pattern, .. } if pattern == "(self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'})")
    );
    let fetch = p(VISION_EXAMPLES[4]);
    assert!(
        matches!(fetch.kind, Stmt::FetchBinary { range: Some((Arg::Lit(ref a), Arg::Lit(ref b))), .. } if *a == json!(0) && *b == json!(1048576))
    );
    assert!(p(VISION_EXAMPLES[8]).explain);
}

// @id TEST-UNIT-fql-031 @fr FR-42 @type UNIT
#[test]
fn keywords_are_case_insensitive() {
    let a = p("FIND IN books WHERE DOC.year >= 1 RETURN DOC.title LIMIT 2");
    let b = p("find in books where doc.year >= 1 return doc.title limit 2");
    let c = p("Find In books Where Doc.year >= 1 Return Doc.title Limit 2");
    assert_eq!(a, b);
    assert_eq!(b, c);
    let d = p("insert into Books doc {} note 'x' graph $$SET self:B$$");
    assert!(
        matches!(d.kind, Stmt::Insert { collection, .. } if collection == "Books"),
        "names keep their case"
    );
}

// @id TEST-UNIT-fql-032 @fr FR-42 @type UNIT
#[test]
fn dollar_quoted_and_string_texts_are_kept_byte_for_byte() {
    let s = r#"INSERT INTO b DOC {"q": "it's \"ok\""} NOTE $$He said "it's" fine; isn't it?$$ GRAPH 'SET self:X SET self.t = ''a'''"#;
    let Stmt::Insert { records, .. } = p(s).kind else {
        panic!()
    };
    assert_eq!(records[0].doc, Arg::Lit(json!({"q": "it's \"ok\""})));
    assert_eq!(
        records[0].note.arg,
        Arg::Lit(json!("He said \"it's\" fine; isn't it?"))
    );
    assert_eq!(
        records[0].graph.as_ref().unwrap().arg,
        Arg::Lit(json!("SET self:X SET self.t = 'a'"))
    );
    assert_eq!(
        &s[records[0].note.offset..records[0].note.offset + 7],
        "He said"
    );
    assert_eq!(
        split_script("A $$x;y$$; B 'p;q'; C \"r;s\";"),
        vec!["A $$x;y$$", "B 'p;q'", "C \"r;s\""]
    );
}

// @id TEST-UNIT-fql-033 @fr FR-52 @type UNIT
#[test]
fn syntax_errors_have_stable_codes_positions_and_fragments() {
    let cases: [(&str, &str, &str); 8] = [
        ("FIND books", "4QL-SYNTAX-001", "books"),
        ("FINDD IN books", "4QL-SYNTAX-004", "FINDD"),
        ("GET FROM books ID 'x", "4QL-SYNTAX-002", "'x"),
        (
            "INSERT INTO b DOC {\"a\": } NOTE 'n' GRAPH 'SET self:X'",
            "4QL-DOC-JSON",
            "{\"a\": }",
        ),
        ("FIND IN b WHERE DOC.year <", "4QL-SYNTAX-001", ""),
        // Por quê: LIMIT needs an integer, so the first offending token is 'x' (draft expected 'y').
        ("FIND IN b LIMIT 'x' 'y'", "4QL-SYNTAX-001", "'x'"),
        (
            "CREATE COLLECTION a COMPRESSION turbo",
            "4QL-COMPRESSION",
            "turbo",
        ),
        ("FIND IN b; FIND IN c", "4QL-SYNTAX-005", "FIND"),
    ];
    for (src, code, frag) in cases {
        let e = err(src);
        assert_eq!(e.code, code, "{src}: {e:?}");
        assert_eq!(&src[e.offset..e.offset + e.len], frag, "{src}");
    }
    assert_eq!(line_col("ab\ncdé\nf", 7), (2, 4));
    assert_eq!(line_col("ab\ncdé\nf", 0), (1, 1));
    // Por quê: byte 8 is "f" (é takes 2 bytes); the draft used 9, which is the end of text.
    assert_eq!(line_col("ab\ncdé\nf", 8), (3, 1));
}

// @id TEST-UNIT-fql-034 @fr FR-01 @id UC-03-EXCEPTION-2A @type UNIT
#[test]
fn inserts_without_doc_or_note_are_rejected_naming_the_part() {
    // Por quê: GRAPH deixou de ser obrigatório (ADR-0041, FR-103); sem ele vale o grafo gerado.
    // Um INSERT sem GRAPH é válido (TEST-UNIT-fql-116).
    for (src, part) in [
        ("INSERT INTO b NOTE 'n' GRAPH 'SET self:X'", "DOC"),
        ("INSERT INTO b DOC {} GRAPH 'SET self:X'", "NOTE"),
        ("INSERT INTO b GRAPH 'SET self:X'", "DOC"),
    ] {
        let e = err(src);
        assert_eq!(e.code, "4QL-RECORD-MISSING-PART", "{src}");
        assert!(
            e.args.contains(&("name".to_owned(), part.to_owned())),
            "{src}: {:?}",
            e.args
        );
    }
}

// @id TEST-UNIT-fql-035 @fr FR-46 @id UC-08-EXCEPTION-1A @id UC-09-EXCEPTION-1A @type UNIT
#[test]
fn update_and_delete_need_a_target_or_all() {
    assert_eq!(err("UPDATE b SET DOC.x = 1").code, "4QL-UNSAFE-UPDATE");
    assert_eq!(err("DELETE FROM b").code, "4QL-UNSAFE-DELETE");
    assert!(matches!(
        p("UPDATE b ALL SET DOC.x = 1").kind,
        Stmt::Update {
            target: Target::All,
            ..
        }
    ));
    assert!(matches!(
        p("DELETE FROM b ALL").kind,
        Stmt::Delete {
            target: Target::All,
            ..
        }
    ));
    assert!(
        matches!(p("DELETE FROM b ID $id").kind, Stmt::Delete { target: Target::Id(Arg::Param(ref n, _)), .. } if n == "id")
    );
}

// @id TEST-UNIT-fql-037 @fr FR-44 @type UNIT
#[test]
fn not_binds_tighter_than_and_which_binds_tighter_than_or() {
    let Stmt::Find(f) = p("FIND IN b WHERE DOC.a = 1 AND DOC.b = 2 OR NOT DOC.c EXISTS").kind
    else {
        panic!()
    };
    let a = Cond::Cmp(path("a"), CmpOp::Eq, Arg::Lit(json!(1)));
    let b = Cond::Cmp(path("b"), CmpOp::Eq, Arg::Lit(json!(2)));
    let c = Cond::Not(Box::new(Cond::Exists(path("c"))));
    assert_eq!(
        f.filter,
        Some(Cond::Or(vec![
            Cond::And(vec![a.clone(), b.clone()]),
            c.clone()
        ]))
    );
    let Stmt::Find(g) = p("FIND IN b WHERE DOC.a = 1 AND (DOC.b = 2 OR NOT DOC.c EXISTS)").kind
    else {
        panic!()
    };
    assert_eq!(g.filter, Some(Cond::And(vec![a, Cond::Or(vec![b, c])])));
    let Stmt::Find(h) =
        p("FIND IN b WHERE DOC.t IN ['x', $y] AND DOC.tags CONTAINS 'sf' AND DOC.n != null").kind
    else {
        panic!()
    };
    assert!(matches!(h.filter, Some(Cond::And(ref v)) if v.len() == 3));
}

// @id TEST-UNIT-fql-038 @fr FR-49 @type UNIT
#[test]
fn verbosity_language_and_format_options_are_validated() {
    assert_eq!(err("FIND IN b VERBOSITY loud").code, "4QL-VERBOSITY");
    assert_eq!(err("SET FORMAT xml").code, "4QL-FORMAT");
    let s = p("FIND IN b LANGUAGE 'pt-BR' FORMAT json VERBOSITY debug");
    assert_eq!(
        s.options,
        Options {
            verbosity: Some(Verbosity::Debug),
            language: Some("pt-BR".into()),
            format: Some(Format::Json)
        }
    );
    assert_eq!(
        p("SET VERBOSITY quiet").kind,
        Stmt::Set(Setting::Verbosity(Verbosity::Quiet))
    );
    assert_eq!(
        p("set language 'pt-br'").kind,
        Stmt::Set(Setting::Language("pt-br".into()))
    );
}

// @id TEST-UNIT-fql-039 @fr FR-41 @type UNIT
#[test]
fn every_statement_of_the_grammar_parses() {
    let all = [
        "CREATE COLLECTION IF NOT EXISTS b COMPRESSION high",
        "ALTER COLLECTION b SET COMPRESSION ultra",
        "DROP COLLECTION IF EXISTS b",
        "SHOW COLLECTIONS",
        "DESCRIBE b",
        "CREATE UNIQUE INDEX isbn_ix ON b (isbn.code)",
        "CREATE INDEX ON b (year)",
        "REBUILD INDEX ix_year ON b",
        "DROP INDEX ix_year ON b",
        "SHOW INDEXES ON b",
        "INSERT INTO b DOC $d NOTE $n GRAPH $g, DOC {} NOTE 'x' GRAPH 'SET self:Y' BINARY STREAM $f",
        "FIND IN b WHERE ID = $id RETURN ID, DOC, NOTE, GRAPH, BINARY ORDER BY DOC.year ASC, ID DESC SKIP 5 LIMIT $l",
        "FIND IN b RETURN NOTE, NOTE.passages",
        "FIND IN b WHERE NOTE NEAR $q MIN SCORE $m TOP 50",
        "FIND IN b",
        "GET FROM b ID $id RETURN DOC.title",
        "UPDATE b ID $id IF VERSION 3 SET DOC.a = {\"x\": [1, 2]}, UNSET DOC.b, NOTE 'new', GRAPH $$SET self:Z$$",
        "UPDATE b WHERE DOC.x > 1 REPLACE DOC {\"a\": 1}",
        "UPDATE b ID 'x' BINARY STREAM 'f.pdf' COMPRESSION none",
        "UPDATE b ID 'x' REMOVE BINARY",
        "DELETE FROM b WHERE NOT DOC.keep EXISTS",
        "FETCH BINARY FROM b ID $id",
        "CYPHER 'MATCH (n) RETURN count(n)'",
        "CREATE USER ana PASSWORD $pw ROLE write",
        "ALTER USER ana SET ROLE admin",
        "ALTER USER ana SET PASSWORD $pw",
        "DROP USER ana",
        "SHOW USERS",
        "CREATE TOKEN FOR ana EXPIRES '2027-01-01T00:00:00Z'",
        "REVOKE TOKEN $t",
        "SHOW TOKENS FOR ana",
        "SHOW TOKENS",
        "SET VERBOSITY full",
        "SET LANGUAGE 'en-US'",
        "SET FORMAT text",
        "HELP",
        "HELP UPDATE",
        "STATS",
        "REINDEX",
        "REINDEX b",
        "COMPACT",
        "BACKUP TO '/var/backups/4alldb/2026-12-09'",
        "EXPLAIN DELETE FROM b WHERE DOC.x = 1",
    ];
    for s in all {
        p(s);
    }
    assert!(matches!(
        p("CREATE USER ana PASSWORD $pw ROLE write").kind,
        Stmt::CreateUser {
            role: Role::Write,
            ..
        }
    ));
    // Por quê: UC-15 1.1.1b defines AUTH-ROLE for an unknown role; the first draft of this test said 4QL-SYNTAX-001.
    assert_eq!(
        err("CREATE USER ana PASSWORD $pw ROLE root").code,
        "AUTH-ROLE"
    );
}

// --- Unique space: multi-collection scope (FR-66/FR-67; ADR-0013) ---

// @fr FR-66 @id TEST-UNIT-fql-scope-080 @type UNIT
#[test]
fn find_accepts_star_scope_and_reports_multi() {
    let s = p("FIND IN *");
    let Stmt::Find(f) = s.kind else {
        panic!("not find")
    };
    assert_eq!(f.scope, Scope::All);
    assert!(f.scope.is_multi());
}

// @fr FR-66 @id TEST-UNIT-fql-scope-081 @type UNIT
#[test]
fn find_accepts_explicit_collection_list_scope() {
    let s = p("FIND IN books, films");
    let Stmt::Find(f) = s.kind else {
        panic!("not find")
    };
    assert_eq!(f.scope, Scope::List(vec!["books".into(), "films".into()]));
    assert!(f.scope.is_multi());
}

// @fr FR-66 @id TEST-UNIT-fql-scope-082 @type UNIT
#[test]
fn find_accepts_quoted_pattern_scope() {
    let s = p("FIND IN 'liv*'");
    let Stmt::Find(f) = s.kind else {
        panic!("not find")
    };
    assert_eq!(f.scope, Scope::Pattern("liv*".into()));
    let s = p("FIND IN $p");
    let Stmt::Find(f) = s.kind else {
        panic!("not find")
    };
    assert_eq!(f.scope, Scope::PatternArg("p".into()));
}

// @fr FR-66 @id TEST-UNIT-fql-scope-083 @type UNIT
#[test]
fn single_name_scope_stays_single() {
    let s = p("FIND IN books");
    let Stmt::Find(f) = s.kind else {
        panic!("not find")
    };
    assert_eq!(f.scope, Scope::One("books".into()));
    assert!(!f.scope.is_multi());
}

// @fr FR-67 @id TEST-UNIT-fql-scope-084 @type UNIT
#[test]
fn update_and_delete_parse_expect_and_max_bounds() {
    let s = p("UPDATE * WHERE DOC.year < 1900 SET DOC.archived = true EXPECT 3 MAX 10");
    let Stmt::Update {
        scope, expect, max, ..
    } = s.kind
    else {
        panic!("not update")
    };
    assert_eq!(scope, Scope::All);
    assert!(matches!(&expect, Some(Arg::Lit(v)) if v.as_u64() == Some(3)));
    assert!(matches!(&max, Some(Arg::Lit(v)) if v.as_u64() == Some(10)));
    let s = p("DELETE FROM a, b WHERE DOC.x = 1 EXPECT 2 MAX 5");
    let Stmt::Delete {
        scope, expect, max, ..
    } = s.kind
    else {
        panic!("not delete")
    };
    assert_eq!(scope, Scope::List(vec!["a".into(), "b".into()]));
    assert!(matches!(&expect, Some(Arg::Lit(v)) if v.as_u64() == Some(2)));
    assert!(matches!(&max, Some(Arg::Lit(v)) if v.as_u64() == Some(5)));
}

// @fr FR-67 @id TEST-UNIT-fql-scope-085 @type UNIT
#[test]
fn update_without_expect_parses_none_and_stays_single() {
    let s = p("UPDATE books ID 'x' SET DOC.a = 1");
    let Stmt::Update {
        scope, expect, max, ..
    } = s.kind
    else {
        panic!("not update")
    };
    assert_eq!(scope, Scope::One("books".into()));
    assert_eq!(expect, None);
    assert_eq!(max, None);
}

// @id TEST-UNIT-fql-100 @fr FR-85 @fr FR-86 @type UNIT
// Why: crossing databases must be written in the script: qualified names or an IN DATABASE prefix.
#[test]
fn collections_can_be_qualified_with_a_database_and_statements_can_target_one() {
    let f = p("FIND IN vendas.pedidos, estoque.itens WHERE DOC.x = 1");
    let Stmt::Find(f) = f.kind else { panic!() };
    assert_eq!(
        f.scope,
        Scope::List(vec!["vendas.pedidos".into(), "estoque.itens".into()])
    );
    let Stmt::Find(f) = p("FIND IN vendas.*").kind else {
        panic!()
    };
    assert_eq!(f.scope, Scope::Pattern("vendas.*".into()));
    let Stmt::Insert { collection, .. } =
        p(r#"INSERT INTO vendas.pedidos DOC {"a":1} NOTE "n" GRAPH $$ SET self:P $$"#).kind
    else {
        panic!()
    };
    assert_eq!(collection, "vendas.pedidos");
    let s = p("IN DATABASE vendas CYPHER $$ MATCH (n) RETURN count(n) $$");
    assert_eq!(s.database.as_deref(), Some("vendas"));
    assert!(matches!(s.kind, Stmt::Cypher { .. }));
    assert_eq!(p("STATS").database, None);
    let s = p("EXPLAIN IN DATABASE vendas FIND IN pedidos");
    assert!(s.explain && s.database.as_deref() == Some("vendas"));
    for bad in [
        "FIND IN vendas.",
        "FIND IN .pedidos",
        "IN DATABASE FIND IN x",
        "INSERT INTO a.b.c DOC {} NOTE 'n' GRAPH 'SET self:A'",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

// @id TEST-UNIT-fql-101 @fr FR-85 @fr FR-87 @type UNIT
#[test]
fn database_statements_parse_with_their_safety_clauses() {
    assert_eq!(
        p("CREATE DATABASE IF NOT EXISTS vendas").kind,
        Stmt::CreateDatabase {
            name: "vendas".into(),
            if_not_exists: true
        }
    );
    assert_eq!(p("SHOW DATABASES").kind, Stmt::ShowDatabases);
    assert_eq!(
        p("USE vendas").kind,
        Stmt::Use {
            name: "vendas".into()
        }
    );
    let Stmt::DropDatabase { name, confirm } = p("DROP DATABASE vendas CONFIRM 'vendas'").kind
    else {
        panic!()
    };
    assert_eq!(name, "vendas");
    assert_eq!(confirm, Arg::Lit(json!("vendas")));
    assert!(
        parse("DROP DATABASE vendas").is_err(),
        "CONFIRM is mandatory"
    );
    assert_eq!(
        p("GRANT write ON DATABASE vendas TO ana").kind,
        Stmt::Grant {
            role: Role::Write,
            database: "vendas".into(),
            user: "ana".into()
        }
    );
    assert_eq!(
        p("REVOKE ON DATABASE vendas FROM ana").kind,
        Stmt::Revoke {
            database: "vendas".into(),
            user: "ana".into()
        }
    );
}

// @id TEST-UNIT-fql-034 @fr FR-52 @type UNIT
// Why: `DOC.a < DOC.b` said only "value expected, found DOC"; it must say field-to-field is unsupported.
#[test]
fn comparing_a_field_with_a_field_explains_it_is_not_supported() {
    for q in [
        "FIND IN b WHERE DOC.fim < DOC.inicio",
        "FIND IN b WHERE DOC.a = META.created",
        "UPDATE b WHERE DOC.a = 1 SET DOC.x = DOC.y",
    ] {
        let e = parse(q).unwrap_err();
        assert_eq!(e.code, "4QL-SYNTAX-001", "{q}");
        let detail = e
            .args
            .iter()
            .find(|(k, _)| k == "detail")
            .map_or("", |(_, v)| v.as_str());
        assert!(detail.contains("field-to-field"), "{q}: {detail}");
    }
}

// @id TEST-UNIT-fql-035 @fr FR-52 @type UNIT
// Why: `DOC.metricas.consultas_por_s.1_conexao` was a syntax error; JSON keys may start with a digit.
#[test]
fn path_segments_may_start_with_a_digit() {
    let Stmt::Find(f) =
        p("FIND IN b WHERE DOC.m.1_conexao = 5 AND DOC.m.16 > 2 RETURN DOC.m.4x").kind
    else {
        panic!()
    };
    let Some(Cond::And(parts)) = f.filter else {
        panic!()
    };
    assert_eq!(
        parts[0],
        Cond::Cmp(path("m.1_conexao"), CmpOp::Eq, Arg::Lit(json!(5)))
    );
    assert_eq!(
        parts[1],
        Cond::Cmp(path("m.16"), CmpOp::Gt, Arg::Lit(json!(2)))
    );
    // `DOC.a = 1.5` is still a float, not a path.
    assert!(parse("FIND IN b WHERE DOC.a = 1.5").is_ok());
}

// @id TEST-UNIT-fql-hyb-001 @fr FR-14 @type UNIT
// ADR-0024: `USING` picks the NOTE NEAR scoring; HYBRID is the default; any order of the
// optional clauses after it stays as before.
#[test]
fn note_near_using_selects_the_search_mode_and_defaults_to_hybrid() {
    let mode = |s: &str| {
        let Stmt::Find(f) = p(s).kind else { panic!() };
        match f.filter {
            Some(Cond::Near { mode, .. }) => mode,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(mode("FIND IN b WHERE NOTE NEAR 'x'"), NearMode::Hybrid);
    assert_eq!(
        mode("FIND IN b WHERE NOTE NEAR 'x' using vector MIN SCORE 0.2 TOP 5"),
        NearMode::Vector
    );
    assert_eq!(
        mode("FIND IN b WHERE NOTE NEAR $q USING LEXICAL"),
        NearMode::Lexical
    );
    assert_eq!(
        mode("FIND IN b WHERE NOTE NEAR 'x' USING HYBRID TOP 3"),
        NearMode::Hybrid
    );
    for bad in [
        "FIND IN b WHERE NOTE NEAR 'x' USING",
        "FIND IN b WHERE NOTE NEAR 'x' USING SEMANTIC",
        "FIND IN b WHERE NOTE NEAR 'x' TOP 3 USING VECTOR",
    ] {
        assert!(err(bad).code.starts_with("4QL-SYNTAX"), "{bad}");
    }
}

// @id TEST-UNIT-fql-110 @fr FR-98 @type UNIT
#[test]
fn a_logged_statement_never_shows_a_password_whatever_its_quoting() {
    for literals in [true, false] {
        for (src, secret) in [
            ("ALTER USER admin SET PASSWORD 'it''s-hidden'", "hidden"),
            (
                r#"ALTER USER admin SET PASSWORD "a\"hidden-tail""#,
                "hidden",
            ),
            ("ALTER USER admin SET PASSWORD $$hidden$$", "hidden"),
            ("CREATE USER ana password 'hidden' ROLE read", "hidden"),
        ] {
            let out = redact(src, literals);
            assert!(!out.contains(secret), "{literals}: {out}");
            assert!(out.contains("USER"), "the statement stays readable: {out}");
        }
    }
}

// @id TEST-UNIT-fql-111 @fr FR-98 @type UNIT
#[test]
fn without_literals_no_value_or_comment_reaches_the_log() {
    let src = "INSERT INTO p DOC {\"cpf\": 12345678901, \"w\": -1.5, \"n\": \"Maria\"} \
               NOTE $$ private note $$ GRAPH 'SET self:P' -- cpf 999\n";
    let out = redact(src, false);
    for private in ["12345678901", "1.5", "Maria", "private", "999", "self:P"] {
        assert!(!out.contains(private), "{private}: {out}");
    }
    assert!(out.starts_with("INSERT INTO p DOC {"), "{out}");
}

// @id TEST-UNIT-fql-112 @fr FR-98 @type UNIT
#[test]
fn with_literals_only_secrets_are_hidden() {
    let src = "FIND IN tokens WHERE DOC.path = 'x' AND DOC.note = 'TOKEN' LIMIT 5";
    assert_eq!(redact(src, true), src);
}

// @id TEST-UNIT-fql-115 @fr FR-106 @fr FR-98 @type UNIT
#[test]
fn with_literals_a_value_that_looks_like_a_credential_is_still_hidden() {
    let key = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
    let url = "postgres://app:pw123@db/app";
    for src in [
        format!("INSERT INTO c DOC {{\"note\": \"{key}\"}} NOTE 'n' GRAPH 'SET self:C'"),
        format!("FIND IN c WHERE DOC.dsn = '{url}'"),
        format!("INSERT INTO c DOC {{}} NOTE $$deploy with {key}$$ GRAPH 'SET self:C'"),
    ] {
        let out = redact(&src, true);
        assert!(!out.contains(&key) && !out.contains("pw123"), "{out}");
        assert!(out.contains("'***'"), "{out}");
    }
    let plain = "FIND IN c WHERE DOC.title = 'Duna'";
    assert_eq!(redact(plain, true), plain);
}

// @id TEST-UNIT-fql-117 @fr FR-113 @type UNIT
#[test]
fn evidence_and_prove_statements_parse_with_their_options() {
    use crate::fql::{EvidenceCmd, Stmt};
    let kind = |src: &str| parse(src).unwrap_or_else(|e| panic!("{src}: {e:?}")).kind;
    assert_eq!(kind("EVIDENCE STATUS"), Stmt::Evidence(EvidenceCmd::Status));
    assert_eq!(
        kind("evidence checkpoint"),
        Stmt::Evidence(EvidenceCmd::Checkpoint)
    );
    assert_eq!(
        kind("EVIDENCE CHECK"),
        Stmt::Evidence(EvidenceCmd::Check(None))
    );
    assert_eq!(
        kind("EVIDENCE CHECK books"),
        Stmt::Evidence(EvidenceCmd::Check(Some("books".into())))
    );
    assert!(matches!(
        kind("PROVE RECORD FROM books ID 'x'"),
        Stmt::ProveRecord { payload: false, .. }
    ));
    assert!(matches!(
        kind("PROVE RECORD FROM books ID $id WITH PAYLOAD"),
        Stmt::ProveRecord { payload: true, .. }
    ));
    assert!(matches!(
        kind("PROVE ABSENCE RECORD FROM books ID 'x'"),
        Stmt::ProveAbsence { .. }
    ));
    let Stmt::ProveFind { find, payload } =
        kind("PROVE FIND IN books WHERE DOC.year > 1 ORDER BY DOC.year LIMIT 3 WITH PAYLOAD")
    else {
        panic!("not a PROVE FIND")
    };
    assert!(payload && find.filter.is_some() && find.limit.is_some() && find.order.len() == 1);
    for bad in [
        "EVIDENCE",
        "EVIDENCE FIX",
        "PROVE",
        "PROVE RECORD books",
        "PROVE RECORD FROM books ID 'x' WITH",
        "PROVE ABSENCE RECORD FROM books ID 'x' WITH PAYLOAD",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

// @id TEST-UNIT-fql-116 @fr FR-103 @fr FR-104 @type UNIT
#[test]
fn graph_is_optional_and_no_auto_follows_the_graph_text() {
    let parse_insert = |src: &str| match parse(src).unwrap().kind {
        Stmt::Insert { records, .. } => records,
        other => panic!("{other:?}"),
    };
    let none = parse_insert("INSERT INTO c DOC {} NOTE 'n'");
    assert!(none[0].graph.is_none() && !none[0].no_auto);
    let off = parse_insert("INSERT INTO c DOC {} NOTE 'n' GRAPH 'SET self:C' NO AUTO");
    assert!(off[0].graph.is_some() && off[0].no_auto);
    let on = parse_insert("INSERT INTO c DOC {} NOTE 'n' GRAPH 'SET self:C' REQUIRE MATCH");
    assert!(on[0].graph.is_some() && !on[0].no_auto);
    assert!(parse("INSERT INTO c DOC {} NOTE 'n' GRAPH 'SET self:C' NO").is_err());
    assert!(matches!(
        parse("UPDATE c ID 'x' GRAPH 'SET self:C' NO AUTO")
            .unwrap()
            .kind,
        Stmt::Update { .. }
    ));
}

// @id TEST-UNIT-fql-113 @fr FR-98 @type UNIT
#[test]
fn text_that_cannot_be_read_keeps_only_its_first_word_and_size() {
    let out = redact("ALTER USER admin SET PASSWORD 'unterminated-hidden", true);
    assert_eq!(out, "ALTER (50 bytes)");
    assert_eq!(redact("'hidden", true), "(7 bytes)");
}

// @id TEST-UNIT-fql-114 @fr FR-86 @type UNIT
#[test]
fn explain_is_accepted_before_and_after_in_database() {
    for src in [
        "EXPLAIN IN DATABASE sales FIND IN books",
        "IN DATABASE sales EXPLAIN FIND IN books",
    ] {
        let s = parse(src).unwrap();
        assert!(s.explain, "{src}");
        assert_eq!(s.database.as_deref(), Some("sales"), "{src}");
    }
    assert!(parse("EXPLAIN IN DATABASE sales EXPLAIN FIND IN books").is_err());
}

/// Long form and the same statement written with the D/V/G/B aliases.
const ALIAS_PAIRS: [(&str, &str); 8] = [
    (
        "INSERT INTO c DOC {\"a\": 1} NOTE 'n' GRAPH 'SET self:X' NO AUTO BINARY STREAM 'f' COMPRESSION fast",
        "INSERT INTO c D {\"a\": 1} V 'n' G 'SET self:X' NO AUTO B STREAM 'f' COMPRESSION fast",
    ),
    (
        "FIND IN c WHERE DOC.a > 1 AND NOTE NEAR 'x' AND GRAPH MATCH (self)-[:X]->(n) AND BINARY.size > 0 RETURN DOC, DOC.a, NOTE, NOTE.passages, GRAPH, BINARY, BINARY.size ORDER BY DOC.a DESC, BINARY.size",
        "FIND IN c WHERE D.a > 1 AND V NEAR 'x' AND G MATCH (self)-[:X]->(n) AND B.size > 0 RETURN D, D.a, V, V.passages, G, B, B.size ORDER BY D.a DESC, B.size",
    ),
    (
        "find in c where doc.a = 1 return doc, note",
        "find in c where d.a = 1 return d, v",
    ),
    (
        "GET FROM c ID 'x' RETURN DOC.a, GRAPH",
        "GET FROM c ID 'x' RETURN D.a, G",
    ),
    (
        "UPDATE c ID 'x' SET DOC.a = 2, UNSET DOC.b, NOTE 'n', GRAPH 'SET self:X', BINARY STREAM 'f', REMOVE BINARY",
        "UPDATE c ID 'x' SET D.a = 2, UNSET d.b, V 'n', G 'SET self:X', B STREAM 'f', REMOVE B",
    ),
    (
        "UPDATE c WHERE DOC.a = 1 REPLACE DOC {\"a\": 1}",
        "UPDATE c WHERE D.a = 1 REPLACE D {\"a\": 1}",
    ),
    (
        "DELETE FROM c WHERE DOC.a = 1 AND NOT BINARY.size > 0",
        "DELETE FROM c WHERE D.a = 1 AND NOT B.size > 0",
    ),
    (
        "FETCH BINARY FROM c ID 'x' RANGE 0..9",
        "fetch b from c id 'x' range 0..9",
    ),
];

// @id TEST-UNIT-4ql-alias-001 @fr FR-141 @type UNIT
#[test]
fn d_v_g_b_aliases_parse_to_the_same_tree_as_doc_note_graph_binary() {
    // Why: a shorter word moves every later text, so byte offsets are left out of the comparison.
    let shape = |s: &str| {
        let t = format!("{:?}", p(s));
        let mut out = String::new();
        let mut rest = t.as_str();
        while let Some(i) = rest.find("offset: ") {
            out.push_str(&rest[..i + 8]);
            rest = rest[i + 8..].trim_start_matches(|c: char| c.is_ascii_digit());
        }
        out + rest
    };
    for (long, short) in ALIAS_PAIRS {
        assert_eq!(shape(short), shape(long), "{short}");
    }
    let prove = |s: &str| shape(&format!("PROVE FIND IN c WHERE {s} EXISTS RETURN {s}"));
    assert_eq!(prove("D.a"), prove("DOC.a"));
}

// @id TEST-UNIT-4ql-alias-002 @fr FR-141 @type UNIT
#[test]
fn an_alias_path_is_the_document_path_and_never_a_field_named_d() {
    // Before FR-141 `D.title` was the literal path `D.title`: a filter that matched nothing.
    let Stmt::Find(f) = p("FIND IN c WHERE D.title = 'x'").kind else {
        panic!("not a find");
    };
    assert_eq!(
        f.filter,
        Some(Cond::Cmp(path("title"), CmpOp::Eq, Arg::Lit(json!("x"))))
    );
    // A field named like an alias stays reachable through the long prefix.
    let Stmt::Find(f) = p("FIND IN c WHERE DOC.d = 1 RETURN DOC.b").kind else {
        panic!("not a find");
    };
    assert_eq!(f.ret, vec![Projection::Path(path("b"))]);
}

// @id TEST-UNIT-4ql-alias-003 @fr FR-141 @type UNIT
#[test]
fn collections_named_like_an_alias_and_command_names_keep_working() {
    let Stmt::Insert { collection, .. } = p("INSERT INTO d D {} V 'n'").kind else {
        panic!("not an insert");
    };
    assert_eq!(collection, "d");
    let Stmt::Find(f) = p("FIND IN b, v RETURN B").kind else {
        panic!("not a find");
    };
    assert_eq!(f.scope, Scope::List(vec!["b".into(), "v".into()]));
    assert_eq!(f.ret, vec![Projection::Binary(None)]);
    // Command names are not parts of a record: they take no alias.
    for s in [
        "G WRITE 'CREATE (n)'",
        "CHECK G",
        "REGENERATE G",
        "SHOW G RULES",
    ] {
        assert!(parse(s).is_err(), "{s}");
    }
    assert!(parse("GRAPH WRITE 'CREATE (n)'").is_ok());
}

fn find(s: &str) -> Find {
    match p(s).kind {
        Stmt::Find(f) => f,
        other => panic!("not a find: {other:?}"),
    }
}

fn on(outer: &str, outer_path: &str, inner_path: &str) -> JoinOn {
    JoinOn {
        outer: outer.into(),
        outer_path: path(outer_path),
        inner_path: path(inner_path),
    }
}

// @id TEST-UNIT-4ql-join-001 @fr FR-133 @fr FR-135 @type UNIT
#[test]
fn a_join_names_the_root_the_joined_collection_and_splits_where_and_return_by_alias() {
    let f = find(
        "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name \
         WHERE o.DOC.total > 100 AND c.D.city = 'X' RETURN o.DOC.total, c.DOC.name, c, c.ID",
    );
    assert_eq!(f.scope, Scope::One("orders".into()));
    let j = f.join.expect("join");
    assert_eq!(j.root, "o");
    assert_eq!(j.joins.len(), 1);
    let c = &j.joins[0];
    assert_eq!(
        (c.left, c.collection.as_str(), c.alias.as_str()),
        (false, "customers", "c")
    );
    assert_eq!(c.on, vec![on("o", "customer", "name")]);
    assert_eq!((c.using, c.min_score.clone()), (JoinUsing::Exact, None));
    let Some(Cond::And(parts)) = f.filter else {
        panic!("{:?}", f.filter);
    };
    assert_eq!(
        parts[0],
        Cond::Cmp(path("total"), CmpOp::Gt, Arg::Lit(json!(100)))
    );
    assert!(
        matches!(&parts[1], Cond::Joined { alias, cond, .. }
            if alias == "c" && **cond == Cond::Cmp(path("city"), CmpOp::Eq, Arg::Lit(json!("X")))),
        "{:?}",
        parts[1]
    );
    let joined = |p: Projection| Projection::Joined("c".into(), Box::new(p));
    assert_eq!(
        f.ret,
        vec![
            Projection::Path(path("total")),
            joined(Projection::Path(path("name"))),
            joined(Projection::Doc),
            joined(Projection::Id),
        ]
    );
}

// @id TEST-UNIT-4ql-join-002 @fr FR-133 @fr FR-137 @type UNIT
#[test]
fn on_sides_are_normalized_aliases_default_to_the_name_and_joins_chain() {
    let a = find("FIND IN orders AS o JOIN customers AS c ON c.DOC.name = o.DOC.customer");
    let b = find("FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name");
    assert_eq!(a.join, b.join, "the side order of ON does not matter");
    let f = find(
        "FIND IN orders LEFT JOIN customers ON orders.DOC.cid = customers.DOC.id \
         AND orders.DOC.region = customers.DOC.region \
         JOIN cities AS t ON customers.DOC.city = t.DOC.name USING FUZZY MIN SCORE 0.7",
    );
    let j = f.join.expect("join");
    assert_eq!(j.root, "orders");
    assert!(j.joins[0].left);
    assert_eq!(
        j.joins[0].on,
        vec![on("orders", "cid", "id"), on("orders", "region", "region")]
    );
    assert_eq!(
        j.joins[1].on,
        vec![on("customers", "city", "name")],
        "ON may cite an earlier join"
    );
    assert_eq!(j.joins[1].using, JoinUsing::Fuzzy);
    assert_eq!(j.joins[1].min_score, Some(Arg::Lit(json!(0.7))));
    assert_eq!(j.joins[0].using, JoinUsing::Exact);
    let near = find("FIND IN a AS x JOIN b AS y ON x.DOC.t = y.DOC.t USING NEAR");
    assert_eq!(near.join.expect("join").joins[0].using, JoinUsing::Near);
    // Without ON the edition may derive it from the masks (FR-140).
    let auto = find("FIND IN orders AS o JOIN customers AS c");
    assert!(auto.join.expect("join").joins[0].on.is_empty());
    // A self-join needs its own alias.
    let s = find("FIND IN people AS p JOIN people AS boss ON p.DOC.boss = boss.DOC.name");
    assert_eq!(s.join.expect("join").joins[0].collection, "people");
}

// @id TEST-UNIT-4ql-join-003 @fr FR-135 @type UNIT
#[test]
fn where_groups_one_alias_and_a_root_alias_alone_is_no_join() {
    let f = find(
        "FIND IN a AS x JOIN b AS y ON x.DOC.k = y.DOC.k \
         WHERE (y.DOC.s = 1 OR NOT y.DOC.t EXISTS) AND x.DOC.u = 2 AND y.V NEAR 'q'",
    );
    let Some(Cond::And(parts)) = f.filter else {
        panic!("{:?}", f.filter);
    };
    assert!(
        matches!(&parts[0], Cond::Joined { alias, cond, .. } if alias == "y" && matches!(**cond, Cond::Or(_))),
        "an OR over one alias becomes one joined condition: {:?}",
        parts[0]
    );
    assert_eq!(
        parts[1],
        Cond::Cmp(path("u"), CmpOp::Eq, Arg::Lit(json!(2)))
    );
    assert!(matches!(&parts[2], Cond::Joined { cond, .. } if matches!(**cond, Cond::Near { .. })));
    let f = find("FIND IN a AS x WHERE x.DOC.v = 1 RETURN x.DOC.v ORDER BY x.DOC.v");
    assert!(f.join.is_none());
    assert_eq!(
        f.filter,
        Some(Cond::Cmp(path("v"), CmpOp::Eq, Arg::Lit(json!(1))))
    );
    assert_eq!(f.ret, vec![Projection::Path(path("v"))]);
    assert!(find("FIND IN a WHERE DOC.v = 1").join.is_none());
}

// @id TEST-UNIT-4ql-join-004 @fr FR-138 @type UNIT
#[test]
fn update_and_delete_take_a_join_and_still_change_only_the_root() {
    let Stmt::Update {
        join,
        target,
        actions,
        expect,
        ..
    } = p(
        "UPDATE orders AS o JOIN customers AS c ON o.DOC.cid = c.DOC.id \
         WHERE c.DOC.active = false SET DOC.blocked = true EXPECT 3",
    )
    .kind
    else {
        panic!("not an update");
    };
    assert_eq!(join.expect("join").joins[0].on, vec![on("o", "cid", "id")]);
    assert!(matches!(target, Target::Where(Cond::Joined { .. })));
    assert_eq!(
        actions,
        vec![UpdateAction::Set(path("blocked"), Arg::Lit(json!(true)))]
    );
    assert_eq!(expect, Some(Arg::Lit(json!(3))));
    let Stmt::Delete { join, .. } = p(
        "DELETE FROM orders AS o JOIN c ON o.DOC.cid = c.DOC.id WHERE c.DOC.gone EXISTS EXPECT 1",
    )
    .kind
    else {
        panic!("not a delete");
    };
    assert_eq!(join.expect("join").joins[0].alias, "c");
    assert!(matches!(
        p("UPDATE b ALL SET DOC.x = 1").kind,
        Stmt::Update { join: None, .. }
    ));
}

// @id TEST-UNIT-4ql-join-005 @fr FR-133 @fr FR-135 @type UNIT
#[test]
fn join_mistakes_have_stable_codes_and_point_at_the_fragment() {
    let at = |s: &str, frag: &str| {
        let e = err(s);
        (
            e.code.clone(),
            s[e.offset..e.offset + e.len].to_owned(),
            frag.to_owned(),
        )
    };
    let cases = [
        (
            "FIND IN a, b JOIN c AS z ON a.DOC.x = z.DOC.y",
            "4QL-JOIN-SCOPE",
            "JOIN",
        ),
        ("FIND IN * JOIN c AS z", "4QL-JOIN-SCOPE", "JOIN"),
        (
            "FIND IN a JOIN c AS d ON a.DOC.x = d.DOC.y",
            "4QL-JOIN-ALIAS-RESERVED",
            "d",
        ),
        (
            "FIND IN a JOIN b ON a.DOC.x = b.DOC.y",
            "4QL-JOIN-ALIAS-RESERVED",
            "b",
        ),
        (
            "FIND IN a AS META JOIN c AS z",
            "4QL-JOIN-ALIAS-RESERVED",
            "META",
        ),
        (
            "FIND IN a JOIN a ON a.DOC.x = a.DOC.y",
            "4QL-JOIN-ALIAS-DUP",
            "a",
        ),
        ("FIND IN a JOIN x.c AS z", "4QL-JOIN-SCOPE", "x.c"),
        (
            "FIND IN a JOIN c AS z ON a.DOC.x = q.DOC.y",
            "4QL-JOIN-ON",
            "q.DOC.y",
        ),
        (
            "FIND IN a JOIN c AS z ON a.DOC.x = a.DOC.y",
            "4QL-JOIN-ON",
            "a.DOC.y",
        ),
        (
            "FIND IN a JOIN c AS z ON DOC.x = z.DOC.y",
            "4QL-JOIN-ON",
            "DOC",
        ),
        (
            "FIND IN a JOIN c AS z WHERE a.DOC.x = 1 OR z.DOC.y = 2",
            "4QL-JOIN-WHERE",
            "z",
        ),
        (
            "FIND IN a JOIN c AS z WHERE NOT (z.DOC.y = 2 AND DOC.x = 1)",
            "4QL-JOIN-WHERE",
            "z",
        ),
        (
            "FIND IN a JOIN c AS z ORDER BY z.DOC.y",
            "4QL-JOIN-ORDER",
            "z",
        ),
        (
            "FIND IN a JOIN c AS p ON a.DOC.x = p.DOC.x JOIN c AS q JOIN c AS r JOIN c AS s JOIN c AS t",
            "4QL-JOIN-LIMIT",
            "JOIN",
        ),
    ];
    for (s, code, frag) in cases {
        let (got, at_frag, want) = at(s, frag);
        assert_eq!(
            (got.as_str(), at_frag.as_str()),
            (code, want.as_str()),
            "{s}"
        );
    }
    // An alias is only one when declared: without a join `z.DOC.y` keeps its old meaning.
    assert!(find("FIND IN a WHERE z.DOC.y = 1").join.is_none());
    assert_eq!(
        err("FIND IN a JOIN c AS z ON a.DOC.x = z.DOC.y AND z.DOC.k = c.DOC.k").code,
        "4QL-JOIN-ON"
    );
    assert_eq!(
        err("FIND IN a JOIN c AS z ON a.DOC.x = z.DOC.y AND a.DOC.k = z.DOC.k USING FUZZY").code,
        "4QL-JOIN-ON",
        "an approximate match compares one value"
    );
}
