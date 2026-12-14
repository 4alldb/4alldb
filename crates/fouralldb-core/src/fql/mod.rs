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
