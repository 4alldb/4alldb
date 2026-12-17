// SPDX-License-Identifier: AGPL-3.0-only
//! Database selection in the client (FR-85): `--database`, `FOURALLDB_DATABASE`, `USE`.

use fouralldb_client::{Client, ClientError, QueryOptions};
use serde_json::{Map, Value};

/// The database named by a `USE name` statement.
pub fn used(stmt: &str) -> Option<String> {
    let mut w = stmt.trim().trim_end_matches(';').split_whitespace();
    match (w.next(), w.next(), w.next()) {
        (Some(u), Some(name), None) if u.eq_ignore_ascii_case("USE") => Some(name.to_owned()),
        _ => None,
    }
}

/// Switches the connection to `name`; the error is ready to print (code and message).
pub fn select(rt: &tokio::runtime::Runtime, c: &mut Client, name: &str) -> Result<(), String> {
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(format!("DB-NAME {name}"));
    }
    // Every new session starts in `default`; sending USE would fail on the community server,
    // which has no USE statement (FR-85/FR-86).
    if name == fouralldb_core::engine::DEFAULT_DATABASE {
        return Ok(());
    }
    rt.block_on(c.query(
        &format!("USE {name}"),
        Value::Object(Map::new()),
        &QueryOptions::default(),
    ))
    .map(|_| ())
    .map_err(|e| match e {
        ClientError::Server(e) => format!(
            "{} {}",
            e["code"].as_str().unwrap_or("?"),
            e["message"].as_str().unwrap_or_default()
        ),
        other => other.to_string(),
    })
}
