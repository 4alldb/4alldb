// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::*;
use crate::repl::Submit;

// @id TEST-UI-cli-003 @fr OR-08 @type UI
// Por quê: the requester asked (2026-12-09) for a more flexible shell where a complete statement
// runs without ';'. The cases with ';' inside quotes and $$ blocks keep their meaning.
#[test]
fn input_waits_for_open_quotes_and_dollar_blocks_but_not_for_a_semicolon() {
    use repl::{Input, classify};
    assert_eq!(
        classify("FIND IN books", Submit::Wait),
        Input::Statements(vec!["FIND IN books".into()])
    );
    assert_eq!(
        classify("FIND IN books;", Submit::Wait),
        Input::Statements(vec!["FIND IN books".into()])
    );
    assert_eq!(
        classify(
            "INSERT INTO b DOC {} NOTE 'a;' GRAPH $$SET self:X;",
            Submit::Wait
        ),
        Input::Incomplete
    );
    assert!(
        matches!(classify("INSERT INTO b DOC {} NOTE 'a;' GRAPH $$SET self:X;$$;", Submit::Wait), Input::Statements(v) if v.len() == 1)
    );
    assert_eq!(
        classify("FIND IN b WHERE DOC.t = 'x;", Submit::Wait),
        Input::Incomplete
    );
    assert_eq!(classify("\\q", Submit::Wait), Input::Meta(repl::Meta::Quit));
}

// @id TEST-UI-cli-004 @fr OR-08 @type UI
#[test]
fn completion_suggests_keywords_and_collection_names() {
    use rustyline::completion::Completer;
    // Por quê: Shell gained a `hinter` field (history hints); the completion asserts are unchanged.
    let h = Shell {
        color: false,
        hinter: rustyline::hint::HistoryHinter::new(),
        collections: std::cell::RefCell::new(vec![
            "books".into(),
            "bookmarks".into(),
            "films".into(),
        ]),
    };
    let hist = rustyline::history::DefaultHistory::new();
    let ctx = rustyline::Context::new(&hist);
    let (s, c) = h.complete("FIN", 3, &ctx).unwrap();
    assert_eq!((s, c), (0, vec!["FIND".to_owned()]));
    let (s, mut c) = h.complete("FIND IN boo", 11, &ctx).unwrap();
    c.sort();
    assert_eq!(
        (s, c),
        (8, vec!["bookmarks".to_owned(), "books".to_owned()])
    );
}

#[test]
fn params_take_json_values_or_fall_back_to_strings() {
    let a = parse_args(&[
        "--param".into(),
        "y=1965".into(),
        "--param".into(),
        "t=Dune".into(),
        "--json".into(),
        "-c".into(),
        "FIND IN b".into(),
    ])
    .unwrap();
    assert_eq!(a.params["y"], json!(1965));
    assert_eq!(a.params["t"], json!("Dune"));
    assert!(a.json);
    assert!(parse_args(&["--bogus".into()]).is_err());
}

// @id TEST-UI-cli-100 @fr FR-58 @type UI
// Finding a08: a large parameter value comes from a file, past the OS limit on one argv entry.
#[test]
fn a_parameter_value_can_be_read_from_a_file_and_stays_a_string() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    let big = "palavra ".repeat(80_000); // 640 000 bytes, far above the 128 KiB argv limit
    std::fs::write(&path, &big).unwrap();
    assert_eq!(
        param_value(&format!("@{}", path.display())).unwrap(),
        Value::String(big)
    );
    // Digits in a file stay text; only inline values are parsed as JSON.
    std::fs::write(&path, "123").unwrap();
    assert_eq!(
        param_value(&format!("@{}", path.display())).unwrap(),
        Value::String("123".into())
    );
    assert_eq!(param_value("123").unwrap(), serde_json::json!(123));
    assert_eq!(
        param_value("not json").unwrap(),
        Value::String("not json".into())
    );
    let missing = param_value("@/definitely/not/here.txt").unwrap_err();
    assert!(missing.contains("/definitely/not/here.txt"), "{missing}");
}

// @id TEST-UI-cli-102 @fr FR-85 @fr FR-101 @type UI
// Por quê: o solicitante pediu (2026-12-17) que `--database` valha também para o ingest,
// antes ou depois do subcomando.
#[test]
fn database_option_is_accepted_before_or_after_ingest() {
    for args in [
        [
            "--database",
            "vendas",
            "ingest",
            "/tmp",
            "--collection",
            "books",
        ],
        [
            "ingest",
            "/tmp",
            "--collection",
            "books",
            "--database",
            "vendas",
        ],
    ] {
        let argv: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let a = parse_args(&argv).unwrap();
        assert_eq!(a.database.as_deref(), Some("vendas"));
        let (kind, req) = a.sub.unwrap();
        assert_eq!(kind, Subcommand::Ingest);
        assert_eq!(req.collection.as_deref(), Some("books"));
    }
}

// @id TEST-UI-cli-103 @fr OR-08 @type UI
// Por quê: o solicitante usa `4alldb help ingest`; a ajuda precisa funcionar sem conexão.
#[test]
fn help_accepts_a_command_topic_and_ingest_accepts_help() {
    let a = parse_args(&["help".into(), "ingest".into()]).unwrap();
    assert!(a.help);
    assert_eq!(a.help_topic.as_deref(), Some("ingest"));
    let a = parse_args(&["ingest".into(), "--help".into()]).unwrap();
    assert!(a.help);
    assert!(matches!(a.sub, Some((Subcommand::Ingest, _))));
}

// @id TEST-UI-cli-105 @fr OR-08 @type UI
// Por quê: o solicitante pediu (2026-12-18) que a ajuda mostre `--opção VALOR`, a forma que
// o console aceita; `--collection=X` e `--database=X` falham em parse_args.
#[test]
fn help_shows_options_in_the_space_separated_syntax_the_console_accepts() {
    for lang in Lang::ALL {
        for key in ["cli.usage", "cli.ingest_help"] {
            let text = t(lang, key, &[]);
            for flag in [
                "--collection",
                "--database",
                "--clean",
                "--dedup",
                "--mode",
                "--limit",
            ] {
                assert!(
                    !text.contains(&format!("{flag}=")),
                    "{lang:?} {key}: {flag}= is not accepted by parse_args: {text}"
                );
                assert!(
                    text.contains(&format!("{flag} ")),
                    "{lang:?} {key}: {flag} needs the space form: {text}"
                );
            }
        }
        let usage = t(lang, "cli.usage", &[]);
        for flag in [
            "--host", "--port", "--user", "--token", "--ca", "--lang", "--file", "--param",
        ] {
            assert!(
                !usage.contains(&format!("{flag}=")),
                "{lang:?}: {flag}= is not accepted by parse_args: {usage}"
            );
            assert!(
                usage.contains(&format!("{flag} ")),
                "{lang:?}: {flag} needs the space form: {usage}"
            );
        }
    }
}

// @id TEST-UI-cli-104 @fr FR-125 @type UI
#[test]
fn ingest_cleaning_dedup_and_legacy_flags_parse() {
    let a = parse_args(&[
        "ingest".into(),
        "/tmp".into(),
        "--collection".into(),
        "books".into(),
        "--clean=none".into(),
        "--dedup=skip".into(),
        "--strict".into(),
        "--repair".into(),
    ])
    .unwrap();
    let (_, req) = a.sub.unwrap();
    assert_eq!(req.clean, ingest::Clean::None);
    assert_eq!(req.dedup, ingest::Dedup::Skip);
    assert!(req.strict && req.repair);
    let legacy = parse_args(&[
        "ingest".into(),
        "/tmp".into(),
        "--collection".into(),
        "books".into(),
        "--legacy".into(),
    ])
    .unwrap();
    let (_, req) = legacy.sub.unwrap();
    assert_eq!(req.clean, ingest::Clean::None);
    assert_eq!(req.dedup, ingest::Dedup::Off);
    assert!(
        parse_args(&[
            "ingest".into(),
            "/tmp".into(),
            "--clean".into(),
            "bogus".into()
        ])
        .is_err()
    );
    assert!(
        parse_args(&[
            "ingest".into(),
            "/tmp".into(),
            "--dedup".into(),
            "bogus".into()
        ])
        .is_err()
    );
}

// @id TEST-UI-cli-101 @fr FR-85 @type UI
// Why: the shell switches and lists databases; \c keeps meaning "current collection".
#[test]
fn the_shell_switches_and_lists_databases() {
    use repl::{Input, classify};
    assert_eq!(
        classify("\\db vendas", Submit::Wait),
        Input::Meta(repl::Meta::Database(Some("vendas".into())))
    );
    assert_eq!(
        classify("\\db", Submit::Wait),
        Input::Meta(repl::Meta::Database(None))
    );
    assert_eq!(
        classify("\\l+", Submit::Wait),
        Input::Meta(repl::Meta::Databases)
    );
    assert_eq!(classify("\\l", Submit::Wait), Input::Meta(repl::Meta::List));
    assert_eq!(
        repl::location_label(Some("vendas"), Some("pedidos")).as_deref(),
        Some("vendas/pedidos")
    );
    assert_eq!(
        repl::location_label(Some("default"), Some("books")).as_deref(),
        Some("books")
    );
    assert_eq!(
        repl::location_label(Some("vendas"), None).as_deref(),
        Some("vendas/")
    );
    assert_eq!(repl::location_label(Some("default"), None), None);
}
