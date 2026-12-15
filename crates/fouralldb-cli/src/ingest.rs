// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldb ingest` and `4alldb search` (FR-101): one record per page, so that a search result
//! cites the file and the page. Text comes from local tools; every value travels as a parameter.

use fouralldb_client::{Client, ClientError, LocalFiles, QueryOptions, Response};
use fouralldb_core::i18n::{Lang, t};
use serde_json::{Map, Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Longest a local tool may take on one file or page.
const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
/// Most text read from one file.
const TEXT_LIMIT: u64 = 64 << 20;
/// Largest note sent (the server refuses above 1 MiB).
const NOTE_LIMIT: usize = 900_000;
/// Records and parameter bytes per `INSERT`, well inside the frame and statement limits.
const BATCH_RECORDS: usize = 500;
const BATCH_BYTES: usize = 4 << 20;
/// A page with fewer letters and digits than this is taken for a picture.
const SCANNED_BELOW: usize = 20;

/// What `ingest` and `search` were asked to do.
#[derive(Debug, Default)]
pub(crate) struct Request {
    pub collection: Option<String>,
    pub dry_run: bool,
    pub ocr: bool,
    pub no_binary: bool,
    pub mode: Option<String>,
    pub limit: Option<u64>,
    /// The folder of `ingest`; the collection and the query of `search`.
    pub positional: Vec<String>,
    pub json: bool,
}

struct Page {
    number: usize,
    text: String,
    ocr: bool,
}

/// What became of one file.
enum Done {
    Inserted { records: usize, textless: bool },
    Skipped,
}

/// A failure that stops the whole run (the connection), or only the current file.
enum Failure {
    Run(String),
    File(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Server(_) => Failure::File(e.to_string()),
            _ => Failure::Run(e.to_string()),
        }
    }
}

struct Session<'a> {
    rt: &'a tokio::runtime::Runtime,
    client: &'a mut Client,
}

impl Session<'_> {
    fn run(&mut self, stmt: &str, params: Value) -> Result<Response, ClientError> {
        let mut files = LocalFiles::default();
        self.rt.block_on(
            self.client
                .query_with(stmt, params, &QueryOptions::default(), &mut files),
        )
    }
}

/// Collection names go into the statement text, so only the names the server accepts pass.
fn valid_name(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// PDF, TXT and MD files under `dir`, sorted, and how many other files were left out. Hidden
/// entries and symbolic links are not followed.
fn walk(dir: &Path, found: &mut Vec<PathBuf>, ignored: &mut usize) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            walk(&path, found, ignored)?;
        } else if kind.is_file()
            && matches!(extension(&path).as_str(), "pdf" | "txt" | "md")
            && path.to_str().is_some()
        {
            found.push(path);
        } else {
            *ignored += 1;
        }
    }
    found.sort();
    Ok(())
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().to_hex().to_string());
        }
        hasher.update(&buf[..n]);
    }
}

/// Runs a local tool without a shell and returns its standard output, bounded in time and size.
fn tool(lang: Lang, name: &str, args: &[&std::ffi::OsStr]) -> Result<String, Failure> {
    let mut child = Command::new(name)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            let key = if e.kind() == std::io::ErrorKind::NotFound {
                "cli.tool_missing"
            } else {
                "cli.tool_failed"
            };
            Failure::File(t(lang, key, &[("tool", name.into())]))
        })?;
    let failed = || Failure::File(t(lang, "cli.tool_failed", &[("tool", name.into())]));
    let stdout = child.stdout.take().ok_or_else(failed)?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut limited = stdout.take(TEXT_LIMIT);
        limited.read_to_end(&mut out).map(|_| out)
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|_| failed())? {
            break status;
        }
        if started.elapsed() > TOOL_TIMEOUT {
            // The child is ours: it is stopped and reaped.
            child
                .kill()
                .and_then(|()| child.wait())
                .map_err(|_| failed())?;
            return Err(failed());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = reader.join().map_err(|_| failed())?.map_err(|_| failed())?;
    if !status.success() {
        return Err(failed());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// A private folder for page images, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> std::io::Result<Scratch> {
        let dir = std::env::temp_dir().join(format!("4alldb-ocr-{}", std::process::id()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            eprintln!("{}: {e}", self.0.display());
        }
    }
}

/// Reads page `number` of a PDF as a picture.
fn ocr(lang: Lang, path: &Path, number: usize) -> Result<String, Failure> {
    let dir = Scratch::new().map_err(|e| Failure::File(e.to_string()))?;
    let image = dir.0.join("page");
    let page = number.to_string();
    tool(
        lang,
        "pdftoppm",
        &[
            "-r".as_ref(),
            "300".as_ref(),
            "-png".as_ref(),
            "-singlefile".as_ref(),
            "-f".as_ref(),
            page.as_ref(),
            "-l".as_ref(),
            page.as_ref(),
            path.as_os_str(),
            image.as_os_str(),
        ],
    )?;
    let png = image.with_extension("png");
    tool(
        lang,
        "tesseract",
        &[
            png.as_os_str(),
            "stdout".as_ref(),
            "-l".as_ref(),
            "por+eng".as_ref(),
        ],
    )
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

/// The pages of a file that hold text, and how many pages it has.
fn read_pages(lang: Lang, path: &Path, with_ocr: bool) -> Result<(Vec<Page>, usize), Failure> {
    let raw: Vec<String> = if extension(path) == "pdf" {
        let out = tool(
            lang,
            "pdftotext",
            &[
                "-enc".as_ref(),
                "UTF-8".as_ref(),
                path.as_os_str(),
                "-".as_ref(),
            ],
        )?;
        // Every page ends with a form feed, so the text after the last one is not a page.
        let mut pages: Vec<String> = out.split('\u{c}').map(str::to_owned).collect();
        if pages.len() > 1 {
            pages.pop();
        }
        pages
    } else {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(TEXT_LIMIT).read_to_end(&mut bytes))
            .map_err(|e| Failure::File(e.to_string()))?;
        vec![String::from_utf8_lossy(&bytes).into_owned()]
    };
    let total = raw.len();
    let mut pages = Vec::new();
    for (i, text) in raw.into_iter().enumerate() {
        let number = i + 1;
        let (mut text, mut scanned) = (text, false);
        if with_ocr && extension(path) == "pdf" && letters(&text) < SCANNED_BELOW {
            (text, scanned) = (ocr(lang, path, number)?, true);
        }
        let mut rest = text.trim();
        while letters(rest) > 0 {
            let mut cut = rest.len().min(NOTE_LIMIT);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            let (head, tail) = rest.split_at(cut);
            pages.push(Page {
                number,
                text: head.to_owned(),
                ocr: scanned,
            });
            rest = tail.trim_start();
        }
    }
    Ok((pages, total))
}

/// How many records of this content are stored, and how many there should be.
fn stored(s: &mut Session<'_>, coll: &str, hash: &str) -> Result<(u64, u64), ClientError> {
    let r = s.run(
        &format!("FIND IN {coll} WHERE DOC.source.hash = $h RETURN DOC.records LIMIT 1"),
        json!({ "h": hash }),
    )?;
    let have = r.done["counts"]["matched"].as_u64().unwrap_or(0);
    let want = r
        .rows
        .first()
        .and_then(|row| row["DOC.records"].as_u64())
        .unwrap_or(0);
    Ok((have, want))
}

fn delete(s: &mut Session<'_>, coll: &str, cond: &str, params: Value) -> Result<(), ClientError> {
    s.run(
        &format!("DELETE FROM {coll} WHERE {cond} MAX 1000000"),
        params,
    )?;
    Ok(())
}

fn ingest_file(
    s: &mut Session<'_>,
    lang: Lang,
    req: &Request,
    coll: &str,
    path: &Path,
) -> Result<Done, Failure> {
    let io = |e: std::io::Error| Failure::File(e.to_string());
    let hash = hash_file(path).map_err(io)?;
    let full = path.to_str().unwrap_or_default();
    let (have, want) = stored(s, coll, &hash)?;
    if have > 0 && have == want {
        return Ok(Done::Skipped);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let (mut pages, total) = read_pages(lang, path, req.ocr)?;
    let textless = pages.is_empty();
    if textless {
        // The file is kept and found by its name.
        pages.push(Page {
            number: 1,
            text: name.to_owned(),
            ocr: false,
        });
    }
    if req.dry_run {
        return Ok(Done::Inserted {
            records: pages.len(),
            textless,
        });
    }
    if have > 0 {
        // An interrupted load: start this content again.
        delete(s, coll, "DOC.source.hash = $h", json!({ "h": hash }))?;
    }
    let graph = "SET self:Page MERGE (d:Document {hash: $h}) CREATE (self)-[:PAGE_OF]->(d)";
    let records = pages.len();
    let mut next = 0;
    while next < records {
        let mut params = Map::new();
        params.insert("h".into(), json!(hash));
        params.insert("g".into(), json!(graph));
        let (mut parts, mut bytes) = (Vec::new(), 0);
        while next < records && parts.len() < BATCH_RECORDS && bytes < BATCH_BYTES {
            let page = &pages[next];
            let mut doc = json!({
                "source": {"name": name, "path": full, "hash": hash},
                "page": page.number,
                "pages": total,
                "records": records,
            });
            if page.ocr {
                doc["ocr"] = json!(true);
            }
            let i = parts.len();
            params.insert(format!("d{i}"), doc);
            params.insert(format!("n{i}"), json!(page.text));
            let mut part = format!("DOC $d{i} NOTE $n{i} GRAPH $g");
            if next == 0 && !req.no_binary {
                params.insert("f".into(), json!(full));
                part.push_str(" BINARY STREAM $f");
            }
            parts.push(part);
            bytes += page.text.len();
            next += 1;
        }
        s.run(
            &format!("INSERT INTO {coll} {}", parts.join(", ")),
            Value::Object(params),
        )?;
    }
    // Only now that the new content is in: drop what this path held before.
    delete(
        s,
        coll,
        "DOC.source.path = $p AND DOC.source.hash != $h",
        json!({ "p": full, "h": hash }),
    )?;
    Ok(Done::Inserted { records, textless })
}

/// Loads a folder. Returns the exit code: 0 ok, 1 some file failed, 2 nothing could run.
pub(crate) fn ingest(
    rt: &tokio::runtime::Runtime,
    client: &mut Client,
    lang: Lang,
    req: &Request,
) -> u8 {
    let (Some(dir), Some(coll)) = (req.positional.first(), req.collection.as_deref()) else {
        eprintln!("{}", t(lang, "cli.ingest_usage", &[]));
        return 2;
    };
    if !valid_name(coll) {
        eprintln!("{}", t(lang, "cli.ingest_usage", &[]));
        return 2;
    }
    let (mut files, mut ignored) = (Vec::new(), 0);
    if let Err(e) = std::fs::canonicalize(dir).and_then(|d| walk(&d, &mut files, &mut ignored)) {
        eprintln!("{dir}: {e}");
        return 2;
    }
    let mut s = Session { rt, client };
    if !req.dry_run {
        let created = s.run(
            &format!("CREATE COLLECTION IF NOT EXISTS {coll}"),
            json!({}),
        );
        let indexed = created.and_then(|_| {
            match s.run(&format!("CREATE INDEX ON {coll} (source.hash)"), json!({})) {
                Err(e) if e.code() != Some("4QL-INDEX-EXISTS") => Err(e),
                _ => Ok(()),
            }
        });
        if let Err(e) = indexed {
            eprintln!("{e}");
            return 2;
        }
    }
    let [
        mut inserted,
        mut records,
        mut skipped,
        mut textless,
        mut failed,
    ] = [0usize; 5];
    for path in &files {
        let done = match ingest_file(&mut s, lang, req, coll, path) {
            // A dry run over a collection that does not exist yet: everything is new.
            Err(Failure::File(m)) if req.dry_run && m.starts_with("4QL-COLL-NOT-FOUND") => {
                Ok(Done::Inserted {
                    records: 0,
                    textless: false,
                })
            }
            other => other,
        };
        match done {
            Ok(Done::Skipped) => skipped += 1,
            Ok(Done::Inserted {
                records: n,
                textless: empty,
            }) => {
                inserted += 1;
                records += n;
                textless += usize::from(empty);
                if req.dry_run {
                    eprintln!("{}", path.display());
                }
            }
            Err(Failure::File(m)) => {
                failed += 1;
                eprintln!("{}: {m}", path.display());
            }
            Err(Failure::Run(m)) => {
                eprintln!("{m}");
                return 2;
            }
        }
    }
    let counts = [
        ("files", inserted),
        ("records", records),
        ("skipped", skipped),
        ("textless", textless),
        ("failed", failed),
        ("ignored", ignored),
    ];
    if req.json {
        let mut out: Map<String, Value> = counts
            .iter()
            .map(|(k, n)| ((*k).into(), json!(n)))
            .collect();
        out.insert("dry_run".into(), json!(req.dry_run));
        println!("{}", Value::Object(out));
    } else {
        let args: Vec<(&str, String)> = counts.iter().map(|(k, n)| (*k, n.to_string())).collect();
        let key = if req.dry_run {
            "cli.ingest_dry"
        } else {
            "cli.ingest_done"
        };
        println!("{}", t(lang, key, &args));
    }
    u8::from(failed > 0)
}

/// The text around the first word of the query found in the page, on one line.
fn snippet(text: &str, query: &str) -> String {
    let flat: Vec<char> = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let hay: Vec<char> = flat.iter().copied().map(lower).collect();
    let at = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2)
        .find_map(|w| {
            let needle: Vec<char> = w.chars().map(lower).collect();
            hay.windows(needle.len()).position(|win| win == needle)
        })
        .unwrap_or(0);
    let start = at.saturating_sub(60);
    let end = flat.len().min(start + 200);
    flat[start..end].iter().collect()
}

/// Searches a collection filled by `ingest` and cites file and page.
pub(crate) fn search(
    rt: &tokio::runtime::Runtime,
    client: &mut Client,
    lang: Lang,
    req: &Request,
) -> u8 {
    let mode = req.mode.as_deref().unwrap_or("hybrid").to_ascii_uppercase();
    let [coll, query] = req.positional.as_slice() else {
        eprintln!("{}", t(lang, "cli.search_usage", &[]));
        return 2;
    };
    if !valid_name(coll) || !["LEXICAL", "HYBRID", "VECTOR"].contains(&mode.as_str()) {
        eprintln!("{}", t(lang, "cli.search_usage", &[]));
        return 2;
    }
    let mut s = Session { rt, client };
    let found = s.run(
        &format!(
            "FIND IN {coll} WHERE NOTE NEAR $q USING {mode} RETURN DOC.source.name, DOC.page, SCORE, NOTE LIMIT {}",
            req.limit.unwrap_or(5)
        ),
        json!({ "q": query }),
    );
    let r = match found {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    for row in &r.rows {
        let file = row["DOC.source.name"].as_str().unwrap_or("?");
        let text = snippet(row["NOTE"].as_str().unwrap_or_default(), query);
        if req.json {
            println!(
                "{}",
                json!({"file": file, "page": row["DOC.page"], "score": row["SCORE"], "snippet": text})
            );
        } else {
            println!("{file}:{}  ({})\n  {text}", row["DOC.page"], row["SCORE"]);
        }
    }
    if r.rows.is_empty() && !req.json {
        println!("{}", t(lang, "cli.search_none", &[]));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-ing-001 @fr FR-101 @type UNIT
    #[test]
    fn only_server_names_reach_the_statement_text() {
        for bad in ["", "1a", "a b", "a;DROP", "a-b", "café", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(valid_name("docs_2026") && valid_name("_x"));
    }

    // @id TEST-UNIT-ing-002 @fr FR-101 @type UNIT
    #[test]
    fn the_snippet_shows_the_surroundings_of_the_first_matching_word() {
        let text = format!(
            "{}\nO Orçamento foi aprovado.\n{}",
            "x ".repeat(200),
            "y ".repeat(200)
        );
        let s = snippet(&text, "o orçamento");
        assert!(s.contains("Orçamento foi aprovado"), "{s}");
        assert!(s.chars().count() <= 200 && !s.contains('\n'));
        assert_eq!(snippet("curto", "nada"), "curto");
    }
}
