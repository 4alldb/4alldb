// SPDX-License-Identifier: AGPL-3.0-only
//! Secret guard (ADR-0042, FR-106): decides whether a document path or value may hold a credential,
//! so that it never reaches a generated graph, the derived layer, an insight or a log.

/// Why a value was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// S1: the path names a credential.
    Path,
    /// S2: a known credential format.
    Format,
    /// S3: a long random-looking word.
    Entropy,
    /// S4: a payment card number.
    Card,
    /// Past the read limit: refused unread (fail-closed).
    TooLong,
}

/// Bytes of a value read before it is refused unread.
pub const READ_LIMIT: usize = 4096;

/// Path words that name a credential on their own (folded: lower case, no accents).
const WORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "pass",
    "passphrase",
    "senha",
    "secret",
    "secrets",
    "segredo",
    "token",
    "apikey",
    "credential",
    "credentials",
    "credencial",
    "credenciais",
    "auth",
    "bearer",
    "session",
    "cookie",
    "otp",
    "pin",
    "cvv",
    "cvc",
    "salt",
    "privatekey",
    "accesskey",
    "secretkey",
    "jwt",
];
/// Adjacent path words that name a credential together.
const PAIRS: &[(&str, &str)] = &[
    ("api", "key"),
    ("access", "key"),
    ("private", "key"),
    ("secret", "key"),
    ("signing", "key"),
    ("encryption", "key"),
    ("master", "key"),
    ("chave", "privada"),
    ("chave", "secreta"),
    ("chave", "api"),
    ("chave", "acesso"),
];

/// Calls `f` with each word of a path: split at `.`, `_`, `-`, brackets, spaces and camelCase
/// humps; ASCII words lower-cased without allocating, others folded (accents removed).
fn path_words(path: &str, mut f: impl FnMut(&str) -> bool) -> bool {
    let mut buf = [0u8; 32];
    let mut emit = |w: &str| {
        if w.is_ascii() && w.len() <= buf.len() {
            let b = &mut buf[..w.len()];
            b.copy_from_slice(w.as_bytes());
            b.make_ascii_lowercase();
            f(std::str::from_utf8(b).unwrap_or_default())
        } else {
            f(&crate::embed::fold(w))
        }
    };
    for raw in path.split(|c: char| !c.is_alphanumeric()) {
        let (mut start, mut prev_lower) = (0, false);
        for (i, c) in raw.char_indices() {
            if c.is_uppercase() && prev_lower {
                if emit(&raw[start..i]) {
                    return true;
                }
                start = i;
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        }
        if start < raw.len() && emit(&raw[start..]) {
            return true;
        }
    }
    false
}

/// S1: whether a document path (`a.b.c`, `camelCase`, `snake_case`) names a credential.
pub fn path_is_secret(path: &str) -> bool {
    let mut prev = String::new();
    path_words(path, |w| {
        if WORDS.contains(&w) || PAIRS.contains(&(prev.as_str(), w)) {
            return true;
        }
        prev.clear();
        prev.push_str(w);
        false
    })
}

/// S2–S4 on one string value, or [`Signal::TooLong`] past [`READ_LIMIT`].
pub fn value_signal(value: &str) -> Option<Signal> {
    if value.len() > READ_LIMIT {
        return Some(Signal::TooLong);
    }
    if has_format(value) {
        return Some(Signal::Format);
    }
    if has_card(value) {
        return Some(Signal::Card);
    }
    has_random_run(value).then_some(Signal::Entropy)
}

fn run_len(s: &str, extra: &[u8]) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || extra.contains(b))
        .count()
}

/// One word (split at spaces and quotes) in a known credential format.
fn word_format(w: &str) -> bool {
    // Every format below starts with one of these bytes; most words stop here.
    if !matches!(
        w.as_bytes().first(),
        Some(b'e' | b'A' | b'g' | b'x' | b's' | b'r' | b'4' | b'$')
    ) {
        return false;
    }
    let w = w.trim_end_matches(['.', ',', ':', ';', '!', '?']);
    let after = |p: &str| w.strip_prefix(p);
    let prefixed = |ps: &[&str], n: usize, extra: &[u8]| {
        ps.iter()
            .any(|p| after(p).is_some_and(|r| run_len(r, extra) >= n))
    };
    let jwt = w.starts_with("eyJ") && {
        let mut parts = 0;
        w.split('.').all(|p| {
            parts += 1;
            p.len() >= 4 && run_len(p, b"-_") == p.len()
        }) && parts == 3
    };
    let aws = ["AKIA", "ASIA"].iter().any(|p| {
        after(p).is_some_and(|r| {
            r.bytes()
                .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                .count()
                >= 16
        })
    });
    jwt || aws
        || prefixed(&["ghp_", "gho_", "ghs_", "ghu_", "ghr_"], 30, b"")
        || prefixed(&["github_pat_"], 22, b"_")
        || prefixed(&["xoxa-", "xoxb-", "xoxp-", "xoxr-", "xoxs-"], 10, b"-")
        || prefixed(&["sk_live_", "rk_live_", "sk_test_", "rk_test_"], 16, b"")
        || prefixed(&["AIza"], 35, b"-_")
        || prefixed(&["glpat-"], 20, b"-_")
        || after("4adb_").is_some_and(|r| r.len() >= 10 && r.contains('_'))
        || ["$argon2i$", "$argon2d$", "$argon2id$"]
            .iter()
            .any(|p| w.starts_with(p))
        || ["$2a$", "$2b$", "$2y$"]
            .iter()
            .any(|p| w.starts_with(p) && w.len() >= 59)
}

/// S2: a known credential format anywhere in the value.
fn has_format(v: &str) -> bool {
    let b = v.as_bytes();
    if v.contains("-----BEGIN ") && v.contains("PRIVATE KEY-----") {
        return true;
    }
    if let Some(i) = b
        .windows(7)
        .position(|w| w.eq_ignore_ascii_case(b"bearer "))
        && run_len(&v[i + 7..], b"-_.~+/=") >= 16
    {
        return true;
    }
    // `name=value` (connection strings, query strings) whose name is a credential.
    for (i, _) in v.match_indices('=') {
        // Past the whole separator: it may take more than one byte (`—`, `“`, an emoji).
        let start = v[..i]
            .char_indices()
            .rfind(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '-' || c == ' '))
            .map_or(0, |(s, c)| s + c.len_utf8());
        let given = b
            .get(i + 1)
            .is_some_and(|c| !c.is_ascii_whitespace() && *c != b';' && *c != b'&');
        if given && path_is_secret(v[start..i].trim()) {
            return true;
        }
    }
    // `scheme://user:password@host`
    for (i, _) in v.match_indices("://") {
        let rest = &v[i + 3..];
        let auth = &rest[..rest.find(['/', '?', '#', ' ']).unwrap_or(rest.len())];
        if let Some((userinfo, _)) = auth.rsplit_once('@')
            && userinfo
                .split_once(':')
                .is_some_and(|(_, pw)| !pw.is_empty())
        {
            return true;
        }
    }
    v.split(|c: char| c.is_whitespace() || "\"'(),;<>[]{}".contains(c))
        .any(word_format)
}

/// S4: a card number. Words of digits and dashes, joined by single spaces, 13 to 19 digits in
/// all, that pass the Luhn check; digits glued to letters (IDs, hashes) never count.
fn has_card(v: &str) -> bool {
    let mut d = [0u8; 19];
    let mut n = 0usize;
    let flush = |d: &[u8; 19], n: usize| {
        (13..=19).contains(&n)
            && d[..n]
                .iter()
                .rev()
                .enumerate()
                .map(|(i, &x)| {
                    let x = u32::from(x);
                    if i % 2 == 1 {
                        if x > 4 { x * 2 - 9 } else { x * 2 }
                    } else {
                        x
                    }
                })
                .sum::<u32>()
                % 10
                == 0
    };
    for word in v.split(' ') {
        let w = word
            .trim_start_matches('(')
            .trim_end_matches(['.', ',', ';', ':', ')', '!', '?']);
        let digits_only = !w.is_empty() && w.bytes().all(|c| c.is_ascii_digit() || c == b'-');
        if !digits_only {
            if flush(&d, n) {
                return true;
            }
            n = 0;
            continue;
        }
        for c in w.bytes().filter(u8::is_ascii_digit) {
            if n < d.len() {
                d[n] = c - b'0';
            }
            n += 1;
        }
        if w.len() != word.len() {
            // Punctuation ends the number.
            if flush(&d, n) {
                return true;
            }
            n = 0;
        }
    }
    flush(&d, n)
}

/// S3: an alphanumeric run that looks random: lower, upper and digits that change class often
/// (camelCase identifiers rarely do) with high entropy, or a long hexadecimal string.
fn has_random_run(v: &str) -> bool {
    v.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| {
        let len = run.len();
        if len < 20 {
            return false;
        }
        let class = |b: u8| u8::from(b.is_ascii_uppercase()) + 2 * u8::from(b.is_ascii_digit());
        let (mut seen, mut changes, mut hex, mut prev) = (0u8, 0usize, true, None);
        let mut count = [0u16; 128];
        for b in run.bytes() {
            let k = class(b);
            seen |= 1 << k;
            changes += usize::from(prev.is_some_and(|p| p != k));
            prev = Some(k);
            hex &= b.is_ascii_hexdigit();
            count[usize::from(b & 0x7f)] += 1;
        }
        let entropy: f64 = count
            .iter()
            .filter(|&&c| c > 0)
            .map(|&c| {
                let p = f64::from(c) / len as f64;
                -p * p.log2()
            })
            .sum();
        let letters_and_digits = seen & 0b100 != 0 && seen & 0b011 != 0;
        if hex && len >= 32 && letters_and_digits {
            return entropy >= 3.0;
        }
        seen == 0b111 && changes * 10 >= len * 4 && entropy >= 3.5
    })
}

/// Every signal for one path and value.
pub fn check(path: &str, value: &str) -> Option<Signal> {
    if path_is_secret(path) {
        return Some(Signal::Path);
    }
    value_signal(value)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // Synthetic credentials, assembled at run time so no scanner mistakes this file for a leak.
    fn fake(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    // @id TEST-UNIT-sec-001 @fr FR-106 @type UNIT
    #[test]
    fn paths_naming_a_credential_are_secret_in_any_case_style_and_language() {
        for p in [
            "password",
            "user.Password",
            "senha",
            "dados.senhaAtual",
            "api_key",
            "apiKey",
            "AWS_SECRET_ACCESS_KEY",
            "auth.token",
            "clientSecret",
            "chave_privada",
            "private-key",
            "cvv",
            "session_id",
            "credenciais.pin",
        ] {
            assert!(path_is_secret(p), "{p}");
        }
        for p in [
            "author",
            "title",
            "tokens_count",
            "passage",
            "keywords",
            "senhorio",
            "pinned",
            "authority.name",
            "compass",
        ] {
            assert!(!path_is_secret(p), "{p}");
        }
    }

    // @id TEST-UNIT-sec-002 @fr FR-106 @type UNIT
    #[test]
    fn known_credential_formats_are_caught_alone_or_inside_a_sentence() {
        let jwt = fake(
            "eyJ",
            "hbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        );
        let pem = format!(
            "-----BEGIN {}PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----",
            "RSA "
        );
        let aws = fake("AKIA", "IOSFODNN7EXAMPLE");
        let gh = fake("ghp_", "16C7e42F292c6912E7710c838347Ae178B4a");
        let pat = fake("github_", "pat_11ABCDEFG0123456789_abcdefghijklmnop");
        let slack = fake("xoxb", "-123456789012-abcdefghijklmnop");
        let stripe = fake("sk_", "live_4eC39HqLyjWDarjtT1zdp7dc");
        let google = fake("AIza", "SyDdI0hCZtE6vySjMm-WEfRq3CPzqKqqsHI");
        let gitlab = fake("glpat", "-abcdefghij0123456789");
        let bearer = fake("Authorization: Bearer ", "abcdefghijklmnop12345");
        let url = "postgres://app:s3cr3tpw@db.example.org:5432/app".to_owned();
        let conn = "Server=db;Database=app;User Id=app;Password=hunter2;".to_owned();
        let own = fake("4adb_", "018f0000-0000-7000-8000-000000000001_q8Zr");
        let argon = fake("$argon2id", "$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA");
        let bcrypt = fake(
            "$2b$",
            "12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW",
        );
        for v in [
            jwt, pem, aws, gh, pat, slack, stripe, google, gitlab, bearer, url, conn, own, argon,
            bcrypt,
        ] {
            assert_eq!(value_signal(&v), Some(Signal::Format), "{v}");
            let sentence = format!("chave do deploy: {v} (não divulgar)");
            assert!(value_signal(&sentence).is_some(), "{sentence}");
        }
    }

    // @id TEST-UNIT-sec-003 @fr FR-106 @type UNIT
    #[test]
    fn long_random_words_are_caught_but_ordinary_text_ids_and_urls_are_not() {
        for v in [
            "Zq8f3LmN0pXc7Rt2VbY9kWd4",
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "q7/Xk+2mP9vR4tZ1wL8sN3bY6cH0jF5d",
        ] {
            assert_eq!(value_signal(v), Some(Signal::Entropy), "{v}");
        }
        for v in [
            "Duna, de Frank Herbert, publicado em 1965 pela Chilton Books.",
            "018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a6b",
            "https://example.org/livros/duna-frank-herbert?edicao=2&pagina=10",
            "/home/usuario/Documentos/relatorio_final_2026.pdf",
            "internationalization",
            "Desenvolvimento-Sustentável-2030",
            "",
        ] {
            assert_eq!(value_signal(v), None, "{v}");
        }
    }

    // @id TEST-UNIT-sec-004 @fr FR-106 @type UNIT
    #[test]
    fn card_numbers_that_pass_luhn_are_caught_with_or_without_separators() {
        for v in [
            "4111111111111111",
            "4111 1111 1111 1111",
            "cartão 5500-0000-0000-0004 ok",
        ] {
            assert_eq!(value_signal(v), Some(Signal::Card), "{v}");
        }
        for v in [
            "4111111111111112",
            "ISBN 9780441013593",
            "tel 62 3333 4444",
            "1965",
        ] {
            assert_eq!(value_signal(v), None, "{v}");
        }
    }

    // @id TEST-UNIT-sec-005 @fr FR-106 @type UNIT
    #[test]
    fn a_value_past_the_read_limit_is_refused_unread() {
        let long = "a ".repeat(READ_LIMIT);
        assert_eq!(value_signal(&long), Some(Signal::TooLong));
        assert_eq!(value_signal(&"a ".repeat(READ_LIMIT / 2 - 1)), None);
    }

    // @id TEST-UNIT-sec-006 @fr FR-106 @type UNIT
    #[test]
    fn check_reports_the_path_before_reading_the_value() {
        assert_eq!(check("senha", "duna"), Some(Signal::Path));
        assert_eq!(
            check("nota", &fake("AKIA", "IOSFODNN7EXAMPLE")),
            Some(Signal::Format)
        );
        assert_eq!(check("titulo", "Duna"), None);
    }

    // @id TEST-UNIT-sec-utf8 @fr FR-106 @type UNIT
    #[test]
    fn a_multibyte_separator_before_an_equals_sign_never_splits_a_character() {
        // Panicked with "byte index is not a char boundary" before 0.6.1.
        for v in [
            "bārā' — create=x",
            "x\u{10a38}y=1",
            "“senha”=abc123",
            "a—b=c",
        ] {
            let _ = has_format(v);
        }
        assert!(
            has_format("nota — senha=abc123"),
            "the name after the dash is still checked"
        );
    }
}
