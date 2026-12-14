// SPDX-License-Identifier: AGPL-3.0-only
//! 4QL tokenizer.

use super::FqlError;

/// One token of 4QL text, public so another edition can parse its own statements alike.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Word or name.
    Ident(String),
    /// Quoted text.
    Str(String),
    /// `$$` text.
    Dollar(String),
    /// `$name`.
    Param(String),
    /// Integer.
    Int(i64),
    /// Decimal number.
    Float(f64),
    /// Punctuation.
    Sym(&'static str),
}

/// A token and where it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// The token.
    pub tok: Tok,
    /// Byte offset.
    pub at: usize,
    /// Byte length.
    pub len: usize,
}

const SYMS: [&str; 19] = [
    "!=", "<>", "<=", ">=", "..", "->", "<-", "=", "<", ">", "(", ")", "[", "]", "{", "}", ",",
    ".", ";",
];
const LOOSE: [&str; 6] = [":", "-", "*", "+", "/", "|"];

pub(crate) fn err(code: &str, detail: impl Into<String>, offset: usize, len: usize) -> FqlError {
    FqlError {
        code: code.to_owned(),
        detail: detail.into(),
        args: Vec::new(),
        offset,
        len,
    }
}

/// Splits 4QL text into tokens.
///
/// # Errors
/// Unterminated or unexpected text.
pub fn lex(src: &str) -> Result<Vec<Token>, FqlError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if src[i..].starts_with("--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        if src[i..].starts_with("$$") {
            let Some(end) = src[i + 2..].find("$$") else {
                return Err(err(
                    "4QL-SYNTAX-002",
                    "unterminated $$ text",
                    start,
                    src.len() - start,
                ));
            };
            out.push(Token {
                tok: Tok::Dollar(src[i + 2..i + 2 + end].to_owned()),
                at: start,
                len: end + 4,
            });
            i += end + 4;
            continue;
        }
        if c == b'\'' {
            i += 1;
            let mut s = String::new();
            loop {
                let Some(ch) = src[i..].chars().next() else {
                    return Err(err(
                        "4QL-SYNTAX-002",
                        "unterminated string",
                        start,
                        src.len() - start,
                    ));
                };
                i += ch.len_utf8();
                if ch == '\'' {
                    if src[i..].starts_with('\'') {
                        s.push('\'');
                        i += 1;
                        continue;
                    }
                    break;
                }
                s.push(ch);
            }
            out.push(Token {
                tok: Tok::Str(s),
                at: start,
                len: i - start,
            });
            continue;
        }
        if c == b'"' {
            i += 1;
            loop {
                let Some(ch) = src[i..].chars().next() else {
                    return Err(err(
                        "4QL-SYNTAX-002",
                        "unterminated string",
                        start,
                        src.len() - start,
                    ));
                };
                i += ch.len_utf8();
                if ch == '\\' {
                    i += src[i..].chars().next().map_or(0, char::len_utf8);
                } else if ch == '"' {
                    break;
                }
            }
            let s: String = serde_json::from_str(&src[start..i]).map_err(|e| {
                err(
                    "4QL-SYNTAX-002",
                    format!("bad string escape: {e}"),
                    start,
                    i - start,
                )
            })?;
            out.push(Token {
                tok: Tok::Str(s),
                at: start,
                len: i - start,
            });
            continue;
        }
        if c == b'$' {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i == start + 1 {
                return Err(err(
                    "4QL-SYNTAX-003",
                    "parameter name expected after $",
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
            let mut float = false;
            if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                float = true;
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut j = i + 1;
                if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    float = true;
                    i = j;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let text = &src[start..i];
            let tok = if float {
                Tok::Float(
                    text.parse()
                        .map_err(|_| err("4QL-SYNTAX-003", "bad number", start, i - start))?,
                )
            } else {
                match text.parse() {
                    Ok(n) => Tok::Int(n),
                    Err(_) => Tok::Float(
                        text.parse()
                            .map_err(|_| err("4QL-SYNTAX-003", "bad number", start, i - start))?,
                    ),
                }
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
        if let Some(s) = SYMS
            .iter()
            .chain(LOOSE.iter())
            .find(|s| src[i..].starts_with(**s))
        {
            out.push(Token {
                tok: Tok::Sym(s),
                at: start,
                len: s.len(),
            });
            i += s.len();
            continue;
        }
        return Err(err(
            "4QL-SYNTAX-003",
            format!("unexpected character {ch:?}"),
            start,
            ch.len_utf8(),
        ));
    }
    Ok(out)
}
