// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use fouralldb_core::i18n::{Lang, t};

fn stmts(v: &[&str]) -> Input {
    Input::Statements(v.iter().map(|s| (*s).to_owned()).collect())
}

// @id TEST-UI-cli-009 @fr OR-08 @fr FR-58 @type UI
#[test]
fn login_asks_only_what_is_missing_and_only_on_a_terminal() {
    assert_eq!(
        login_plan(Given {
            user: false,
            password: false,
            token: true,
            interactive: true
        }),
        LoginPlan::Token
    );
    assert_eq!(
        login_plan(Given {
            user: true,
            password: true,
            token: false,
            interactive: false
        }),
        LoginPlan::Ready
    );
    assert_eq!(
        login_plan(Given {
            user: true,
            password: false,
            token: false,
            interactive: true
        }),
        LoginPlan::AskPassword
    );
    assert_eq!(
        login_plan(Given {
            user: true,
            password: false,
            token: false,
            interactive: false
        }),
        LoginPlan::AskPassword,
        "piped stdin can carry the password"
    );
    assert_eq!(
        login_plan(Given {
            user: false,
            password: false,
            token: false,
            interactive: true
        }),
        LoginPlan::AskUserAndPassword
    );
    assert_eq!(
        login_plan(Given {
            user: false,
            password: true,
            token: false,
            interactive: true
        }),
        LoginPlan::AskUserAndPassword,
        "a password without a user still needs the user"
    );
    assert_eq!(
        login_plan(Given {
            user: false,
            password: false,
            token: false,
            interactive: false
        }),
        LoginPlan::Anonymous
    );
}

// @id TEST-UI-cli-010 @fr OR-08 @fr FR-42 @type UI
#[test]
fn complete_statements_run_without_a_semicolon_and_open_text_waits_for_more() {
    assert_eq!(classify("", Submit::Wait), Input::Empty);
    assert_eq!(classify("   \n", Submit::Wait), Input::Empty);
    assert_eq!(
        classify("SHOW COLLECTIONS", Submit::Wait),
        stmts(&["SHOW COLLECTIONS"])
    );
    assert_eq!(
        classify("show collections;", Submit::Wait),
        stmts(&["show collections"])
    );
    assert_eq!(classify("help find", Submit::Wait), stmts(&["help find"]));
    assert_eq!(
        classify("CREATE COLLECTION a; CREATE COLLECTION b;", Submit::Wait),
        stmts(&["CREATE COLLECTION a", "CREATE COLLECTION b"])
    );
    // Unfinished: open quote, $$ block, JSON brace, or a statement cut in the middle.
    assert_eq!(
        classify("INSERT INTO b DOC {\"t\": 1} NOTE 'open", Submit::Wait),
        Input::Incomplete
    );
    assert_eq!(
        classify(
            "INSERT INTO b DOC {} NOTE 'n' GRAPH $$ SET self:B",
            Submit::Wait
        ),
        Input::Incomplete
    );
    assert_eq!(
        classify("INSERT INTO b DOC {\"t\":", Submit::Wait),
        Input::Incomplete
    );
    assert_eq!(
        classify("FIND IN books\n  WHERE DOC.year <", Submit::Wait),
        Input::Incomplete
    );
    assert_eq!(
        classify("INSERT INTO books", Submit::Wait),
        Input::Incomplete
    );
    assert_eq!(
        classify("INSERT INTO books\n  DOC {\"t\": 1}", Submit::Wait),
        Input::Incomplete,
        "NOTE and GRAPH may follow"
    );
    assert_eq!(
        classify(
            "INSERT INTO books\n  DOC {\"t\": 1}\n  NOTE 'n'",
            Submit::Wait
        ),
        Input::Incomplete
    );
    // A finished multi-line statement runs.
    assert_eq!(
        classify(
            "FIND IN books\n  WHERE DOC.year < 1970\n  LIMIT 2;",
            Submit::Wait
        ),
        stmts(&["FIND IN books\n  WHERE DOC.year < 1970\n  LIMIT 2"])
    );
    // Por quê: a multi-line statement can go on with optional clauses (BINARY STREAM after
    // GRAPH), so, as in the Python REPL, it runs on ';' or an empty line, not when it first
    // parses (found by the walkthrough on 2026-12-09).
    assert_eq!(
        classify(
            "INSERT INTO b DOC {}\n  NOTE 'n'\n  GRAPH $$ SET self:B $$",
            Submit::Wait
        ),
        Input::Incomplete
    );
    assert_eq!(
        classify(
            "INSERT INTO b DOC {}\n  NOTE 'n'\n  GRAPH $$ SET self:B $$\n  BINARY STREAM 'f'",
            Submit::Force
        ),
        stmts(&["INSERT INTO b DOC {}\n  NOTE 'n'\n  GRAPH $$ SET self:B $$\n  BINARY STREAM 'f'"])
    );
    // A real error (not a missing end) is sent so the server explains it.
    assert_eq!(classify("FIND books", Submit::Wait), stmts(&["FIND books"]));
    // An empty line forces whatever is there.
    assert_eq!(
        classify("INSERT INTO books", Submit::Force),
        stmts(&["INSERT INTO books"])
    );
}

// @id TEST-UI-cli-011 @fr OR-08 @type UI
#[test]
fn meta_commands_follow_psql_and_the_repls() {
    for q in ["\\q", "exit", "quit", "exit()", "quit()", "EXIT", "\\quit"] {
        assert_eq!(classify(q, Submit::Wait), Input::Meta(Meta::Quit), "{q}");
    }
    assert_eq!(classify("\\?", Submit::Wait), Input::Meta(Meta::Help));
    assert_eq!(classify("help", Submit::Wait), Input::Meta(Meta::Help));
    assert_eq!(classify("\\l", Submit::Wait), Input::Meta(Meta::List));
    assert_eq!(
        classify("\\d", Submit::Wait),
        Input::Meta(Meta::Describe(None))
    );
    assert_eq!(
        classify("\\d books", Submit::Wait),
        Input::Meta(Meta::Describe(Some("books".into())))
    );
    assert_eq!(classify("\\du", Submit::Wait), Input::Meta(Meta::Users));
    assert_eq!(classify("\\x", Submit::Wait), Input::Meta(Meta::Expanded));
    assert_eq!(
        classify("\\json", Submit::Wait),
        Input::Meta(Meta::Format(true))
    );
    assert_eq!(
        classify("\\text", Submit::Wait),
        Input::Meta(Meta::Format(false))
    );
    assert_eq!(
        classify("\\lang pt-BR", Submit::Wait),
        Input::Meta(Meta::Lang("pt-BR".into()))
    );
    assert_eq!(
        classify("\\i demo.4ql", Submit::Wait),
        Input::Meta(Meta::Include("demo.4ql".into()))
    );
    assert_eq!(
        classify("\\conninfo", Submit::Wait),
        Input::Meta(Meta::ConnInfo)
    );
    assert_eq!(
        classify("\\zz", Submit::Wait),
        Input::Meta(Meta::Unknown("\\zz".into()))
    );
}

#[test]
fn prompts_show_the_role_and_continuation() {
    assert_eq!(prompt(Account::Admin, Line::First), "4alldb=# ");
    assert_eq!(prompt(Account::Regular, Line::First), "4alldb=> ");
    assert_eq!(prompt(Account::Admin, Line::Continuation), "4alldb-# ");
    assert_eq!(prompt(Account::Regular, Line::Continuation), "4alldb-> ");
}

// @id TEST-UI-cli-020 @fr FR-50 @type UI
#[test]
fn tables_get_a_bold_header_dim_nulls_and_cyan_ids_and_nothing_else_changes() {
    let id = "018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27";
    let table = format!("id | n\n---+---\n{id} | \u{2205}\n\n2 found   (1 ms)\n");
    let c = colorize(&table);
    assert!(c.starts_with("\x1b[1mid | n\x1b[0m\n---+---\n"), "{c:?}");
    assert!(c.contains(&format!("\x1b[36m{id}\x1b[0m")), "{c:?}");
    assert!(c.contains("\x1b[2m\u{2205}\x1b[0m"), "{c:?}");
    assert!(c.ends_with("2 found   (1 ms)\n"), "{c:?}");
    let plain = "Collection books created.\n";
    assert_eq!(colorize(plain), plain);
    let near = "018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c2"; // 35 chars: not an id
    assert_eq!(colorize(&format!("{near}\n")), format!("{near}\n"));
}

// @id TEST-UI-cli-022 @fr OR-08 @type UI
#[test]
fn typed_statements_are_highlighted_by_token_and_text_stays_intact() {
    let line = "find in books where doc.title = 'Dune $$' and n = 3 $$ SET self:Book $$";
    let h = highlight(line);
    let plain: String = strip_ansi(&h);
    assert_eq!(plain, line, "only color codes are added");
    assert!(
        h.contains("\x1b[1;34mfind\x1b[0m"),
        "keyword, any case: {h:?}"
    );
    assert!(
        h.contains("\x1b[32m'Dune $$'\x1b[0m"),
        "string, $$ inside it is text: {h:?}"
    );
    assert!(
        h.contains("\x1b[33m$$ SET self:Book $$\x1b[0m"),
        "cypher block: {h:?}"
    );
    assert!(
        !h.contains("\x1b[1;34mbooks"),
        "names are not keywords: {h:?}"
    );
    assert!(!h.contains("\x1b[1;34mtitle"), "{h:?}");
    assert_eq!(highlight("\\x"), "\x1b[1m\\x\x1b[0m", "meta-command");
    // An unterminated quote must not hide the rest of the line or panic.
    assert_eq!(strip_ansi(&highlight("FIND 'abc")), "FIND 'abc");
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            for d in it.by_ref() {
                if d == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

// @id TEST-UI-cli-023 @fr OR-08 @type UI
#[test]
fn completion_depends_on_where_the_cursor_is() {
    let colls = ["books".to_owned(), "boats".to_owned(), "films".to_owned()];
    let c = |l: &str| complete_at(l, l.len(), &colls);
    assert_eq!(
        c("FIND IN bo"),
        (8, vec!["boats".into(), "books".into()]),
        "collections after IN"
    );
    assert_eq!(c("INSERT INTO f"), (12, vec!["films".into()]));
    assert_eq!(c("\\d fi"), (3, vec!["films".into()]));
    let (at, meta) = c("\\j");
    assert_eq!((at, meta), (0, vec!["\\json".to_owned()]));
    let (_, kw) = c("FIND IN books WH");
    assert_eq!(
        kw,
        vec!["WHERE".to_owned()],
        "keywords elsewhere, not collections"
    );
    assert_eq!(
        c("FIND IN ").1.len(),
        3,
        "empty word after IN lists every collection"
    );
    assert!(
        c("FIND ").1.is_empty(),
        "empty word elsewhere offers nothing"
    );
}

// @id TEST-UI-cli-024 @fr OR-08 @type UI
#[test]
fn the_pager_starts_only_for_output_taller_than_the_terminal() {
    assert!(!needs_pager("a\nb\n", Some(24)));
    assert!(
        !needs_pager(&"x\n".repeat(23), Some(24)),
        "leaves a line for the prompt"
    );
    assert!(needs_pager(&"x\n".repeat(24), Some(24)));
    assert!(
        !needs_pager(&"x\n".repeat(500), None),
        "unknown height never pages"
    );
    assert_eq!(pager_command(Some("less -R")), vec!["less", "-R"]);
    assert_eq!(
        pager_command(Some("  ")),
        vec!["less", "-FRX"],
        "blank PAGER = default"
    );
    assert_eq!(pager_command(None), vec!["less", "-FRX"]);
}

// @id TEST-UI-cli-033 @fr OR-08 @type UI
#[test]
fn the_version_command_is_recognized_and_completed() {
    assert_eq!(classify("\\v", Submit::Wait), Input::Meta(Meta::Version));
    assert_eq!(
        classify("\\version", Submit::Wait),
        Input::Meta(Meta::Version)
    );
    assert_eq!(
        classify("  \\v  ", Submit::Wait),
        Input::Meta(Meta::Version)
    );
    assert_eq!(
        classify("\\vv", Submit::Wait),
        Input::Meta(Meta::Unknown("\\vv".into())),
        "only the exact command"
    );
    let (at, c) = complete_at("\\ver", 4, &[]);
    assert_eq!((at, c), (0, vec!["\\version".to_owned()]));
    assert!(complete_at("\\", 1, &[]).1.contains(&"\\v".to_owned()));
}

// @id TEST-UI-cli-036 @fr OR-08 @type UI
#[test]
fn timing_and_pager_are_toggles_and_the_elapsed_time_can_be_removed_from_text() {
    assert_eq!(
        classify("\\timing", Submit::Wait),
        Input::Meta(Meta::Timing)
    );
    assert_eq!(classify("\\pager", Submit::Wait), Input::Meta(Meta::Pager));
    assert_eq!(
        classify("\\timingx", Submit::Wait),
        Input::Meta(Meta::Unknown("\\timingx".into()))
    );
    let all = complete_at("\\", 1, &[]).1;
    assert!(all.contains(&"\\timing".to_owned()) && all.contains(&"\\pager".to_owned()));
    // Summary line: the suffix goes, the sentence stays.
    assert_eq!(
        strip_timing("name\n----\n a\n\n1 collection.   (0.1 ms)\n"),
        "name\n----\n a\n\n1 collection.\n"
    );
    assert_eq!(
        strip_timing("Coleção criada.   (101,1 ms)\n"),
        "Coleção criada.\n"
    );
    // A response that is only the timing disappears entirely.
    assert_eq!(strip_timing("(0.0 ms)\n"), "");
    // Every unit the server may print is removed; other parentheses with a number are not.
    for t in ["850 µs", "12,1 s", "2.1 min", "1,5 h", "2.0 d"] {
        assert_eq!(strip_timing(&format!("done   ({t})\n")), "done\n", "{t}");
    }
    assert_eq!(strip_timing("size (3 MB)\n"), "size (3 MB)\n");
    // Text that has no timing, or whose last parentheses are not a timing, is untouched.
    assert_eq!(
        strip_timing("Found (many) records.\n"),
        "Found (many) records.\n"
    );
    assert_eq!(strip_timing("plain\n"), "plain\n");
    assert_eq!(strip_timing(""), "");
    // Only the last line is looked at.
    assert_eq!(
        strip_timing("first   (1 ms)\nsecond   (2 ms)\n"),
        "first   (1 ms)\nsecond\n"
    );
}

// @id TEST-UI-cli-038 @fr OR-08 @type UI
#[test]
fn the_current_collection_is_set_cleared_shown_in_the_prompt_and_completed() {
    assert_eq!(
        classify("\\c books", Submit::Wait),
        Input::Meta(Meta::Use(Some("books".into())))
    );
    assert_eq!(classify("\\c", Submit::Wait), Input::Meta(Meta::Use(None)));
    assert_eq!(
        classify("\\cx", Submit::Wait),
        Input::Meta(Meta::Unknown("\\cx".into()))
    );
    assert_eq!(
        prompt_in(Account::Admin, Line::First, Some("books")),
        "4alldb(books)=# "
    );
    assert_eq!(
        prompt_in(Account::Regular, Line::Continuation, Some("books")),
        "4alldb(books)-> "
    );
    assert_eq!(
        prompt_in(Account::Admin, Line::First, None),
        prompt(Account::Admin, Line::First)
    );
    let colls = ["books".to_owned(), "boats".to_owned()];
    assert_eq!(
        complete_at("\\c bo", 5, &colls),
        (3, vec!["boats".to_owned(), "books".to_owned()])
    );
}

// Why: the community client must not offer what only the enterprise server runs.
#[test]
fn completion_and_shell_help_offer_only_community_commands() {
    let (_, meta) = complete_at("\\", 1, &[]);
    for paid in ["\\du", "\\l+", "\\db"] {
        assert!(!meta.iter().any(|m| m == paid), "{paid}: {meta:?}");
    }
    for paid in ["DATABASE", "DATABASES", "GRANT", "ROLE", "USERS"] {
        assert!(!KEYWORDS.contains(&paid), "{paid}");
    }
    for lang in [Lang::EnUs, Lang::PtBr] {
        let meta = t(lang, "cli.meta_help", &[]);
        let usage = t(lang, "cli.usage", &[]);
        let meta_lower = meta.to_ascii_lowercase();
        for paid in ["\\du", "\\l+", "\\db", "database", "grant", "role", "users"] {
            assert!(!meta_lower.contains(paid), "{lang:?} {paid}: {meta}");
        }
        // Por quê: o solicitante pediu (2026-12-17) que a ajuda documente `--database`,
        // ainda que restrito à edição enterprise; os comandos e palavras-chave pagos
        // continuam fora da ajuda do cliente community.
        assert!(usage.contains("--database"), "{lang:?}: {usage}");
        assert!(usage.contains("FOURALLDB_DATABASE"), "{lang:?}: {usage}");
        let rest = usage.to_ascii_lowercase().replace("database", "");
        for paid in ["grant", "role", "users"] {
            assert!(!rest.contains(paid), "{lang:?} {paid}: {usage}");
        }
    }
}
