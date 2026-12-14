// SPDX-License-Identifier: AGPL-3.0-only
//! Tokenizer for the Cypher subset.

use super::{CypherError, codes};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Str(String),
    Int(i64),
    Float(f64),
    Param(String),
    Sym(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub at: usize,
    pub len: usize,
}

const SYMS: [&str; 26] = [
    "<-", "->", "<>", "<=", ">=", "+=", "..", "(", ")", "[", "]", "{", "}", ":", ",", ".", "-",
    "<", ">", "=", "+", "*", "/", "%", "|", ";",
];

pub(crate) fn lex(src: &str) -> Result<Vec<Token>, CypherError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if src[i..].starts_with("//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        if c == b'\'' || c == b'"' {
            let q = c;
            i += 1;
            let mut s = String::new();
            loop {
                let Some(ch) = src[i..].chars().next() else {
                    return Err(CypherError::new(
                        codes::SYNTAX,
                        "unterminated string",
                        start,
                        b.len() - start,
                    ));
                };
                i += ch.len_utf8();
                if ch as u32 == q as u32 {
                    break;
                }
                if ch == '\\' {
                    let Some(e) = src[i..].chars().next() else {
                        return Err(CypherError::new(
                            codes::SYNTAX,
                            "unterminated string",
                            start,
                            b.len() - start,
                        ));
                    };
                    i += e.len_utf8();
                    s.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                } else {
                    s.push(ch);
                }
            }
            out.push(Token {
                tok: Tok::Str(s),
                at: start,
                len: i - start,
            });
            continue;
        }
        if c == b'`' {
            let end = src[i + 1..].find('`').ok_or_else(|| {
                CypherError::new(codes::SYNTAX, "unterminated identifier", start, 1)
            })?;
            out.push(Token {
                tok: Tok::Ident(src[i + 1..i + 1 + end].to_owned()),
                at: start,
                len: end + 2,
            });
            i += end + 2;
            continue;
        }
        if c == b'$' {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i == start + 1 {
                return Err(CypherError::new(
                    codes::SYNTAX,
                    "parameter name expected",
                    start,
                    1,
                ));
            }
            out.push(Token {
                tok: Tok::Param(src[start + 1..i].to_owned()),
                at: start,
                len: i - start,
            });
            continue;
        }
        if c.is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let is_float = i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit();
            if is_float {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let text = &src[start..i];
            let tok =
                if is_float {
                    Tok::Float(text.parse().map_err(|_| {
                        CypherError::new(codes::SYNTAX, "bad number", start, i - start)
                    })?)
                } else {
                    Tok::Int(text.parse().map_err(|_| {
                        CypherError::new(codes::SYNTAX, "number too large", start, i - start)
                    })?)
                };
            out.push(Token {
                tok,
                at: start,
                len: i - start,
            });
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or(' ');
        if ch.is_alphabetic() || ch == '_' {
            while let Some(ch) = src[i..].chars().next() {
                if ch.is_alphanumeric() || ch == '_' {
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            out.push(Token {
                tok: Tok::Ident(src[start..i].to_owned()),
                at: start,
                len: i - start,
            });
            continue;
        }
        if let Some(s) = SYMS.iter().find(|s| src[i..].starts_with(**s)) {
            out.push(Token {
                tok: Tok::Sym(s),
                at: start,
                len: s.len(),
            });
            i += s.len();
            continue;
        }
        return Err(CypherError::new(
            codes::SYNTAX,
            format!("unexpected character {ch:?}"),
            start,
            ch.len_utf8(),
        ));
    }
    Ok(out)
}
