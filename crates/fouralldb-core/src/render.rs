// SPDX-License-Identifier: AGPL-3.0-only
//! Output layer (FR-49..FR-52, FR-59..FR-63): the same [`Outcome`] as JSON or text, in a language.

use crate::engine::{DbError, Outcome, Status};
use crate::fql::Verbosity;
use crate::i18n::{Lang, format_duration, format_number, t, tr};
use serde_json::{Map, Value, json};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn args(v: &[(String, String)]) -> Vec<(&str, String)> {
    v.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

/// Message key of an error code: numbered codes (`4QL-SYNTAX-001`) share the base message.
fn base_code(code: &str) -> &str {
    match code.rsplit_once('-') {
        Some((base, n)) if n.len() == 3 && n.chars().all(|c| c.is_ascii_digit()) => base,
        _ => code,
    }
}

fn warnings(o: &Outcome, lang: Lang) -> Vec<Value> {
    o.warnings.iter().map(|w| json!({"code": w.code, "message": t(lang, &format!("err.{}", base_code(&w.code)), &args(&w.args))})).collect()
}

/// The one-line summary in `lang`, if the outcome has one.
pub fn summary(o: &Outcome, lang: Lang) -> Option<String> {
    let m = o.summary.as_ref()?;
    let a = args(&m.args);
    let mut s = t(lang, &m.key, &a);
    if let (Some(n), Some(sc)) = (
        a.iter().find(|(k, _)| *k == "best_name"),
        a.iter().find(|(k, _)| *k == "best_score"),
    ) {
        s.push(' ');
        s.push_str(&t(
            lang,
            "summary.best_match",
            // FR-62: the score in a sentence follows the language like any number in text.
            &[
                ("name", n.1.clone()),
                (
                    "score",
                    sc.1.parse::<f64>()
                        .map_or_else(|_| sc.1.clone(), |x| format_number(x, 2, lang)),
                ),
            ],
        ));
    }
    Some(s)
}

/// JSON response (the protocol DONE payload plus rows).
pub fn response_json(o: &Outcome, lang: Lang) -> Value {
    let mut m = Map::new();
    m.insert(
        "status".into(),
        json!(match o.status {
            Status::Ok => "ok",
            Status::Cancelled => "cancelled",
        }),
    );
    m.insert("counts".into(), json!(o.counts));
    m.insert(
        "elapsed_ms".into(),
        json!((o.elapsed.as_secs_f64() * 1e6).round() / 1e3),
    );
    m.insert("warnings".into(), Value::Array(warnings(o, lang)));
    if o.verbosity >= Verbosity::Brief
        && let Some(s) = summary(o, lang)
    {
        m.insert("summary".into(), json!(s));
    }
    m.insert("ids".into(), json!(o.ids));
    m.insert("columns".into(), json!(o.columns));
    m.insert(
        "rows".into(),
        Value::Array(o.rows.iter().cloned().map(Value::Object).collect()),
    );
    if let Some(p) = &o.plan {
        m.insert("plan".into(), p.clone());
    }
    if !o.extra.is_empty() {
        m.insert("extra".into(), Value::Object(o.extra.clone()));
    }
    let mut v = Value::Object(m);
    localize_rows(&mut v, lang);
    v
}

/// HELP rows carry catalog keys in `description`; render them in the language.
fn localize_rows(v: &mut Value, lang: Lang) {
    if let Some(rows) = v.get_mut("rows").and_then(Value::as_array_mut) {
        for r in rows {
            if let Some(Value::String(d)) = r.get_mut("description")
                && d.starts_with("help.")
            {
                *d = t(lang, d, &[]);
            }
        }
    }
}

/// JSON error object (FR-52) for statement text `stmt`.
pub fn error_json(e: &DbError, stmt: &str, lang: Lang) -> Value {
    let a = args(&e.args);
    let code = base_code(&e.code);
    let message = t(lang, &format!("err.{code}"), &a);
    let hint = tr(lang, &format!("hint.{code}"), &a);
    let (line, column, fragment) = match e.span {
        Some((off, len)) if off <= stmt.len() => {
            let (l, c) = crate::fql::line_col(stmt, off);
            let end = (off + len).min(stmt.len());
            (
                json!(l),
                json!(c),
                json!(stmt.get(off..end).unwrap_or_default()),
            )
        }
        _ => (Value::Null, Value::Null, Value::Null),
    };
    json!({
        "status": "error",
        "code": e.code,
        "message": message,
        "line": line,
        "column": column,
        "fragment": fragment,
        "hint": if hint.text == format!("hint.{code}") { Value::Null } else { json!(hint.text) },
    })
}

fn cell(v: &Value, lang: Lang) -> String {
    match v {
        Value::Null => NULL_MARK.to_owned(),
        Value::String(s) => s.clone(),
        // Four digits or fewer are not grouped (ISO 31-0): a year reads as 1984, not 1.984.
        Value::Number(n) if n.as_i64().is_some_and(|i| i.unsigned_abs() < 10_000) => n.to_string(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n
            .as_f64()
            .map(|f| format_number(f, 0, lang))
            .unwrap_or_default(),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            let text = n.to_string();
            let decimals = text.split_once('.').map_or(0, |(_, d)| d.len().min(6));
            format_number(f, decimals, lang)
        }
        Value::Bool(b) => b.to_string(),
        // `labels`, `tags`: a short list reads better than raw JSON in a table cell.
        Value::Array(a)
            if !a.is_empty()
                && a.iter()
                    .all(|x| x.is_string() || x.is_number() || x.is_boolean()) =>
        {
            a.iter()
                .map(|x| cell(x, lang))
                .collect::<Vec<_>>()
                .join(", ")
        }
        // Joined records of one projected field (FR-134): `RETURN c.DOC.name` reads as names.
        Value::Array(a)
            if !a.is_empty()
                && a.iter()
                    .all(|x| x.as_object().is_some_and(|m| m.len() == 1)) =>
        {
            a.iter()
                .filter_map(|x| x.as_object()?.values().next())
                .map(|x| cell(x, lang))
                .collect::<Vec<_>>()
                .join(", ")
        }
        other => other.to_string(),
    }
}

/// Widest a text cell may get before it is cut when the terminal width is unknown.
const CELL_MAX: usize = 60;

/// Narrowest a column may shrink to when fitting the terminal width.
const COL_MIN: usize = 4;

/// Shown for a null value, so it differs from an empty string.
const NULL_MARK: &str = "\u{2205}";

/// Marks a line break inside a table cell, keeping every record on one row.
const NEWLINE_MARK: char = '\u{23ce}';

/// Display width in terminal columns (CJK and emoji take two).
fn dw(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

fn one_line(s: &str) -> String {
    s.replace("\r\n", &NEWLINE_MARK.to_string())
        .replace(['\n', '\r'], &NEWLINE_MARK.to_string())
}

/// Cuts `s` to `w` terminal columns, marking the cut with an ellipsis instead of cutting silently.
fn fit(s: &str, w: usize) -> String {
    if dw(s) <= w {
        return s.to_owned();
    }
    if w == 0 {
        return String::new();
    }
    let mut t = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw > w - 1 {
            break;
        }
        used += cw;
        t.push(c);
    }
    t.push('\u{2026}');
    t
}

/// Which side of its column a cell sticks to.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
}

/// One table cell padded to `w`, right-aligned when the column holds numbers (FR-62).
fn pad(s: &str, w: usize, align: Align) -> String {
    let gap = " ".repeat(w.saturating_sub(dw(s)));
    match align {
        Align::Right => format!(" {gap}{s} "),
        Align::Left => format!(" {s}{gap} "),
    }
}

/// True when `s` is a localized number (`1.234,5` in pt-BR, `1,234.5` in en-US).
fn is_number(s: &str, lang: Lang) -> bool {
    let (group, point) = match lang {
        Lang::EnUs => (',', '.'),
        Lang::PtBr => ('.', ','),
    };
    let cleaned = s.replace(group, "").replace(point, ".");
    !cleaned.is_empty() && cleaned.parse::<f64>().is_ok()
}

/// Characters a terminal can show; control characters would corrupt the caret line.
fn visible(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' => ' ',
            c if c.is_control() => '\u{00b7}',
            c => c,
        })
        .collect()
}

/// Text response for people: a table (or record blocks at `full`), warnings and the summary line.
pub fn response_text(o: &Outcome, lang: Lang) -> String {
    response_text_w(o, lang, None)
}

/// Like [`response_text`], fitting tables to `width` terminal columns when known.
pub fn response_text_w(o: &Outcome, lang: Lang, width: Option<usize>) -> String {
    let mut out = String::new();
    // True when rows were printed above, so the summary gets its own paragraph.
    let mut block = false;
    match o.verbosity {
        Verbosity::Quiet if !o.record_rows || o.columns == ["id"] => {
            let n = o.ids.len();
            out.push_str(&format!(
                "{n} {}: {}\n",
                t(lang, "label.records", &[]),
                o.ids.join(", ")
            ));
        }
        Verbosity::Full | Verbosity::Debug
            if o.record_rows
                || (o.columns.first().is_some_and(|c| c == "id") && o.columns.len() > 1) =>
        {
            block = true;
            for (n, r) in o.rows.iter().enumerate() {
                out.push_str(&format!(
                    "-[ {} {} ]-\n",
                    t(lang, "label.record", &[]),
                    n + 1
                ));
                for c in &o.columns {
                    let v = r.get(c).cloned().unwrap_or(Value::Null);
                    match v {
                        Value::Object(_) | Value::Array(_) => {
                            out.push_str(&format!("{c}:\n"));
                            for line in serde_json::to_string_pretty(&v).unwrap_or_default().lines()
                            {
                                out.push_str(&format!("  {line}\n"));
                            }
                        }
                        Value::String(s) if s.contains('\n') => {
                            out.push_str(&format!("{c}:\n"));
                            for line in s.lines() {
                                out.push_str(&format!("  {line}\n"));
                            }
                        }
                        other => out.push_str(&format!("{c}: {}\n", cell(&other, lang))),
                    }
                }
                out.push('\n');
            }
        }
        _ if !o.columns.is_empty() && !o.rows.is_empty() => {
            block = true;
            // A lone `*` column means "every field": render the row itself (JSON), never blanks.
            let star = o.columns.len() == 1 && o.columns[0] == "*";
            let mut v =
                json!({"rows": o.rows.iter().cloned().map(Value::Object).collect::<Vec<_>>()});
            localize_rows(&mut v, lang);
            let empty = Vec::new();
            let raw = v["rows"].as_array().unwrap_or(&empty);
            let headers: Vec<String> = if star {
                vec!["*".to_owned()]
            } else {
                o.columns.clone()
            };
            let mut cells: Vec<Vec<String>> = raw
                .iter()
                .map(|r| {
                    if star {
                        vec![cell(r, lang)]
                    } else {
                        headers
                            .iter()
                            .map(|c| cell(r.get(c).unwrap_or(&Value::Null), lang))
                            .collect()
                    }
                })
                .map(|r: Vec<String>| r.iter().map(|c| one_line(c)).collect())
                .collect();
            // FR-62: numbers read right-aligned, like every table a person already knows.
            let numeric: Vec<bool> = (0..headers.len())
                .map(|i| {
                    let mut any = false;
                    let all = cells.iter().all(|r| {
                        if r[i].is_empty() || r[i] == NULL_MARK {
                            true
                        } else {
                            any = true;
                            is_number(&r[i], lang)
                        }
                    });
                    any && all
                })
                .collect();
            let mut widths: Vec<usize> = (0..headers.len())
                .map(|i| {
                    cells
                        .iter()
                        .map(|r| dw(&r[i]))
                        .chain([dw(&headers[i])])
                        .max()
                        .unwrap_or(0)
                })
                .collect();
            match width {
                // Known terminal: shrink the widest column until the table fits.
                Some(tw) => loop {
                    let total = widths.iter().sum::<usize>() + 3 * widths.len() - 1;
                    let Some((i, &w)) = widths.iter().enumerate().max_by_key(|(_, w)| **w) else {
                        break;
                    };
                    if total <= tw || w <= COL_MIN {
                        break;
                    }
                    widths[i] = w - 1;
                },
                None => widths.iter_mut().for_each(|w| *w = (*w).min(CELL_MAX)),
            }
            for r in &mut cells {
                for (i, s) in r.iter_mut().enumerate() {
                    *s = fit(s, widths[i]);
                }
            }
            let line = |cells: &[String]| -> String {
                let parts: Vec<String> = cells
                    .iter()
                    .zip(&widths)
                    .enumerate()
                    .map(|(i, (s, w))| {
                        pad(
                            s,
                            *w,
                            if numeric[i] {
                                Align::Right
                            } else {
                                Align::Left
                            },
                        )
                    })
                    .collect();
                parts.join("|").trim_end().to_owned()
            };
            out.push_str(&line(&headers));
            out.push('\n');
            out.push_str(
                &widths
                    .iter()
                    .map(|w| "-".repeat(w + 2))
                    .collect::<Vec<_>>()
                    .join("+"),
            );
            out.push('\n');
            for r in &cells {
                out.push_str(&line(r));
                out.push('\n');
            }
        }
        _ => {}
    }
    for w in warnings(o, lang) {
        out.push_str(&format!(
            "{} {}: {}\n",
            t(lang, "label.warning", &[]),
            w["code"].as_str().unwrap_or_default(),
            w["message"].as_str().unwrap_or_default()
        ));
    }
    if let Some(p) = &o.plan
        && o.verbosity == Verbosity::Debug
    {
        out.push_str(&format!(
            "{}:\n{}\n",
            t(lang, "label.plan", &[]),
            serde_json::to_string_pretty(p).unwrap_or_default()
        ));
    }
    if block || !o.warnings.is_empty() {
        out.push('\n');
    }
    let time = format_duration(o.elapsed, lang);
    match (o.verbosity >= Verbosity::Brief)
        .then(|| summary(o, lang))
        .flatten()
    {
        Some(s) => out.push_str(&format!("{s}   ({time})\n")),
        None => out.push_str(&format!("({time})\n")),
    }
    out
}

/// Text error with position marker and hint.
pub fn error_text(e: &DbError, stmt: &str, lang: Lang) -> String {
    let j = error_json(e, stmt, lang);
    let mut out = format!("{} {}", t(lang, "label.error", &[]), e.code);
    if let (Some(l), Some(c)) = (j["line"].as_u64(), j["column"].as_u64()) {
        out.push_str(&format!(" {l}:{c}"));
        if let Some(text) = stmt.lines().nth(l as usize - 1) {
            let text = visible(text);
            let before: String = text.chars().take(c as usize - 1).collect();
            out.push_str(&format!("\n  {text}\n  {}^", " ".repeat(dw(&before))));
        }
    }
    out.push_str(&format!(
        "\n{}\n",
        j["message"].as_str().unwrap_or_default()
    ));
    if let Some(h) = j["hint"].as_str() {
        out.push_str(&format!("{}: {h}\n", t(lang, "label.hint", &[])));
    }
    out
}

#[cfg(test)]
mod tests;
