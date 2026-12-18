// SPDX-License-Identifier: AGPL-3.0-only
//! Message catalogs (FR-59..FR-65): one TOML file per language, compiled into the executable.

use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Supported message languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lang {
    /// American English (fallback).
    EnUs,
    /// Brazilian Portuguese.
    PtBr,
}

impl Lang {
    /// All supported languages.
    pub const ALL: [Lang; 2] = [Lang::EnUs, Lang::PtBr];

    /// Parses a tag case-insensitively; accepts `pt-BR`, `pt_br`, `pt_BR.UTF-8` (LANG form).
    pub fn parse(tag: &str) -> Option<Lang> {
        let base = tag
            .split('.')
            .next()
            .unwrap_or_default()
            .replace('_', "-")
            .to_ascii_lowercase();
        match base.as_str() {
            "en-us" | "en" => Some(Lang::EnUs),
            "pt-br" | "pt" => Some(Lang::PtBr),
            _ => None,
        }
    }

    /// Canonical BCP 47 tag.
    pub fn tag(self) -> &'static str {
        match self {
            Lang::EnUs => "en-US",
            Lang::PtBr => "pt-BR",
        }
    }
}

/// Picks the message language (FR-60): statement/session, then HELLO, then config, then en-US.
/// Returns the language and whether an unsupported tag was skipped (`I18N-FALLBACK` warning).
pub fn resolve(
    statement_or_session: Option<&str>,
    hello: Option<&str>,
    config: Option<&str>,
) -> (Lang, bool) {
    let mut skipped = false;
    for tag in [statement_or_session, hello, config].into_iter().flatten() {
        match Lang::parse(tag) {
            Some(l) => return (l, skipped),
            None => skipped = true,
        }
    }
    (Lang::EnUs, skipped)
}

/// A translated message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// Rendered text.
    pub text: String,
    /// True when the key was missing in the requested language and en-US was used (FR-63).
    pub fallback: bool,
}

/// Renders message `key` in `lang` with `{name}` arguments; plural messages pick `one`/`other`
/// from the `count` argument. A key missing everywhere renders as the key itself (never an error).
pub fn tr(lang: Lang, key: &str, args: &[(&str, String)]) -> Text {
    render(catalog(lang), catalog(Lang::EnUs), key, args)
}

fn render(primary: &Catalog, fallback: &Catalog, key: &str, args: &[(&str, String)]) -> Text {
    let (msg, fell_back) = match primary.get(key) {
        Some(m) => (Some(m), false),
        None => (fallback.get(key), true),
    };
    let template = match msg {
        Some(toml::Value::String(s)) => s.clone(),
        Some(toml::Value::Table(t)) => {
            let count = args
                .iter()
                .find(|(k, _)| *k == "count")
                .and_then(|(_, v)| v.parse::<f64>().ok());
            let form = match count {
                Some(c) if c == 0.0 && t.contains_key("zero") => "zero",
                Some(1.0) => "one",
                _ => "other",
            };
            t.get(form)
                .or_else(|| t.get("other"))
                .and_then(toml::Value::as_str)
                .unwrap_or(key)
                .to_owned()
        }
        _ => key.to_owned(),
    };
    let mut text = template;
    for (k, v) in args {
        text = text.replace(&format!("{{{k}}}"), v);
    }
    Text {
        text,
        fallback: fell_back,
    }
}

/// Shorthand for [`tr`] returning only the text.
pub fn t(lang: Lang, key: &str, args: &[(&str, String)]) -> String {
    tr(lang, key, args).text
}

/// Formats a number for text output: en-US `1,234.5`, pt-BR `1.234,5` (FR-62).
pub fn format_number(x: f64, decimals: usize, lang: Lang) -> String {
    let (group, point) = match lang {
        Lang::EnUs => (',', '.'),
        Lang::PtBr => ('.', ','),
    };
    let s = format!("{:.*}", decimals, x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            grouped.push(group);
        }
        grouped.push(c);
    }
    let sign = if x < 0.0 && s.chars().any(|c| c.is_ascii_digit() && c != '0') {
        "-"
    } else {
        ""
    };
    if frac.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}{point}{frac}")
    }
}

/// A duration in the unit that fits it (µs, ms, s, min, h, d). The symbols are the same in every
/// language; only the decimal mark changes.
pub fn format_duration(d: std::time::Duration, lang: Lang) -> String {
    let us = d.as_secs_f64() * 1e6;
    if us < 999.5 {
        return format!("{us:.0} µs");
    }
    // Each limit sits half a decimal below the next unit, so rounding never prints "1,000.0 ms".
    let (value, unit) = [
        (us / 1e3, "ms", 999.95),
        (us / 1e6, "s", 59.95),
        (us / 6e7, "min", 59.95),
        (us / 3.6e9, "h", 23.95),
    ]
    .into_iter()
    .find(|(v, _, limit)| v < limit)
    .map_or((us / 8.64e10, "d"), |(v, unit, _)| (v, unit));
    format!("{} {unit}", format_number(value, 1, lang))
}

/// All keys of a language catalog (tests and tooling).
pub fn keys(lang: Lang) -> Vec<String> {
    catalog(lang).keys().cloned().collect()
}

type Catalog = BTreeMap<String, toml::Value>;

fn catalog(lang: Lang) -> &'static Catalog {
    static EN: OnceLock<Catalog> = OnceLock::new();
    static PT: OnceLock<Catalog> = OnceLock::new();
    let (cell, src) = match lang {
        Lang::EnUs => (&EN, include_str!("../i18n/en-US.toml")),
        Lang::PtBr => (&PT, include_str!("../i18n/pt-BR.toml")),
    };
    // A malformed catalog degrades to an empty one: messages then fall back to keys (FR-63).
    cell.get_or_init(|| toml::from_str(src).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            match rest[i..].find('}') {
                Some(j) => {
                    out.insert(rest[i + 1..i + j].to_owned());
                    rest = &rest[i + j + 1..];
                }
                None => break,
            }
        }
        out
    }

    // @id TEST-UNIT-i18n-070 @fr FR-65 @type UNIT
    #[test]
    fn catalogs_have_the_same_keys_and_placeholders() {
        let en: BTreeSet<String> = keys(Lang::EnUs).into_iter().collect();
        let pt: BTreeSet<String> = keys(Lang::PtBr).into_iter().collect();
        assert!(en.len() > 20);
        let only_en: Vec<_> = en.difference(&pt).collect();
        let only_pt: Vec<_> = pt.difference(&en).collect();
        assert!(
            only_en.is_empty() && only_pt.is_empty(),
            "only en-US: {only_en:?}; only pt-BR: {only_pt:?}"
        );
        for k in &en {
            let a = t(Lang::EnUs, k, &[("count", "2".into())]);
            let b = t(Lang::PtBr, k, &[("count", "2".into())]);
            assert_eq!(
                placeholders(&a),
                placeholders(&b),
                "placeholders differ for {k}"
            );
        }
    }

    // @id TEST-UNIT-i18n-072 @fr FR-63 @type UNIT
    #[test]
    fn storage_codebase_and_cli_keys_are_root_entries_in_both_languages() {
        let required = [
            "err.SRV-STORAGE-LOCKED",
            "hint.SRV-STORAGE-LOCKED",
            "err.SRV-STORAGE-MANIFEST",
            "hint.SRV-STORAGE-MANIFEST",
            "err.SRV-STORAGE-LAYOUT",
            "hint.SRV-STORAGE-LAYOUT",
            "err.SRV-STORAGE-CONVERT",
            "hint.SRV-STORAGE-CONVERT",
            "storage.degraded",
            "storage.remote",
            "log.storage_converted",
            "srv.storage_usage",
            "cli.storage_warning",
            "cli.codebase_usage",
            "cli.codebase_done",
            "cli.version_flag",
        ];
        for lang in Lang::ALL {
            let ks: BTreeSet<String> = keys(lang).into_iter().collect();
            for key in required {
                assert!(ks.contains(key), "{lang:?} missing root key {key}");
            }
            let warning = t(
                lang,
                "cli.storage_warning",
                &[
                    ("tolerance", "degraded".into()),
                    ("write_ms", "55.00".into()),
                    ("read_ms", "1.00".into()),
                ],
            );
            assert_ne!(warning, "cli.storage_warning");
            assert!(warning.contains("degraded"), "{warning}");
        }
    }

    // @id TEST-UNIT-i18n-071 @fr FR-60 @type UNIT
    #[test]
    fn language_precedence_and_case_insensitive_tags() {
        assert_eq!(
            resolve(Some("pt-BR"), Some("en-US"), Some("en-US")),
            (Lang::PtBr, false)
        );
        assert_eq!(
            resolve(None, Some("PT-br"), Some("en-US")),
            (Lang::PtBr, false)
        );
        assert_eq!(
            resolve(None, None, Some("pt_BR.UTF-8")),
            (Lang::PtBr, false)
        );
        assert_eq!(resolve(None, None, None), (Lang::EnUs, false));
        assert_eq!(
            resolve(Some("fr-FR"), Some("pt-BR"), None),
            (Lang::PtBr, true),
            "unsupported tag is skipped with a warning"
        );
        assert_eq!(resolve(Some("xx"), None, None), (Lang::EnUs, true));
        for s in ["en-us", "EN-US", "en_US.UTF-8", "en"] {
            assert_eq!(Lang::parse(s), Some(Lang::EnUs), "{s}");
        }
        for s in ["pt-br", "pt_BR", "pt"] {
            assert_eq!(Lang::parse(s), Some(Lang::PtBr), "{s}");
        }
        assert_eq!(Lang::parse("pt-PT"), None);
    }

    // @id TEST-UNIT-i18n-072 @fr FR-63 @type UNIT
    #[test]
    fn missing_messages_fall_back_to_english_or_to_the_key() {
        let en: Catalog =
            toml::from_str("\"test.only_en\" = \"Only in English.\"").unwrap_or_default();
        let pt = Catalog::new();
        let only_en = render(&pt, &en, "test.only_en", &[]);
        assert_eq!(
            only_en,
            Text {
                text: "Only in English.".into(),
                fallback: true
            }
        );
        let missing = tr(Lang::PtBr, "no.such.key", &[]);
        assert_eq!(missing.text, "no.such.key");
        assert!(missing.fallback);
        assert!(
            !tr(
                Lang::PtBr,
                "summary.found",
                &[("count", "1".into()), ("collection", "b".into())]
            )
            .fallback
        );
    }

    // @id TEST-UNIT-i18n-073 @fr FR-62 @type UNIT
    #[test]
    fn text_numbers_follow_the_language() {
        assert_eq!(format_number(1234.5, 1, Lang::EnUs), "1,234.5");
        assert_eq!(format_number(1234.5, 1, Lang::PtBr), "1.234,5");
        assert_eq!(format_number(1_234_567.0, 0, Lang::EnUs), "1,234,567");
        assert_eq!(format_number(-0.82, 2, Lang::PtBr), "-0,82");
        assert_eq!(format_number(999.0, 0, Lang::PtBr), "999");
    }

    // @id TEST-UNIT-i18n-074 @fr FR-59 @type UNIT
    #[test]
    fn plurals_and_arguments_render_in_both_languages() {
        let f = |l, n: u32| {
            t(
                l,
                "summary.found",
                &[("count", n.to_string()), ("collection", "books".into())],
            )
        };
        assert_eq!(f(Lang::EnUs, 1), "Found 1 record in books.");
        assert_eq!(f(Lang::EnUs, 3), "Found 3 records in books.");
        assert_eq!(f(Lang::PtBr, 0), "Nenhum registro encontrado em books.");
        assert_eq!(f(Lang::PtBr, 1), "1 registro encontrado em books.");
        assert_eq!(f(Lang::PtBr, 3), "3 registros encontrados em books.");
    }

    // @id TEST-UNIT-i18n-076 @fr FR-48 @fr FR-59 @type UNIT
    #[test]
    fn every_help_topic_and_error_code_has_a_message() {
        let en: BTreeSet<String> = keys(Lang::EnUs).into_iter().collect();
        for (topic, _, _) in crate::engine::HELP_TOPICS {
            let k = crate::engine::help_key(topic);
            assert!(en.contains(&k), "missing {k}");
        }
        let src = [
            include_str!("engine/records.rs"),
            include_str!("engine/admin.rs"),
            include_str!("engine/mod.rs"),
            include_str!("fql/parser.rs"),
            include_str!("cypher/mod.rs"),
        ]
        .concat();
        let mut codes = BTreeSet::new();
        for part in src.split('"').skip(1).step_by(2) {
            let is_code = [
                "4QL-", "AUTH-", "BIN-", "REC-", "SRV-", "PROTO-", "ADM-", "I18N-", "GRAPH-",
            ]
            .iter()
            .any(|p| part.starts_with(p))
                && part
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
                && !part.ends_with('-');
            if is_code {
                let base = match part.rsplit_once('-') {
                    Some((b, n)) if n.len() == 3 && n.chars().all(|c| c.is_ascii_digit()) => b,
                    _ => part,
                };
                codes.insert(base.to_owned());
            }
        }
        assert!(codes.len() > 30, "{codes:?}");
        for c in codes {
            assert!(en.contains(&format!("err.{c}")), "missing err.{c}");
        }
    }

    // @id TEST-UNIT-i18n-075 @fr FR-61 @type UNIT
    #[test]
    fn error_messages_never_translate_codes_or_keywords() {
        let en = t(Lang::EnUs, "hint.4QL-UNSAFE-DELETE", &[]);
        let pt = t(Lang::PtBr, "hint.4QL-UNSAFE-DELETE", &[]);
        assert!(en.contains("DELETE FROM") && en.contains("ALL"));
        assert!(
            pt.contains("DELETE FROM") && pt.contains("ALL"),
            "keywords stay in English: {pt}"
        );
        assert_ne!(en, pt);
    }
}
