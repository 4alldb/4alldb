// SPDX-License-Identifier: AGPL-3.0-only
//! 4QL: lexer and parser (FR-41..FR-52).

pub mod ast;
mod lexer;
mod parser;

pub use ast::*;
pub use lexer::{Tok, Token, lex};

/// A 4QL parse error with a byte span in the statement.
#[derive(Debug, Clone, PartialEq)]
pub struct FqlError {
    /// Stable code, e.g. `4QL-SYNTAX-001`.
    pub code: String,
    /// English detail for logs; user text comes from the catalog.
    pub detail: String,
    /// Catalog arguments.
    pub args: Vec<(String, String)>,
    /// Byte offset.
    pub offset: usize,
    /// Byte length.
    pub len: usize,
}

/// Parses one 4QL statement (a trailing `;` is allowed).
pub fn parse(src: &str) -> Result<Statement, FqlError> {
    parser::parse(src)
}

/// Splits a script into statements at `;` outside strings and `$$` blocks (used by the CLI).
pub fn split_script(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = src.char_indices().peekable();
    let mut quote: Option<char> = None;
    let mut dollar = false;
    while let Some((i, c)) = chars.next() {
        if dollar {
            cur.push(c);
            if c == '$' && src[i..].starts_with("$$") {
                if let Some((_, d)) = chars.next() {
                    cur.push(d);
                }
                dollar = false;
            }
            continue;
        }
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && q == '"' {
                if let Some((_, d)) = chars.next() {
                    cur.push(d);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                cur.push(c);
            }
            '$' if src[i..].starts_with("$$") => {
                dollar = true;
                cur.push(c);
                if let Some((_, d)) = chars.next() {
                    cur.push(d);
                }
            }
            ';' => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_owned());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_owned());
    }
    out
}

/// A statement as it may be logged: a password, and any value the secret guard flags (FR-106), is
/// always hidden; without `literals`, so is every value and comment. Text that cannot be tokenized keeps only its first word and its size.
pub fn redact(src: &str, literals: bool) -> String {
    let Ok(toks) = lex(src) else {
        let word: String = src
            .trim_start()
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect();
        return format!("{word} ({} bytes)", src.len())
            .trim_start()
            .to_owned();
    };
    // Between two tokens there is only space and comments, and a comment may hold anything.
    let gap = |from: usize, to: usize| {
        let g = &src[from..to];
        if literals || !g.contains("--") {
            g
        } else {
            " "
        }
    };
    let (mut out, mut done, mut password) = (String::with_capacity(src.len()), 0, false);
    for t in &toks {
        let hidden = match &t.tok {
            Tok::Str(s) | Tok::Dollar(s)
                if password || crate::secrets::value_signal(s.as_str()).is_some() =>
            {
                Some("'***'")
            }
            Tok::Str(_) | Tok::Dollar(_) | Tok::Int(_) | Tok::Float(_) if !literals => Some("?"),
            _ => None,
        };
        out.push_str(gap(done, t.at));
        done = t.at + t.len;
        out.push_str(hidden.unwrap_or(&src[t.at..done]));
        password = matches!(&t.tok, Tok::Ident(w) if w.eq_ignore_ascii_case("PASSWORD"));
    }
    out.push_str(gap(done, src.len()));
    out
}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(src.len());
    let before = src.get(..offset).unwrap_or(src);
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

#[cfg(test)]
mod tests;
