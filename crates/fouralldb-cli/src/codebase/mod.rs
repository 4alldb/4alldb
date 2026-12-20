// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldb ingest --codebase <repo>` (FR-130..FR-132, ADR-0049).
//!
//! Every fact goes into one part of a record (DOC attributes, NOTE summary, GRAPH with NO AUTO,
//! BINARY only for non-text assets); all values travel as statement parameters.

pub(crate) mod deps;
pub(crate) mod docs;
pub(crate) mod findings;
pub(crate) mod git;
pub(crate) mod symbols;
pub(crate) mod walk;

use crate::ingest::Request;
use fouralldb_client::{Client, ClientError, LocalFiles, QueryOptions, Response};
use fouralldb_core::i18n::{Lang, t};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Version of the codebase ingest pipeline; a change triggers a full reindex.
// 2: documentation sections CITE requirements and symbols (MENTIONS is reserved since 0.6.0).
pub(crate) const PIPELINE_VERSION: u64 = 2;

struct Names {
    repo: String,
    files: String,
    symbols: String,
    deps: String,
    commits: String,
    docs: String,
    findings: String,
    states: String,
}

impl Names {
    fn new(prefix: &str) -> Names {
        Names {
            repo: format!("{prefix}repo"),
            files: format!("{prefix}files"),
            symbols: format!("{prefix}symbols"),
            deps: format!("{prefix}deps"),
            commits: format!("{prefix}commits"),
            docs: format!("{prefix}docs"),
            findings: format!("{prefix}findings"),
            states: format!("{prefix}states"),
        }
    }
    fn all(&self) -> [&str; 8] {
        [
            &self.repo,
            &self.files,
            &self.symbols,
            &self.deps,
            &self.commits,
            &self.docs,
            &self.findings,
            &self.states,
        ]
    }
    fn content(&self) -> [&str; 6] {
        [
            &self.files,
            &self.symbols,
            &self.deps,
            &self.commits,
            &self.docs,
            &self.findings,
        ]
    }
}

struct Db<'a> {
    rt: &'a tokio::runtime::Runtime,
    client: &'a mut Client,
}

impl Db<'_> {
    fn query(&mut self, stmt: &str, params: Value) -> Result<Response, ClientError> {
        let mut files = LocalFiles::default();
        self.rt.block_on(
            self.client
                .query_with(stmt, params, &QueryOptions::default(), &mut files),
        )
    }
}

fn err_text(e: &ClientError) -> String {
    match e {
        ClientError::Server(v) => format!(
            "{} {}",
            v["code"].as_str().unwrap_or("?"),
            v["message"].as_str().unwrap_or_default()
        ),
        other => other.to_string(),
    }
}

struct Rec {
    doc: Value,
    note: String,
    graph: String,
    binary: Option<String>,
}

fn cypher_str(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars().take(100) {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn first_import_name(text: &str) -> String {
    let t = text
        .trim()
        .trim_start_matches("use ")
        .trim_start_matches("import ")
        .trim_start_matches("from ")
        .trim_start_matches("pub ")
        .trim();
    t.split(|c: char| c.is_whitespace() || c == ';' || c == '{' || c == ':' || c == ',')
        .next()
        .unwrap_or(t)
        .to_owned()
}

fn project_name(root: &Path) -> String {
    let raw = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_ascii_lowercase();
    let mut out: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out.truncate(60);
    out
}

fn hex_decode(s: &str) -> Vec<u8> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::with_capacity(chars.len() / 2);
    for pair in chars.chunks(2) {
        if pair.len() < 2 {
            break;
        }
        let hi = pair[0].to_digit(16);
        let lo = pair[1].to_digit(16);
        if let (Some(h), Some(l)) = (hi, lo) {
            out.push((h * 16 + l) as u8);
        }
    }
    out
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn make_pseudonym(key_hex: &str, salt: &str) -> impl Fn(&str) -> String + 'static {
    let bytes = hex_decode(key_hex);
    let mut key = [0u8; 32];
    for (i, b) in bytes.iter().take(32).enumerate() {
        key[i] = *b;
    }
    let salt = salt.to_owned();
    move |raw: &str| {
        let mut h = blake3::Hasher::new_keyed(&key);
        h.update(salt.as_bytes());
        h.update(raw.as_bytes());
        let hex = h.finalize().to_hex().to_string();
        hex[..16].to_owned()
    }
}

fn insert_batch(db: &mut Db<'_>, coll: &str, recs: &[Rec]) -> Result<(), String> {
    for chunk in recs.chunks(100) {
        let mut params = Map::new();
        let mut parts = Vec::new();
        for (i, r) in chunk.iter().enumerate() {
            params.insert(format!("d{i}"), r.doc.clone());
            params.insert(format!("n{i}"), json!(r.note));
            params.insert(format!("g{i}"), json!(r.graph));
            let mut part = format!("DOC $d{i} NOTE $n{i} GRAPH $g{i} NO AUTO");
            if let Some(b) = &r.binary {
                params.insert(format!("b{i}"), json!(b));
                part.push_str(&format!(" BINARY STREAM $b{i}"));
            }
            parts.push(part);
        }
        let stmt = format!("INSERT INTO {coll} {}", parts.join(", "));
        db.query(&stmt, Value::Object(params))
            .map_err(|e| format!("insert into {coll}: {}", err_text(&e)))?;
    }
    Ok(())
}

fn delete_where(db: &mut Db<'_>, coll: &str, cond: &str, params: Value) -> Result<(), String> {
    db.query(
        &format!("DELETE FROM {coll} WHERE {cond} MAX 1000000"),
        params,
    )
    .map_err(|e| format!("delete from {coll}: {}", err_text(&e)))?;
    Ok(())
}

/// Entry point for `4alldb ingest --codebase`.
pub(crate) fn ingest_codebase(
    rt: &tokio::runtime::Runtime,
    client: &mut Client,
    lang: Lang,
    req: &Request,
) -> u8 {
    let Some(repo_arg) = req.codebase.as_deref() else {
        eprintln!("{}", t(lang, "cli.codebase_usage", &[]));
        return 2;
    };
    let root: PathBuf = match std::fs::canonicalize(repo_arg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{repo_arg}: {e}");
            return 2;
        }
    };
    let project = project_name(&root);
    let prefix = if req.database.is_some() {
        String::new()
    } else {
        format!("{project}_")
    };
    let names = Names::new(&prefix);
    let mut db = Db { rt, client };
    let dry_run = req.dry_run || req.limit == Some(0);

    // Existing state (not needed on a dry run).
    let existing: Option<Value> = if dry_run {
        None
    } else {
        if let Err(msg) = ensure_collections(&mut db, &names) {
            eprintln!("{msg}");
            return 1;
        }
        match db.query(
            &format!(
                "FIND IN {} WHERE project = $p RETURN DOC LIMIT 1",
                names.repo
            ),
            json!({"p": project}),
        ) {
            Ok(r) => r.rows.first().and_then(|row| row.get("DOC")).cloned(),
            Err(e) if e.code() == Some("4QL-COLL-NOT-FOUND") => None,
            Err(e) => {
                eprintln!("{}", err_text(&e));
                return 1;
            }
        }
    };
    let existing_version = existing
        .as_ref()
        .and_then(|d| d["pipeline_version"].as_u64());
    let full = req.full || existing.is_none() || existing_version != Some(PIPELINE_VERSION);
    let base_rev: Option<String> = if full {
        None
    } else if let Some(since) = &req.since {
        Some(since.clone())
    } else {
        existing
            .as_ref()
            .and_then(|d| d["last_commit"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    // Author key and salt: reused when present, generated once and stored (marked secret).
    let (key_hex, salt_hex) = match existing.as_ref() {
        Some(d)
            if d["author_key"].as_str().is_some_and(|s| !s.is_empty())
                && d["author_salt"].as_str().is_some_and(|s| !s.is_empty()) =>
        {
            (
                d["author_key"].as_str().unwrap_or_default().to_owned(),
                d["author_salt"].as_str().unwrap_or_default().to_owned(),
            )
        }
        _ => {
            let seed = format!("{project}:{}:{}", root.display(), now_ms());
            let key = blake3::hash(seed.as_bytes()).to_hex().to_string();
            let salt = blake3::hash(format!("salt:{seed}").as_bytes())
                .to_hex()
                .to_string();
            (key, salt[..32].to_owned())
        }
    };
    let pseudo = make_pseudonym(&key_hex, &salt_hex);
    let hist = match git::read_history(&root, base_rev.as_deref(), full, &pseudo) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    // Which paths must be reindexed or removed.
    let (changed, deleted): (Vec<String>, Vec<String>) = if full {
        (
            hist.files.iter().map(|f| f.path.clone()).collect(),
            Vec::new(),
        )
    } else if let Some(base) = &base_rev {
        let mut diff = match git::changed_between(&root, base, &hist.head) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        // Union with the stored tree hash map so changed files are never missed.
        if let Some(old_tree) = existing.as_ref().and_then(|d| d["tree"].as_object()) {
            for (p, h) in old_tree {
                let old_hash = h.as_str().unwrap_or_default();
                match hist.tree.get(p) {
                    Some(new_hash) if new_hash == old_hash => {}
                    Some(_) => {
                        if !diff.changed.contains(p) {
                            diff.changed.push(p.clone());
                        }
                    }
                    None => {
                        if !diff.deleted.contains(p) {
                            diff.deleted.push(p.clone());
                        }
                    }
                }
            }
        }
        diff.changed.sort();
        diff.changed.dedup();
        diff.deleted.sort();
        diff.deleted.dedup();
        (diff.changed, diff.deleted)
    } else {
        (Vec::new(), Vec::new())
    };

    // Classify selected files.
    let mut selected: Vec<walk::SourceFile> = hist
        .files
        .iter()
        .filter(|f| full || changed.iter().any(|c| c == &f.path))
        .map(|f| walk::classify(&f.path, &f.oid, f.data.clone()))
        .collect();
    selected.sort_by(|a, b| a.path.cmp(&b.path));
    if let Some(limit) = req.limit {
        selected.truncate(limit as usize);
    }

    // Extract everything in memory first (also gives the dry-run report).
    let mut file_recs = Vec::new();
    let mut symbol_recs = Vec::new();
    let mut doc_recs = Vec::new();
    let mut finding_recs = Vec::new();
    let mut all_symbol_names: Vec<String> = Vec::new();
    let mut symbol_spans: Vec<(String, String, usize, usize)> = Vec::new();
    let mut file_imports: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    for f in &selected {
        let binary = !f.is_text();
        let text = f.text();
        let mut g = format!(
            "SET self:File MERGE (l:Language {{name: '{}'}}) CREATE (self)-[:WRITTEN_IN]->(l)",
            cypher_str(&f.language)
        );
        if f.language == "markdown" || f.language == "other" || binary {
            // no imports
        } else if let Some(txt) = &text {
            let syms = symbols::extract(&f.language, &f.path, txt);
            let mut imports: Vec<String> = Vec::new();
            for s in &syms {
                for imp in s.imports.iter().take(10) {
                    let name = first_import_name(imp);
                    if !name.is_empty() && !imports.contains(&name) {
                        imports.push(name);
                    }
                }
            }
            for imp in imports.iter().take(15) {
                g.push_str(&format!(
                    " MERGE (m:Module {{name: '{}'}}) CREATE (self)-[:IMPORTS]->(m)",
                    cypher_str(imp)
                ));
            }
            file_imports.insert(f.path.clone(), imports);
            let is_test_file = f.path.contains("/tests/")
                || f.path.starts_with("tests/")
                || f.path.contains(".test.")
                || f.path.ends_with("_test.rs")
                || f.path.ends_with("_test.py");
            if is_test_file {
                let target = f
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&f.path)
                    .split('.')
                    .next()
                    .unwrap_or("tests")
                    .to_owned();
                g.push_str(&format!(
                    " MERGE (t:Test {{name: '{}'}}) CREATE (self)-[:TESTS]->(t)",
                    cypher_str(&target)
                ));
            }
            for s in syms {
                if !s.name.is_empty() && !all_symbol_names.contains(&s.name) {
                    all_symbol_names.push(s.name.clone());
                }
                symbol_spans.push((s.path.clone(), s.name.clone(), s.start_line, s.end_line));
                let mut sg = format!(
                    "SET self:Symbol MERGE (f:File {{path: '{}'}}) CREATE (f)-[:DEFINES]->(self)",
                    cypher_str(&s.path)
                );
                for call in s.calls.iter().take(20) {
                    sg.push_str(&format!(
                        " MERGE (c:Symbol {{name: '{}'}}) CREATE (self)-[:CALLS]->(c)",
                        cypher_str(call)
                    ));
                }
                for imp in s.imports.iter().take(10) {
                    let name = first_import_name(imp);
                    if !name.is_empty() {
                        sg.push_str(&format!(
                            " MERGE (m:Module {{name: '{}'}}) CREATE (self)-[:IMPORTS]->(m)",
                            cypher_str(&name)
                        ));
                    }
                }
                for base in s.implements.iter().take(10) {
                    sg.push_str(&format!(
                        " MERGE (b:Type {{name: '{}'}}) CREATE (self)-[:IMPLEMENTS]->(b)",
                        cypher_str(base)
                    ));
                }
                // USES_TYPE: capitalized tokens in the signature that are not the symbol name.
                for tok in s
                    .signature
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .filter(|t| {
                        t.len() > 1
                            && t.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                            && *t != s.name
                    })
                    .take(5)
                {
                    sg.push_str(&format!(
                        " MERGE (u:Type {{name: '{}'}}) CREATE (self)-[:USES_TYPE]->(u)",
                        cypher_str(tok)
                    ));
                }
                if s.is_test {
                    sg.push_str(" MERGE (t:Test {name: 'tests'}) CREATE (self)-[:TESTS]->(t)");
                }
                // Per-symbol history from hunks overlapping the symbol line range.
                let mut history = Vec::new();
                for commit in &hist.commits {
                    if history.len() >= 20 {
                        break;
                    }
                    if let Some(h) = commit.hunks.iter().find(|h| {
                        h.path == s.path
                            && h.new_start <= s.end_line
                            && h.new_start + h.new_lines.max(1) >= s.start_line
                    }) {
                        history.push(json!({
                            "commit": commit.hash,
                            "old_start": h.old_start,
                            "old_lines": h.old_lines,
                            "new_start": h.new_start,
                            "new_lines": h.new_lines,
                        }));
                    }
                }
                let doc = json!({
                    "kind": "symbol",
                    "repo": project,
                    "path": s.path,
                    "name": s.name,
                    "symbol_kind": s.kind,
                    "language": s.language,
                    "signature": s.signature,
                    "visibility": s.visibility,
                    "start_line": s.start_line,
                    "end_line": s.end_line,
                    "complexity": s.complexity,
                    "references": s.references,
                    "calls": s.calls,
                    "imports": s.imports,
                    "implements": s.implements,
                    "is_test": s.is_test,
                    "history": history,
                    "source": "codebase",
                });
                symbol_recs.push(Rec {
                    doc,
                    note: format!("symbol {} {} in {}", s.kind, s.name, s.path),
                    graph: sg,
                    binary: None,
                });
            }
        }
        // Docs extraction for Markdown.
        if f.language == "markdown"
            && let Some(txt) = &text
        {
            let ex = docs::extract(txt);
            let symbol_mentions: Vec<String> = all_symbol_names
                .iter()
                .filter(|n| !n.is_empty() && txt.contains(n.as_str()))
                .take(20)
                .cloned()
                .collect();
            let sections: Vec<Value> = ex
                .sections
                .iter()
                .take(100)
                .map(|s| json!({"heading": s.heading, "level": s.level, "line": s.line, "chars": s.chars}))
                .collect();
            let mut dg = String::from("SET self:Doc");
            for id in ex
                .mentions_fr
                .iter()
                .chain(ex.mentions_nfr.iter())
                .chain(ex.mentions_adr.iter())
                .take(40)
            {
                dg.push_str(&format!(
                    " MERGE (r:Requirement {{id: '{}'}}) CREATE (self)-[:CITES]->(r)",
                    cypher_str(id)
                ));
            }
            for sym in symbol_mentions.iter().take(20) {
                dg.push_str(&format!(
                    " MERGE (s:Symbol {{name: '{}'}}) CREATE (self)-[:CITES]->(s)",
                    cypher_str(sym)
                ));
            }
            let doc = json!({
                "kind": "doc",
                "repo": project,
                "path": f.path,
                "title": ex.title,
                "front_matter": ex.front_matter,
                "sections": sections,
                "internal_links": ex.internal_links,
                "external_links": ex.external_links,
                "mentions_fr": ex.mentions_fr,
                "mentions_nfr": ex.mentions_nfr,
                "mentions_adr": ex.mentions_adr,
                "symbol_mentions": symbol_mentions,
                "source": "codebase",
            });
            doc_recs.push(Rec {
                doc,
                note: format!(
                    "doc {} in {}",
                    if ex.title.is_empty() {
                        f.path.as_str()
                    } else {
                        ex.title.as_str()
                    },
                    f.path
                ),
                graph: dg,
                binary: None,
            });
        }
        // Findings on text source files.
        if let Some(txt) = &text
            && !binary
        {
            for finding in findings::scan(txt) {
                let doc = json!({
                    "kind": "finding",
                    "repo": project,
                    "path": f.path,
                    "finding_type": finding.kind,
                    "line": finding.line,
                    "column": finding.column,
                    "source": "codebase",
                });
                finding_recs.push(Rec {
                    doc,
                    note: format!("finding {} at {}:{}", finding.kind, f.path, finding.line),
                    graph: format!("SET self:Finding MERGE (f:File {{path: '{}'}}) CREATE (self)-[:FOUND_IN]->(f)", cypher_str(&f.path)),
                    binary: None,
                });
            }
        }
        let doc = json!({
            "kind": "file",
            "repo": project,
            "path": f.path,
            "language": f.language,
            "encoding": f.encoding,
            "size": f.size,
            "hash": f.hash,
            "oid": f.oid,
            "lines": f.lines,
            "binary": binary,
            "source": "codebase",
        });
        file_recs.push(Rec {
            doc,
            note: format!("file {} ({}, {} lines)", f.path, f.language, f.lines),
            graph: g,
            binary: binary.then(|| root.join(&f.path).display().to_string()),
        });
    }

    // Dependencies from all manifests visible at HEAD (few, cheap to re-read each run).
    let manifest_texts: Vec<(String, String)> = hist
        .files
        .iter()
        .filter_map(|f| {
            let c = walk::classify(&f.path, &f.oid, f.data.clone());
            c.text().map(|t| (f.path.clone(), t))
        })
        .collect();
    let dep_list = deps::extract(&manifest_texts);
    let mut dep_recs = Vec::new();
    for d in &dep_list {
        let doc = json!({
            "kind": "dependency",
            "repo": project,
            "manifest": d.manifest,
            "ecosystem": d.ecosystem,
            "name": d.name,
            "version": d.version,
            "direct": d.direct,
            "features": d.features,
            "license": d.license,
            "source": "codebase",
        });
        dep_recs.push(Rec {
            doc,
            note: format!("dependency {} {} ({})", d.name, d.version, d.ecosystem),
            graph: format!(
                "SET self:Dependency MERGE (p:Package {{name: '{}'}}) CREATE (self)-[:DEPENDS_ON]->(p)",
                cypher_str(&d.name)
            ),
            binary: None,
        });
    }

    // New commits only (delta) with pseudonymized authors.
    let mut commit_recs = Vec::new();
    for c in &hist.new_commits {
        let mut g = String::from("SET self:Commit");
        for p in c.parents.iter().take(5) {
            g.push_str(&format!(
                " MERGE (p:Commit {{hash: '{}'}}) CREATE (self)-[:PARENT]->(p)",
                cypher_str(p)
            ));
        }
        for path in c.changed.iter().take(30) {
            g.push_str(&format!(
                " MERGE (f:File {{path: '{}'}}) CREATE (self)-[:TOUCHES]->(f)",
                cypher_str(path)
            ));
        }
        for pair in c.changed.iter().take(5).collect::<Vec<_>>().windows(2) {
            g.push_str(&format!(
                " MERGE (a:File {{path: '{}'}}) MERGE (b:File {{path: '{}'}}) CREATE (a)-[:CO_CHANGES]->(b)",
                cypher_str(pair[0]),
                cypher_str(pair[1])
            ));
        }
        let message: String = c
            .message
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let hunks: Vec<Value> = c
            .hunks
            .iter()
            .take(200)
            .map(|h| {
                json!({
                    "path": h.path,
                    "old_start": h.old_start,
                    "old_lines": h.old_lines,
                    "new_start": h.new_start,
                    "new_lines": h.new_lines,
                })
            })
            .collect();
        let churn: Vec<Value> = c
            .churn
            .iter()
            .take(100)
            .map(|(p, added, deleted)| json!({"path": p, "added": added, "deleted": deleted}))
            .collect();
        let doc = json!({
            "kind": "commit",
            "repo": project,
            "hash": c.hash,
            "parents": c.parents,
            "author": c.author,
            "time": c.time,
            "message": message,
            "changed": c.changed.iter().take(200).collect::<Vec<_>>(),
            "hunks": hunks,
            "churn": churn,
            "source": "codebase",
        });
        commit_recs.push(Rec {
            doc,
            note: format!(
                "commit {} by {}: {}",
                &c.hash[..c.hash.len().min(8)],
                c.author,
                message
            ),
            graph: g,
            binary: None,
        });
    }

    // Repo record + state transition.
    let tree_json: Map<String, Value> = hist
        .tree
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let tags: Vec<&String> = hist.tags.iter().take(50).collect();
    let branches: Vec<&String> = hist.branches.iter().take(50).collect();
    let mut repo_graph = String::from("SET self:Repo");
    for tag in &tags {
        repo_graph.push_str(&format!(
            " MERGE (t:Tag {{name: '{}'}}) CREATE (self)-[:HAS_TAG]->(t)",
            cypher_str(tag)
        ));
    }
    for b in &branches {
        repo_graph.push_str(&format!(
            " MERGE (b:Branch {{name: '{}'}}) CREATE (self)-[:HAS_BRANCH]->(b)",
            cypher_str(b)
        ));
    }
    let repo_doc = json!({
        "kind": "repo",
        "project": project,
        "path": root.display().to_string(),
        "head": hist.head,
        "last_commit": hist.head,
        "tree": tree_json,
        "pipeline_version": PIPELINE_VERSION,
        "author_key": key_hex,
        "author_salt": salt_hex,
        "tags": tags,
        "branches": branches,
        "source": "codebase",
    });
    let repo_rec = Rec {
        doc: repo_doc,
        note: format!(
            "codebase repository {project} at {}",
            &hist.head[..hist.head.len().min(8)]
        ),
        graph: repo_graph,
        binary: None,
    };
    let origin = base_rev.clone().unwrap_or_else(|| "none".into());
    let llm_context = format!(
        "{project}: {} file(s), {} symbol(s), {} dependency record(s), {} new commit(s) at {} (from {origin})",
        file_recs.len(),
        symbol_recs.len(),
        dep_recs.len(),
        commit_recs.len(),
        &hist.head[..hist.head.len().min(8)]
    );
    let state_doc = json!({
        "kind": "state",
        "repo": project,
        "origin": origin,
        "destination": hist.head,
        "timestamp": now_ms().to_string(),
        "pipeline_version": PIPELINE_VERSION,
        "llm_context": llm_context,
        "compression_version": 1,
        "source": "codebase",
    });
    let state_rec = Rec {
        doc: state_doc,
        note: format!(
            "state transition {origin} -> {}",
            &hist.head[..hist.head.len().min(8)]
        ),
        graph: format!(
            "SET self:State MERGE (p:Project {{name: '{}'}}) CREATE (self)-[:ABOUT]->(p)",
            cypher_str(&project)
        ),
        binary: None,
    };

    let indexed = json!({
        "repo": 1,
        "files": file_recs.len(),
        "symbols": symbol_recs.len(),
        "deps": dep_recs.len(),
        "commits": commit_recs.len(),
        "docs": doc_recs.len(),
        "findings": finding_recs.len(),
        "states": 1,
    });
    let mut report = json!({
        "project": project,
        "head": hist.head,
        "collections": indexed.clone(),
        "indexed": indexed.clone(),
        "changed": changed.len(),
        "deleted": deleted.len(),
        "dry_run": dry_run,
    });

    if dry_run {
        print_report(lang, req, &report);
        return 0;
    }

    // Mutations: clear what this run replaces, then insert.
    let result: Result<(), String> = (|| {
        if full {
            for coll in names.content() {
                delete_where(&mut db, coll, "repo = $p", json!({"p": project}))?;
            }
            delete_where(&mut db, &names.repo, "project = $p", json!({"p": project}))?;
        } else {
            let mut paths: Vec<String> = changed.clone();
            paths.extend(deleted.clone());
            paths.sort();
            paths.dedup();
            for path in &paths {
                for coll in [&names.files, &names.symbols, &names.docs, &names.findings] {
                    delete_where(
                        &mut db,
                        coll,
                        "repo = $p AND path = $path",
                        json!({"p": project, "path": path}),
                    )?;
                }
            }
            delete_where(&mut db, &names.deps, "repo = $p", json!({"p": project}))?;
            delete_where(&mut db, &names.repo, "project = $p", json!({"p": project}))?;
        }
        insert_batch(&mut db, &names.repo, &[repo_rec])?;
        insert_batch(&mut db, &names.files, &file_recs)?;
        insert_batch(&mut db, &names.symbols, &symbol_recs)?;
        insert_batch(&mut db, &names.deps, &dep_recs)?;
        insert_batch(&mut db, &names.commits, &commit_recs)?;
        insert_batch(&mut db, &names.docs, &doc_recs)?;
        insert_batch(&mut db, &names.findings, &finding_recs)?;
        insert_batch(&mut db, &names.states, &[state_rec])?;
        for field in ["author_key", "author_salt"] {
            let mark = format!("MARK SECRET {} ({field})", names.repo);
            db.query(&mark, json!({}))
                .map_err(|e| format!("mark secret {field}: {}", err_text(&e)))?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("{e}");
        return 1;
    }
    let mut totals = Map::new();
    for coll in [
        &names.repo,
        &names.files,
        &names.symbols,
        &names.deps,
        &names.commits,
        &names.docs,
        &names.findings,
        &names.states,
    ] {
        let n = db
            .query(&format!("FIND IN {coll} RETURN ID LIMIT 100000"), json!({}))
            .map(|r| r.rows.len() as u64)
            .unwrap_or(0);
        let key = coll.strip_prefix(&prefix).unwrap_or(coll).to_owned();
        totals.insert(key, json!(n));
    }
    report["collections"] = Value::Object(totals);
    print_report(lang, req, &report);
    0
}

fn ensure_collections(db: &mut Db<'_>, names: &Names) -> Result<(), String> {
    for coll in names.all() {
        db.query(
            &format!("CREATE COLLECTION IF NOT EXISTS {coll}"),
            json!({}),
        )
        .map_err(|e| format!("create collection {coll}: {}", err_text(&e)))?;
    }
    Ok(())
}

fn print_report(lang: Lang, req: &Request, report: &Value) {
    if req.json {
        println!("{report}");
        return;
    }
    let c = &report["collections"];
    println!(
        "{}",
        t(
            lang,
            "cli.codebase_done",
            &[
                (
                    "project",
                    report["project"].as_str().unwrap_or("?").to_owned()
                ),
                ("files", c["files"].to_string()),
                ("symbols", c["symbols"].to_string()),
                ("deps", c["deps"].to_string()),
                ("commits", c["commits"].to_string()),
                ("docs", c["docs"].to_string()),
                ("findings", c["findings"].to_string()),
                (
                    "head",
                    report["head"]
                        .as_str()
                        .unwrap_or("?")
                        .chars()
                        .take(8)
                        .collect::<String>()
                ),
            ]
        )
    );
}
