// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::*;
use crate::engine::{MsgRef, Status, Warning};
use crate::fql::Verbosity;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

fn outcome() -> Outcome {
    let mut o = Outcome {
        status: Status::Ok,
        counts: BTreeMap::from([("matched".into(), 3), ("returned".into(), 2)]),
        ids: vec![
            "018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27".into(),
            "018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c28".into(),
        ],
        columns: vec!["DOC.title".into(), "SCORE".into(), "BINARY.size".into()],
        rows: vec![
            json!({"DOC.title": "Dune", "SCORE": 0.8215, "BINARY.size": 1234567})
                .as_object()
                .unwrap()
                .clone(),
            json!({"DOC.title": "Emma", "SCORE": 0.41, "BINARY.size": null})
                .as_object()
                .unwrap()
                .clone(),
        ],
        record_rows: false,
        warnings: vec![Warning {
            code: "I18N-FALLBACK".into(),
            args: vec![
                ("name".into(), "fr-FR".into()),
                ("lang".into(), "en-US".into()),
            ],
        }],
        summary: Some(MsgRef::new(
            "summary.found",
            &[
                ("count", "3".into()),
                ("collection", "books".into()),
                ("best_name", "Dune".into()),
                ("best_score", "0.82".into()),
            ],
        )),
        plan: None,
        verbosity: Verbosity::Brief,
        elapsed: Duration::from_micros(4200),
        extra: Map::new(),
    };
    o.extra.insert("note".into(), json!("x"));
    o
}

fn strip_text(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for k in ["message", "summary", "hint"] {
                m.remove(k);
            }
            m.values_mut().for_each(strip_text);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_text),
        _ => {}
    }
}

// @id TEST-UNIT-render-001 @fr FR-51 @fr FR-61 @type UNIT
#[test]
fn json_has_the_same_structure_in_every_language() {
    let o = outcome();
    let (mut en, mut pt) = (response_json(&o, Lang::EnUs), response_json(&o, Lang::PtBr));
    assert_eq!(
        en["summary"],
        json!("Found 3 records in books. Best match: Dune (score 0.82).")
    );
    assert_eq!(
        pt["summary"],
        // Por quê: FR-62 requires localized numbers in text; the draft expected "0.82" in pt-BR.
        json!("3 registros encontrados em books. Melhor resultado: Dune (score 0,82).")
    );
    for k in [
        "status",
        "counts",
        "elapsed_ms",
        "warnings",
        "ids",
        "columns",
        "rows",
    ] {
        assert!(en.get(k).is_some(), "{k}");
    }
    assert_eq!(en["warnings"][0]["code"], json!("I18N-FALLBACK"));
    assert_eq!(en["elapsed_ms"], json!(4.2));
    strip_text(&mut en);
    strip_text(&mut pt);
    assert_eq!(en, pt);
}

// @id TEST-SNAP-text-008 @fr FR-50 @type SNAPSHOT
// @id TEST-UNIT-render-002 @fr FR-50 @fr FR-62 @fr NFR-06 @type UNIT
#[test]
fn text_and_json_carry_the_same_content_with_localized_numbers_in_text_only() {
    let o = outcome();
    let j = response_json(&o, Lang::PtBr);
    assert_eq!(
        j["rows"][0]["BINARY.size"],
        json!(1234567),
        "JSON numbers are neutral"
    );
    let en = response_text(&o, Lang::EnUs);
    let pt = response_text(&o, Lang::PtBr);
    for s in ["DOC.title", "SCORE", "Dune", "Emma"] {
        assert!(en.contains(s) && pt.contains(s), "{s}");
    }
    assert!(en.contains("1,234,567") && en.contains("0.8215"));
    assert!(pt.contains("1.234.567") && pt.contains("0,8215"));
    assert!(en.contains("Found 3 records in books. Best match: Dune (score 0.82)."));
    assert!(
        pt.contains("O idioma fr-FR não é suportado"),
        "warnings are rendered too"
    );
}

// @id TEST-UNIT-render-003 @fr FR-52 @type UNIT
#[test]
fn errors_have_code_message_position_fragment_and_hint() {
    let stmt = "INSERT INTO books\n  DOC {}\n  NOTE 'n'\n  GRAPH $$MERGE (a:A)$$";
    let at = stmt.find("MERGE").unwrap();
    let mut e = DbError::new("4QL-CYPHER-NO-SELF", &[]);
    e.span = Some((at, 11));
    let en = error_json(&e, stmt, Lang::EnUs);
    assert_eq!(en["code"], json!("4QL-CYPHER-NO-SELF"));
    assert_eq!(en["line"], json!(4));
    assert_eq!(en["column"], json!(11));
    assert_eq!(en["fragment"], json!("MERGE (a:A)"));
    assert_eq!(
        en["message"],
        json!("The graph statement does not reference self.")
    );
    assert!(en["hint"].as_str().unwrap().contains("SET self:Book"));
    let pt = error_json(&e, stmt, Lang::PtBr);
    assert_eq!(pt["message"], json!("A instrução de grafo não usa self."));
    assert_eq!(pt["code"], en["code"]);
    let txt = error_text(&e, stmt, Lang::PtBr);
    assert!(txt.contains("4QL-CYPHER-NO-SELF") && txt.contains("4:11") && txt.contains("dica"));
    let syntax = DbError {
        code: "4QL-SYNTAX-001".into(),
        args: vec![("detail".into(), "IN expected, found books".into())],
        span: Some((5, 5)),
        detail: String::new(),
    };
    let s = error_json(&syntax, "FIND books", Lang::EnUs);
    assert_eq!(
        s["message"],
        json!("Syntax error: IN expected, found books."),
        "numbered codes use the base message"
    );
    let nospan = error_json(&DbError::new("AUTH-FAILED", &[]), "", Lang::EnUs);
    assert!(nospan["line"].is_null() && nospan["fragment"].is_null());
}

// @id TEST-UNIT-render-004 @fr FR-49 @fr FR-51 @type UNIT
#[test]
fn quiet_output_has_no_summary_and_full_output_renders_record_blocks() {
    let mut q = outcome();
    q.verbosity = Verbosity::Quiet;
    q.summary = None;
    q.columns = vec!["id".into()];
    q.rows = q
        .ids
        .iter()
        .map(|i| json!({"id": i}).as_object().unwrap().clone())
        .collect();
    let j = response_json(&q, Lang::EnUs);
    assert!(j.get("summary").is_none());
    assert_eq!(
        response_text(&q, Lang::EnUs).lines().next().unwrap(),
        "2 records: 018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27, 018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c28"
    );
    let mut f = outcome();
    f.verbosity = Verbosity::Full;
    f.columns = vec!["id".into(), "doc".into()];
    f.rows = vec![
        json!({"id": "X", "doc": {"title": "Dune", "year": 1965}})
            .as_object()
            .unwrap()
            .clone(),
    ];
    let txt = response_text(&f, Lang::EnUs);
    assert!(
        txt.contains("id: X") && txt.contains("\"title\": \"Dune\""),
        "{txt}"
    );
}

// @id TEST-UNIT-render-005 @fr FR-74 @fr NFR-05 @type UNIT
#[test]
fn a_star_column_renders_the_whole_row_instead_of_blank_cells() {
    let o = Outcome {
        status: Status::Ok,
        counts: BTreeMap::from([("matched".into(), 1)]),
        ids: vec!["X".into()],
        columns: vec!["*".into()],
        rows: vec![
            json!({"id": "X", "labels": ["Record", "Book"], "owner": null})
                .as_object()
                .unwrap()
                .clone(),
        ],
        record_rows: false,
        warnings: vec![],
        summary: None,
        plan: None,
        verbosity: Verbosity::Brief,
        elapsed: Duration::from_micros(100),
        extra: Map::new(),
    };
    let txt = response_text(&o, Lang::EnUs);
    assert!(txt.contains("\"labels\":[\"Record\",\"Book\"]"), "{txt}");
    assert!(txt.contains("\"id\":\"X\""), "{txt}");
}

// @id TEST-UNIT-render-006 @fr FR-05 @fr NFR-06 @type UNIT
#[test]
fn a_cell_cut_to_fit_is_marked_with_an_ellipsis() {
    let mut o = outcome();
    o.columns = vec!["doc".into()];
    o.rows = vec![json!({"doc": "x".repeat(200)}).as_object().unwrap().clone()];
    let txt = response_text(&o, Lang::EnUs);
    assert!(txt.contains('…'), "no truncation marker: {txt}");
    assert!(
        txt.lines()
            .filter(|l| l.starts_with(' '))
            .all(|l| l.chars().count() <= 62),
        "a cell must not run past the column cap: {txt}"
    );
}

fn table_of(cols: &[&str], rows: Vec<serde_json::Value>) -> Outcome {
    let mut o = outcome();
    o.columns = cols.iter().map(|c| (*c).to_owned()).collect();
    o.rows = rows
        .into_iter()
        .map(|r| r.as_object().unwrap().clone())
        .collect();
    o
}

fn cols(line: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(line)
}

// @id TEST-UI-render-020 @fr FR-50 @type UNIT
#[test]
fn wide_characters_keep_table_columns_aligned() {
    let o = table_of(
        &["name", "n"],
        vec![
            json!({"name": "日本語の本", "n": 1}),
            json!({"name": "ab", "n": 2}),
            json!({"name": "é😀", "n": 3}),
        ],
    );
    let txt = response_text(&o, Lang::EnUs);
    let bars: Vec<usize> = txt
        .lines()
        .take(5)
        .filter(|l| l.contains('|'))
        .map(|l| cols(&l[..l.find('|').unwrap()]))
        .collect();
    assert_eq!(bars.len(), 4, "{txt}");
    assert!(bars.windows(2).all(|w| w[0] == w[1]), "{bars:?}\n{txt}");
}

// @id TEST-UI-render-021 @fr FR-50 @type UNIT
#[test]
fn a_null_cell_is_not_confused_with_an_empty_string() {
    let o = table_of(
        &["a", "b"],
        vec![json!({"a": null, "b": 1}), json!({"a": "", "b": 2})],
    );
    let txt = response_text(&o, Lang::EnUs);
    let rows: Vec<&str> = txt.lines().skip(2).take(2).collect();
    assert!(rows[0].contains('\u{2205}'), "{txt}");
    assert!(!rows[1].contains('\u{2205}'), "{txt}");
}

// @id TEST-UI-render-022 @fr FR-50 @type UNIT
#[test]
fn a_multiline_value_stays_on_one_table_row() {
    let o = table_of(
        &["note", "n"],
        vec![json!({"note": "line one\nline two\r\nthree", "n": 1})],
    );
    let txt = response_text(&o, Lang::EnUs);
    let row = txt.lines().nth(2).unwrap();
    assert!(
        row.contains("line one\u{23ce}line two\u{23ce}three"),
        "{txt}"
    );
    assert!(row.trim_end().ends_with('1'), "{txt}");
}

// @id TEST-UI-render-023 @fr FR-50 @type UNIT
#[test]
fn tables_shrink_to_the_terminal_width_and_mark_the_cuts() {
    let o = table_of(
        &["title", "summary", "year"],
        vec![
            json!({"title": "T".repeat(50), "summary": "S".repeat(80), "year": 1965}),
            json!({"title": "short", "summary": "tiny", "year": 2001}),
        ],
    );
    for width in [40usize, 60, 100] {
        let txt = response_text_w(&o, Lang::EnUs, Some(width));
        let table: Vec<&str> = txt.lines().take(4).collect();
        assert!(
            table.iter().all(|l| cols(l) <= width),
            "width {width}: {table:?}"
        );
        assert!(table[2].contains('…'), "width {width}: {txt}");
        // Por quê: integers below 10 000 are no longer grouped (a year reads as 1965).
        assert!(table[2].contains("1965"), "{txt}");
    }
    let wide = response_text_w(&o, Lang::EnUs, None);
    assert_eq!(
        wide,
        response_text(&o, Lang::EnUs),
        "no width = old behaviour"
    );
}

// @id TEST-UNIT-render-007 @fr FR-50 @fr FR-62 @type UNIT
#[test]
fn numeric_columns_are_right_aligned() {
    let mut o = outcome();
    o.columns = vec!["title".into(), "size".into()];
    o.rows = vec![
        json!({"title": "Dune", "size": 7})
            .as_object()
            .unwrap()
            .clone(),
        json!({"title": "Emma", "size": 1234567})
            .as_object()
            .unwrap()
            .clone(),
    ];
    let txt = response_text(&o, Lang::PtBr);
    let end = |needle: &str| {
        txt.lines()
            .find(|l| l.contains(needle))
            .map(|l| l.trim_end().chars().count())
            .unwrap()
    };
    assert_eq!(end("title"), end("Dune"), "{txt}");
    assert_eq!(
        end("Emma"),
        end("Dune"),
        "numbers end on the same column: {txt}"
    );
    assert!(txt.contains("1.234.567"), "localized digits: {txt}");
}

// @id TEST-UNIT-render-008 @fr FR-51 @fr FR-62 @type UNIT
#[test]
fn the_best_match_sentence_appears_only_once() {
    let mut o = outcome();
    o.summary = Some(MsgRef::new(
        "summary.found_multi",
        &[
            ("count", "1".into()),
            ("collection", "*".into()),
            ("best_name", "Dune".into()),
            ("best_score", "0.82".into()),
        ],
    ));
    let txt = response_text(&o, Lang::PtBr);
    assert_eq!(txt.matches("Melhor resultado").count(), 1, "{txt}");
    assert!(txt.contains("(score 0,82)"), "{txt}");
}

// @id TEST-UNIT-render-010 @fr FR-50 @type UNIT
#[test]
fn a_list_of_scalars_reads_as_a_comma_separated_cell() {
    let mut o = outcome();
    o.columns = vec!["labels".into()];
    o.rows = vec![
        json!({"labels": ["Record", "Book"]})
            .as_object()
            .unwrap()
            .clone(),
    ];
    let txt = response_text(&o, Lang::EnUs);
    assert!(txt.contains("Record, Book"), "{txt}");
    assert!(!txt.contains("[\"Record\""), "{txt}");
}

// @id TEST-UNIT-render-009 @fr FR-52 @type UNIT
#[test]
fn a_control_character_in_the_statement_keeps_the_error_marker_aligned() {
    let stmt = "FIND \u{16} IN books";
    let at = stmt.find("IN").unwrap();
    let e = DbError {
        code: "4QL-SYNTAX-001".into(),
        args: vec![("detail".into(), "collection name expected".into())],
        span: Some((at, 2)),
        detail: String::new(),
    };
    let txt = error_text(&e, stmt, Lang::EnUs);
    assert!(!txt.contains('\u{16}'), "raw control character: {txt:?}");
    assert!(txt.contains("FIND · IN books"), "{txt}");
}

// @id TEST-UI-render-024 @fr FR-52 @type UNIT
#[test]
fn the_error_marker_lines_up_under_wide_characters() {
    let stmt = "FIND IN 日本語😀 WHERE !";
    let at = stmt.find('!').unwrap();
    let e = DbError {
        code: "4QL-SYNTAX-001".into(),
        args: vec![("detail".into(), "bad".into())],
        span: Some((at, 1)),
        detail: String::new(),
    };
    let txt = error_text(&e, stmt, Lang::EnUs);
    let lines: Vec<&str> = txt.lines().collect();
    let (code_line, caret) = (lines[1], lines[2]);
    let bang = code_line.find('!').unwrap();
    let caret_at = caret.find('^').unwrap();
    assert_eq!(cols(&code_line[..bang]), cols(&caret[..caret_at]), "{txt}");
}

// @id TEST-UI-render-025 @fr FR-50 @type UNIT
#[test]
fn expanded_output_numbers_each_record_in_the_session_language() {
    let mut f = outcome();
    f.verbosity = Verbosity::Full;
    f.columns = vec!["id".into(), "doc".into()];
    f.rows = (1..=2)
        .map(|i| {
            json!({"id": format!("X{i}"), "doc": {"n": i}})
                .as_object()
                .unwrap()
                .clone()
        })
        .collect();
    let en = response_text(&f, Lang::EnUs);
    let pt = response_text(&f, Lang::PtBr);
    let heads = |t: &str| -> Vec<String> {
        t.lines()
            .filter(|l| l.starts_with("-["))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(heads(&en), ["-[ record 1 ]-", "-[ record 2 ]-"], "{en}");
    assert_eq!(heads(&pt), ["-[ registro 1 ]-", "-[ registro 2 ]-"], "{pt}");
    assert!(en.find("-[ record 1 ]-").unwrap() < en.find("id: X1").unwrap());
    assert!(en.find("id: X1").unwrap() < en.find("-[ record 2 ]-").unwrap());
}

// @id TEST-UI-render-026 @fr FR-62 @type UNIT
#[test]
fn integers_below_ten_thousand_stay_ungrouped_so_a_year_reads_as_a_year() {
    let o = table_of(
        &["n"],
        vec![
            json!({"n": 1984}),
            json!({"n": 9999}),
            json!({"n": -1500}),
            json!({"n": 10000}),
            json!({"n": 1234567}),
            json!({"n": 1234.5}),
        ],
    );
    let en = response_text(&o, Lang::EnUs);
    let pt = response_text(&o, Lang::PtBr);
    for want in ["1984", "9999", "-1500", "10,000", "1,234,567", "1,234.5"] {
        assert!(en.lines().any(|l| l.trim() == want), "en-US {want}: {en}");
    }
    for want in ["1984", "9999", "-1500", "10.000", "1.234.567", "1.234,5"] {
        assert!(pt.lines().any(|l| l.trim() == want), "pt-BR {want}: {pt}");
    }
}

// @id TEST-UNIT-render-003 @fr FR-50 @fr FR-62 @type UNIT
#[test]
fn elapsed_time_uses_the_unit_that_fits_its_size_and_never_overflows_it() {
    use crate::i18n::format_duration;
    use std::time::Duration;
    let us = Duration::from_micros;
    for (micros, en) in [
        (0, "0 µs"),
        (850, "850 µs"),
        (999, "999 µs"),
        (1_000, "1.0 ms"),
        (101_100, "101.1 ms"),
        (999_940, "999.9 ms"),
        // Rounding never prints 1,000.0 ms or 60.0 s.
        (999_960, "1.0 s"),
        (12_129_600, "12.1 s"),
        (59_960_000, "1.0 min"),
        (125_000_000, "2.1 min"),
        (3_599_000_000, "1.0 h"),
        (5_400_000_000, "1.5 h"),
        (86_399_000_000, "1.0 d"),
        (172_800_000_000, "2.0 d"),
    ] {
        assert_eq!(format_duration(us(micros), Lang::EnUs), en, "{micros} µs");
    }
    assert_eq!(format_duration(us(12_129_600), Lang::PtBr), "12,1 s");
}

// @id TEST-UNIT-render-join @fr FR-134 @fr FR-50 @type UNIT
#[test]
fn joined_records_of_one_projected_field_read_as_their_values() {
    let mut o = outcome();
    o.columns = vec!["DOC.no".into(), "c".into()];
    o.rows = vec![
        json!({"DOC.no": 1, "c": [{"DOC.name": "Ana"}, {"DOC.name": "Bruno"}]})
            .as_object()
            .unwrap()
            .clone(),
        json!({"DOC.no": 2, "c": [{"id": "x", "doc": {"a": 1}}]})
            .as_object()
            .unwrap()
            .clone(),
    ];
    let txt = response_text(&o, Lang::EnUs);
    assert!(txt.contains("Ana, Bruno"), "{txt}");
    assert!(!txt.contains("DOC.name"), "{txt}");
    assert!(
        txt.contains("\"doc\""),
        "a record with several fields stays JSON: {txt}"
    );
}
