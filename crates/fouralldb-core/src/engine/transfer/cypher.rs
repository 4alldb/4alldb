// SPDX-License-Identifier: AGPL-3.0-only
//! Cypher text for one record's owned graph, with every value passed as a parameter.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use uuid::Uuid;

use super::string_list;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum LinkMode {
    /// Only links whose target already exists (step 3).
    KnownOnly,
    /// Every link (step 4: all records exist).
    All,
}

/// Cypher for a record's owned graph, with every value passed as a parameter (no quoting).
/// Names go between backticks; parameter names carry `prefix` so a batch can share one map.
pub(super) fn graph_text(
    r: &Value,
    prefix: &str,
    known: &HashMap<String, (String, Uuid)>,
    nodes: &BTreeMap<String, u64>,
    mode: LinkMode,
) -> (String, crate::engine::Params) {
    let g = &r["graph"];
    let mut params = crate::engine::Params::new();
    let mut matches = Vec::new();
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("self".into(), "self".into());
    let mut body = Vec::new();
    let labels = string_list(&g["labels"]);
    if !labels.is_empty() {
        body.push(format!("SET self{}", label_text(&labels)));
    }
    let p = format!("{prefix}self");
    put(&mut params, &p, g["props"].clone());
    body.push(format!("SET self += ${p}"));
    for (i, n) in g["nodes"].as_array().into_iter().flatten().enumerate() {
        let v = format!("{prefix}n{i}");
        put(&mut params, &v, n["props"].clone());
        vars.insert(
            n["key"].as_str().unwrap_or_default().to_owned(),
            v.to_owned(),
        );
        body.push(format!(
            "CREATE ({v}{}) SET {v} += ${v}",
            label_text(&string_list(&n["labels"]))
        ));
    }
    let mut resolve = |k: &str,
                       matches: &mut Vec<String>,
                       params: &mut crate::engine::Params|
     -> Option<String> {
        if let Some(v) = vars.get(k) {
            return Some(v.clone());
        }
        let v = format!("{prefix}m{}", matches.len());
        if let Some(old) = k.strip_prefix("rec:") {
            let (_, new) = known.get(old)?;
            matches.push(format!("MATCH ({v}:Record {{_id: ${v}}})"));
            put(params, &v, json!(new.to_string()));
        } else {
            let id = nodes.get(k)?;
            matches.push(format!("MATCH ({v}) WHERE id({v}) = ${v}"));
            put(params, &v, json!(id));
        }
        vars.insert(k.to_owned(), v.clone());
        Some(v)
    };
    for (i, l) in g["rels"].as_array().into_iter().flatten().enumerate() {
        let (f, t) = (
            l["from"].as_str().unwrap_or_default(),
            l["to"].as_str().unwrap_or_default(),
        );
        if mode == LinkMode::KnownOnly && (f.starts_with("rec:") || t.starts_with("rec:")) {
            continue;
        }
        let (Some(a), Some(b)) = (
            resolve(f, &mut matches, &mut params),
            resolve(t, &mut matches, &mut params),
        ) else {
            continue;
        };
        let rv = format!("{prefix}r{i}");
        put(&mut params, &rv, l["props"].clone());
        body.push(format!(
            "CREATE ({a})-[{rv}:`{}`]->({b}) SET {rv} += ${rv}",
            l["type"].as_str().unwrap_or_default()
        ));
    }
    let mut text = matches.join(" ");
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(&body.join(" "));
    (text, params)
}

/// Adds one named parameter.
fn put(params: &mut crate::engine::Params, name: &str, v: Value) {
    params.insert(name.to_owned(), v);
}

fn label_text(labels: &[String]) -> String {
    labels.iter().map(|l| format!(":`{l}`")).collect()
}
