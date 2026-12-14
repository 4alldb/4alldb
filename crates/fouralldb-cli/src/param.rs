// SPDX-License-Identifier: AGPL-3.0-only
//! `--param name=value` parsing.

use serde_json::Value;

/// A `--param` value: `@file` is the file's text (past the OS limit on one argument, a08);
/// anything else is JSON when it parses and a string when it does not (agents can always send JSON).
pub fn param_value(v: &str) -> Result<Value, String> {
    match v.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path)
            .map(Value::String)
            .map_err(|e| format!("--param @{path}: {e}")),
        None => Ok(serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_owned()))),
    }
}
