// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldb ingest` and `4alldb search` (FR-101): one record per page, so that a search result
//! cites the file and the page. Text comes from local tools; every value travels as a parameter.

use fouralldb_client::{Client, ClientError, LocalFiles, QueryOptions, Response};
use fouralldb_core::i18n::{Lang, t};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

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
/// Version of the ingest pipeline; a change reopens records from older versions (FR-121).
const PIPELINE_VERSION: u64 = 2;
/// A page of a multi-page document with fewer letters than this after cleaning is not indexed.
const MIN_PAGE_LETTERS: usize = 20;
/// A repeated line must appear in this many pages (and at least 30%) to be boilerplate.
const BOILERPLATE_MIN_PAGES: usize = 3;
const BOILERPLATE_RATIO_PCT: usize = 30;
/// Replacement-character share above which a page is flagged as suspicious (mojibake).
const REPLACEMENT_LIMIT: f64 = 0.05;

/// How aggressively `ingest` cleans text before indexing (FR-122).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Clean {
    /// Remove repeated headers/footers, page numbers, rights lines and PII watermarks.
    #[default]
    Boilerplate,
    /// Keep the extracted text as is (legacy behavior).
    None,
}

impl Clean {
    /// Parses `none | boilerplate`.
    pub(crate) fn parse(v: &str) -> Result<Clean, String> {
        match v.to_ascii_lowercase().as_str() {
            "none" => Ok(Clean::None),
            "boilerplate" => Ok(Clean::Boilerplate),
            _ => Err(format!("--clean={v}: use none|boilerplate")),
        }
    }
}

/// What `ingest` does with exact content duplicates (FR-123).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dedup {
    /// Keep every file; do not even report duplicates (legacy behavior).
    Off,
    /// Insert everything and report duplicates.
    #[default]
    Report,
    /// Skip exact duplicates and register them as aliases of the canonical record.
    Skip,
}

impl Dedup {
    /// Parses `off | report | skip`.
    pub(crate) fn parse(v: &str) -> Result<Dedup, String> {
        match v.to_ascii_lowercase().as_str() {
            "off" => Ok(Dedup::Off),
            "report" => Ok(Dedup::Report),
            "skip" => Ok(Dedup::Skip),
            _ => Err(format!("--dedup={v}: use off|report|skip")),
        }
    }
}

/// What `ingest` and `search` were asked to do.
#[derive(Debug, Default)]
pub(crate) struct Request {
    pub collection: Option<String>,
    pub dry_run: bool,
    pub ocr: bool,
    pub no_binary: bool,
    pub quiet: bool,
    pub strict: bool,
    pub repair: bool,
    pub clean: Clean,
    pub dedup: Dedup,
    pub mode: Option<String>,
    pub limit: Option<u64>,
    /// The folder of `ingest`; the collection and the query of `search`.
    pub positional: Vec<String>,
    pub json: bool,
    /// `--codebase <repo>`: structured codebase ingest (ADR-0049).
    pub codebase: Option<String>,
    /// `--full`: reindex every file instead of only the delta.
    pub full: bool,
    /// `--since <rev>`: base revision for the delta.
    pub since: Option<String>,
    /// Selected database (enterprise); None uses the prefixed collections in default.
    pub database: Option<String>,
}

#[derive(Debug)]
struct Page {
    number: usize,
    text: String,
    ocr: bool,
}

/// What cleaning did to one file.
#[derive(Debug, Default)]
struct CleanStats {
    removed_lines: usize,
    pii_lines: usize,
    skipped_pages: Vec<usize>,
}

/// What became of one file.
enum Done {
    Inserted {
        records: usize,
        textless: bool,
        duplicates_exact: usize,
        duplicates_near: usize,
        boilerplate_removed: usize,
        quarantined: usize,
        retried: bool,
    },
    Skipped,
    Aliased {
        added: bool,
    },
    NearSkipped {
        added: bool,
    },
}

/// A document seen in this run, for near-duplicate reporting and `--dedup=skip`.
struct RunDoc {
    doc_hash: String,
    shingles: HashSet<u64>,
}

/// Documents of the current run (bounded by the folder).
#[derive(Default)]
struct RunState {
    docs: Vec<RunDoc>,
}

const NEAR_SHINGLE: usize = 5;
const NEAR_MIN_SHINGLES: usize = 10;
const NEAR_MAX_TOKENS: usize = 10_000;
const NEAR_SIMILARITY: f64 = 0.5;

fn near_shingles(pages: &[Page]) -> HashSet<u64> {
    let mut tokens: Vec<String> = Vec::new();
    for page in pages {
        let canon = canonical_text(&page.text);
        tokens.extend(canon.split_whitespace().map(str::to_owned));
        if tokens.len() >= NEAR_MAX_TOKENS {
            break;
        }
    }
    tokens.truncate(NEAR_MAX_TOKENS);
    if tokens.len() < NEAR_SHINGLE + NEAR_MIN_SHINGLES - 1 {
        return HashSet::new();
    }
    let mut out = HashSet::new();
    for window in tokens.windows(NEAR_SHINGLE) {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for w in window {
            for b in w.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out.insert(h);
    }
    out
}

impl RunState {
    /// Most similar earlier document in this run (different canonical text), with its score.
    fn near(&self, doc_hash: &str, shingles: &HashSet<u64>) -> Option<(&str, f64)> {
        if shingles.len() < NEAR_MIN_SHINGLES {
            return None;
        }
        let mut best: Option<(&str, f64)> = None;
        for doc in &self.docs {
            if doc.doc_hash == doc_hash || doc.shingles.len() < NEAR_MIN_SHINGLES {
                continue;
            }
            let shared = shingles.intersection(&doc.shingles).count();
            let score =
                shared as f64 / (shingles.len() + doc.shingles.len() - shared).max(1) as f64;
            if score >= NEAR_SIMILARITY && best.is_none_or(|(_, b)| score > b) {
                best = Some((&doc.doc_hash, score));
            }
        }
        best
    }

    fn add(&mut self, doc_hash: String, shingles: HashSet<u64>) {
        if !shingles.is_empty() {
            self.docs.push(RunDoc { doc_hash, shingles });
        }
    }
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

/// How one file ended, for the progress line.
enum FileEnd {
    Inserted { records: usize, textless: bool },
    Skipped,
    Failed,
}

/// Progress on stderr: a single updating line on a terminal, one line per file otherwise.
/// Nothing is printed when `--quiet` is given; stdout stays free for the final summary.
struct Progress {
    lang: Lang,
    enabled: bool,
    tty: bool,
    total: usize,
    done: usize,
    index: usize,
    name: String,
    last: Instant,
    line_len: usize,
}

impl Progress {
    fn new(lang: Lang, enabled: bool, total: usize, collection: &str) -> Self {
        let progress = Progress {
            lang,
            enabled,
            tty: std::io::stderr().is_terminal(),
            total,
            done: 0,
            index: 0,
            name: String::new(),
            last: Instant::now(),
            line_len: 0,
        };
        if enabled {
            eprintln!(
                "{}",
                t(
                    lang,
                    "cli.ingest_start",
                    &[
                        ("files", total.to_string()),
                        ("collection", collection.to_owned()),
                    ]
                )
            );
        }
        progress
    }

    fn bar(&self, fraction: f64) -> (usize, String) {
        let pct = (fraction.clamp(0.0, 1.0) * 100.0).floor() as usize;
        let width = 24;
        let filled = pct * width / 100;
        let bar = format!("{}{}", "#".repeat(filled), "-".repeat(width - filled));
        (pct, bar)
    }

    fn overall(&self, fraction: f64) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 + fraction.clamp(0.0, 1.0)) / self.total as f64
        }
    }

    fn args(&self, pct: usize, bar: String) -> Vec<(&'static str, String)> {
        vec![
            ("bar", bar),
            ("percent", pct.to_string()),
            ("index", (self.done + 1).to_string()),
            ("total", self.total.to_string()),
            ("name", self.name.clone()),
        ]
    }

    fn draw(&mut self, fraction: f64, pages: Option<(usize, usize)>) {
        if !self.enabled || !self.tty {
            return;
        }
        let (pct, bar) = self.bar(self.overall(fraction));
        let msg = match pages {
            Some((page, total_pages)) => {
                let mut args = self.args(pct, bar);
                args.push(("page", page.to_string()));
                args.push(("pages", total_pages.to_string()));
                t(self.lang, "cli.ingest_progress_pages", &args)
            }
            None => t(self.lang, "cli.ingest_progress", &self.args(pct, bar)),
        };
        let width = msg.chars().count();
        let pad = self.line_len.saturating_sub(width);
        eprint!("\r{msg}{}", " ".repeat(pad));
        let _ = std::io::stderr().flush();
        self.line_len = width;
        self.last = Instant::now();
    }

    fn file_start(&mut self, index: usize, name: &str) {
        self.index = index;
        self.name = name.to_owned();
        if !self.enabled {
            return;
        }
        if self.tty {
            self.draw(0.0, None);
        } else {
            let (pct, bar) = self.bar(self.overall(0.0));
            eprintln!(
                "{}",
                t(self.lang, "cli.ingest_progress", &self.args(pct, bar))
            );
        }
    }

    fn file_pages(&mut self, done: usize, total: usize) {
        if !self.enabled || !self.tty {
            return;
        }
        if self.last.elapsed() < Duration::from_millis(100) && done < total {
            return;
        }
        let fraction = if total == 0 {
            1.0
        } else {
            done as f64 / total as f64
        };
        self.draw(fraction, Some((done, total)));
    }

    fn file_end(&mut self, end: FileEnd) {
        if !self.enabled {
            self.done += 1;
            return;
        }
        let (pct, bar) = self.bar(self.overall(1.0));
        let args = self.args(pct, bar);
        let msg = match end {
            FileEnd::Inserted { records, textless } => {
                let note = if textless {
                    t(self.lang, "cli.ingest_no_text", &[])
                } else {
                    String::new()
                };
                let mut args = args;
                args.push(("records", records.to_string()));
                args.push(("note", note));
                t(self.lang, "cli.ingest_file_done", &args)
            }
            FileEnd::Skipped => t(self.lang, "cli.ingest_file_skipped", &args),
            FileEnd::Failed => t(self.lang, "cli.ingest_file_failed", &args),
        };
        if self.tty {
            let width = msg.chars().count();
            let pad = self.line_len.saturating_sub(width);
            eprint!("\r{msg}{}", " ".repeat(pad));
            eprintln!();
            let _ = std::io::stderr().flush();
            self.line_len = 0;
        } else {
            eprintln!("{msg}");
        }
        self.done += 1;
    }

    fn finish(&mut self) {
        if self.enabled && self.tty && self.line_len > 0 {
            eprintln!();
            let _ = std::io::stderr().flush();
            self.line_len = 0;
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

/// Removes data URIs and `;base64,` payloads (images embedded in markdown, FR-121). Only
/// base64-looking runs are skipped; ordinary prose stays intact.
fn strip_base64(s: &str) -> String {
    let b = s.as_bytes();
    let is_b64 = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=');
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with("data:")
            && let Some(off) = rest.find(";base64,").filter(|off| *off < 256)
        {
            i += off + ";base64,".len();
            while i < b.len() && (is_b64(b[i]) || matches!(b[i], b'\n' | b'\r' | b' ')) {
                i += 1;
            }
            continue;
        }
        if rest.starts_with(";base64,") {
            i += ";base64,".len();
            while i < b.len() && (is_b64(b[i]) || matches!(b[i], b'\n' | b'\r' | b' ')) {
                i += 1;
            }
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn expand_ligatures(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{FB05}' => out.push_str("st"),
            '\u{FB06}' => out.push_str("st"),
            _ => out.push(c),
        }
    }
    out
}

/// Display normalization (FR-121): NFC, ligatures expanded, controls and zero-width characters
/// removed, line-end hyphenation joined, whitespace collapsed per line.
fn normalize_display(raw: &str) -> String {
    let stripped = strip_base64(raw);
    let nfc: String = stripped.nfc().collect();
    let mut clean = String::with_capacity(nfc.len());
    for c in nfc.chars() {
        match c {
            '\u{00AD}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' => {}
            '\r' => {}
            c if c.is_control() && c != '\n' && c != '\t' => clean.push(' '),
            c => clean.push(c),
        }
    }
    let expanded = expand_ligatures(&clean);
    let mut lines: Vec<String> = Vec::new();
    for line in expanded.split('\n') {
        let t: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(prev) = lines.last_mut()
            && prev.ends_with('-')
            && prev.chars().rev().nth(1).is_some_and(char::is_alphabetic)
            && t.chars().next().is_some_and(char::is_alphabetic)
        {
            prev.pop();
            prev.push_str(&t);
            continue;
        }
        if !t.is_empty() {
            lines.push(t);
        }
    }
    lines.join("\n")
}

/// Canonical form used for fingerprints and comparisons (FR-121): compatibility decomposition
/// (NFKC), accents removed, lower case, alphanumerics and single spaces only.
fn canonical_text(text: &str) -> String {
    let compat: String = text.nfkc().collect();
    let mut out = String::with_capacity(compat.len());
    let mut space = false;
    for c in compat.nfd().filter(|c| !is_combining_mark(*c)) {
        for lc in c.to_lowercase() {
            if lc.is_alphanumeric() {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(lc);
            } else {
                space = true;
            }
        }
    }
    out
}

fn text_hash(text: &str) -> String {
    blake3::hash(canonical_text(text).as_bytes())
        .to_hex()
        .to_string()
}

fn doc_hash(pages: &[Page]) -> Option<String> {
    let mut hasher = blake3::Hasher::new();
    let mut seen = false;
    for page in pages {
        if page.text.trim().is_empty() {
            continue;
        }
        seen = true;
        hasher.update(canonical_text(&page.text).as_bytes());
        hasher.update(b"\n");
    }
    seen.then(|| hasher.finalize().to_hex().to_string())
}

fn replacement_ratio(text: &str) -> f64 {
    let total = text.chars().count();
    if total == 0 {
        return 0.0;
    }
    let bad = text.chars().filter(|c| *c == '\u{FFFD}').count();
    bad as f64 / total as f64
}

fn is_page_number(line: &str) -> bool {
    let l = line
        .trim()
        .to_lowercase()
        .trim_matches(|c: char| {
            matches!(
                c,
                '-' | '–' | '—' | '[' | ']' | '(' | ')' | '.' | ' ' | '\t'
            )
        })
        .to_owned();
    let words: Vec<&str> = l.split_whitespace().collect();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match words.as_slice() {
        [n] => digits(n),
        ["page", n] | ["p.", n] | ["pág", n] | ["página", n] | ["pagina", n] => digits(n),
        ["page", n, "of", m]
        | ["página", n, "de", m]
        | ["pagina", n, "de", m]
        | ["page", n, "/", m] => digits(n) && digits(m),
        _ => false,
    }
}

fn has_email(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || "'\"()[]{}<>,;".contains(c))
        .any(|w| {
            let w = w.trim_matches(|c: char| {
                matches!(c, '.' | ',' | ';' | ':' | ')' | '(' | '"' | '\'')
            });
            !w.is_empty()
                && w.len() <= 120
                && w.split_once('@').is_some_and(|(a, b)| {
                    !a.is_empty()
                        && b.contains('.')
                        && !b.starts_with('.')
                        && !b.ends_with('.')
                        && !b.contains('@')
                })
        })
}

fn is_rights_line(line: &str) -> bool {
    if line.contains('©') {
        return true;
    }
    let l = canonical_text(line);
    l.contains("copyright")
        || l.contains("all rights reserved")
        || l.contains("todos os direitos reservados")
}

fn is_pii_watermark(line: &str) -> bool {
    if has_email(line) {
        return true;
    }
    let l = canonical_text(line);
    l.contains("licensed to")
        || l.contains("licenciado para")
        || l.contains("licenca para")
        || l.contains("watermark")
}

fn code_like(line: &str) -> bool {
    let t = line.trim();
    t.contains('{')
        || t.contains('}')
        || t.contains("=>")
        || t.contains("fn ")
        || t.contains("def ")
        || t.contains("function ")
        || t.contains("class ")
        || t.ends_with(';')
        || t.contains("==")
}

fn line_key(line: &str) -> String {
    let canon = canonical_text(line);
    if canon.len() > 160 {
        return String::new();
    }
    let mut key = String::with_capacity(canon.len());
    for c in canon.chars() {
        key.push(if c.is_ascii_digit() { '#' } else { c });
    }
    key
}

/// Removes repeated headers/footers, page numbers, rights lines and PII watermark lines
/// (FR-122). Returns what was removed; values are never logged.
fn clean_pages(pages: &mut Vec<Page>, mode: Clean) -> CleanStats {
    let mut stats = CleanStats::default();
    if mode == Clean::None || pages.is_empty() {
        return stats;
    }
    let total = pages.len();
    let plines: Vec<Vec<String>> = pages
        .iter()
        .map(|p| {
            p.text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .collect();
    let mut freq: HashMap<String, usize> = HashMap::new();
    let mut header_footer: HashMap<String, usize> = HashMap::new();
    for lines in &plines {
        let mut seen: HashSet<String> = HashSet::new();
        let n = lines.len();
        let mut hseen: HashSet<String> = HashSet::new();
        for (i, line) in lines.iter().enumerate() {
            let key = line_key(line);
            if key.is_empty() {
                continue;
            }
            if seen.insert(key.clone()) {
                *freq.entry(key.clone()).or_default() += 1;
            }
            if (i < 3 || n.saturating_sub(i) <= 3) && hseen.insert(key.clone()) {
                *header_footer.entry(key).or_default() += 1;
            }
        }
    }
    let mut boilerplate: HashSet<String> = HashSet::new();
    for (key, &count) in &freq {
        if count >= BOILERPLATE_MIN_PAGES
            && count * 100 >= total.max(1) * BOILERPLATE_RATIO_PCT
            && header_footer.get(key).copied().unwrap_or(0) * 2 >= count
        {
            boilerplate.insert(key.clone());
        }
    }
    let pages_before = pages.len();
    let mut skipped = HashSet::new();
    for (pi, page) in pages.iter_mut().enumerate() {
        let lines = &plines[pi];
        let mut kept: Vec<String> = Vec::new();
        for line in lines {
            let key = line_key(line);
            let pii = is_pii_watermark(line);
            let remove = if is_page_number(line) || is_rights_line(line) {
                true
            } else if pii {
                stats.pii_lines += 1;
                true
            } else {
                !key.is_empty() && boilerplate.contains(&key) && !code_like(line)
            };
            if remove {
                stats.removed_lines += 1;
            } else {
                kept.push(line.clone());
            }
        }
        page.text = kept.join("\n");
        let letters_now = page.text.chars().filter(|c| c.is_alphanumeric()).count();
        let empty = page.text.trim().is_empty();
        let short = letters_now < MIN_PAGE_LETTERS;
        let noisy = replacement_ratio(&page.text) > REPLACEMENT_LIMIT;
        if empty || short || noisy {
            skipped.insert(pi);
            stats.skipped_pages.push(page.number);
        }
    }
    let mut idx = 0usize;
    pages.retain(|_| {
        let keep = !skipped.contains(&idx);
        idx += 1;
        keep
    });
    let _ = pages_before;
    stats.skipped_pages.sort_unstable();
    stats.skipped_pages.dedup();
    stats
}

/// Regular files under `dir`, sorted, and how many other entries were left out. Hidden entries
/// and symbolic links are not followed. PDF, TXT and MD files give text pages; any other file is
/// kept as one record with its original binary.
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
        } else if kind.is_file() && path.to_str().is_some() {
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

/// Splits a long text into segments at markdown headings or near the note limit, so every
/// segment has its own page number (FR-121).
fn split_segments(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        let is_heading = line.trim_start().starts_with('#');
        if is_heading && !cur.trim().is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    let mut out = Vec::new();
    for part in parts {
        let mut rest = part.trim();
        while !rest.is_empty() {
            if rest.len() <= NOTE_LIMIT {
                out.push(rest.to_owned());
                break;
            }
            let mut cut = NOTE_LIMIT;
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            if let Some(pos) = rest[..cut].rfind('\n')
                && pos > cut / 2
            {
                cut = pos;
            }
            let (head, tail) = rest.split_at(cut);
            let head = head.trim();
            if !head.is_empty() {
                out.push(head.to_owned());
            }
            rest = tail.trim_start();
        }
    }
    out
}

/// Appends the text of one PDF page, splitting past the note limit (continuation chunks keep
/// the same page number so citations point to the right page).
fn push_pdf_page(number: usize, text: &str, ocr: bool, out: &mut Vec<Page>) {
    let mut rest = text.trim();
    while !rest.is_empty() {
        if letters(rest) == 0 {
            break;
        }
        let mut cut = rest.len().min(NOTE_LIMIT);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        out.push(Page {
            number,
            text: head.to_owned(),
            ocr,
        });
        rest = tail.trim_start();
    }
}

/// The pages of a file that hold text, and how many pages it has. Other formats have no text
/// extraction here: they become one record with the file name and the original binary.
fn read_pages(lang: Lang, path: &Path, with_ocr: bool) -> Result<(Vec<Page>, usize), Failure> {
    let ext = extension(path);
    if !matches!(ext.as_str(), "pdf" | "txt" | "md") {
        return Ok((Vec::new(), 1));
    }
    if ext == "pdf" {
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
        let mut raw: Vec<String> = out.split('\u{c}').map(str::to_owned).collect();
        if raw.len() > 1 {
            raw.pop();
        }
        let total = raw.len();
        let mut pages = Vec::new();
        for (i, text) in raw.into_iter().enumerate() {
            let number = i + 1;
            let (mut text, mut scanned) = (text, false);
            if with_ocr && letters(&text) < SCANNED_BELOW {
                (text, scanned) = (ocr(lang, path, number)?, true);
            }
            let text = normalize_display(&text);
            push_pdf_page(number, &text, scanned, &mut pages);
        }
        return Ok((pages, total));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(TEXT_LIMIT).read_to_end(&mut bytes))
        .map_err(|e| Failure::File(e.to_string()))?;
    let text = normalize_display(&String::from_utf8_lossy(&bytes));
    let segments = split_segments(&text);
    let total = segments.len();
    let pages = segments
        .into_iter()
        .enumerate()
        .map(|(i, text)| Page {
            number: i + 1,
            text,
            ocr: false,
        })
        .collect();
    Ok((pages, total))
}

/// What a complete load of one file's bytes left in the collection.
#[derive(Debug, Default)]
struct Stored {
    count: u64,
    want: u64,
    version: u64,
    mode: String,
}

/// How many records of this content are stored, how many there should be, and which pipeline
/// wrote them.
fn stored(s: &mut Session<'_>, coll: &str, hash: &str) -> Result<Stored, ClientError> {
    let r = s.run(
        &format!(
            "FIND IN {coll} WHERE DOC.source.hash = $h RETURN DOC.records, DOC.ingest.version, DOC.ingest.mode LIMIT 1"
        ),
        json!({ "h": hash }),
    )?;
    let row = r.rows.first();
    Ok(Stored {
        count: r.done["counts"]["matched"].as_u64().unwrap_or(0),
        want: row.and_then(|row| row["DOC.records"].as_u64()).unwrap_or(0),
        version: row
            .and_then(|row| row["DOC.ingest.version"].as_u64())
            .unwrap_or(0),
        mode: row
            .and_then(|row| row["DOC.ingest.mode"].as_str())
            .unwrap_or_default()
            .to_owned(),
    })
}

fn delete(s: &mut Session<'_>, coll: &str, cond: &str, params: Value) -> Result<(), ClientError> {
    s.run(
        &format!("DELETE FROM {coll} WHERE {cond} MAX 1000000"),
        params,
    )?;
    Ok(())
}

fn is_missing_coll(e: &ClientError) -> bool {
    e.code() == Some("4QL-COLL-NOT-FOUND")
}

/// Existing document with the same canonical text (different bytes).
struct Canonical {
    id: String,
    aliases: Value,
}

fn find_canonical(
    s: &mut Session<'_>,
    coll: &str,
    doc_hash: &str,
    own_hash: &str,
) -> Result<Option<Canonical>, ClientError> {
    let r = s.run(
        &format!(
            "FIND IN {coll} WHERE DOC.ingest.doc_hash = $h AND DOC.source.hash != $own RETURN id, DOC.source.aliases LIMIT 1"
        ),
        json!({ "h": doc_hash, "own": own_hash }),
    )?;
    Ok(r.rows.first().map(|row| Canonical {
        id: row["id"].as_str().unwrap_or_default().to_owned(),
        aliases: row["DOC.source.aliases"].clone(),
    }))
}

fn page_exists(s: &mut Session<'_>, coll: &str, hash: &str) -> Result<bool, ClientError> {
    let r = s.run(
        &format!("FIND IN {coll} WHERE DOC.ingest.text_hash = $h RETURN ID LIMIT 1"),
        json!({ "h": hash }),
    )?;
    Ok(!r.rows.is_empty())
}

fn add_alias(
    s: &mut Session<'_>,
    coll: &str,
    canonical: &Canonical,
    entry: &Value,
) -> Result<bool, ClientError> {
    let mut list: Vec<Value> = canonical.aliases.as_array().cloned().unwrap_or_default();
    let already = list.iter().any(|a| a["hash"] == entry["hash"]);
    if already {
        return Ok(false);
    }
    list.push(entry.clone());
    s.run(
        &format!("UPDATE {coll} ID $id SET DOC.source.aliases = $a"),
        json!({ "id": canonical.id, "a": Value::Array(list) }),
    )?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn ingest_file(
    s: &mut Session<'_>,
    lang: Lang,
    req: &Request,
    coll: &str,
    path: &Path,
    progress: &mut Progress,
    run: &mut RunState,
) -> Result<Done, Failure> {
    let io = |e: std::io::Error| Failure::File(e.to_string());
    let hash = hash_file(path).map_err(io)?;
    let full = path.to_str().unwrap_or_default();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let ext = extension(path);
    let text_kind = matches!(ext.as_str(), "pdf" | "txt" | "md");
    let with_ocr = req.ocr
        || req
            .mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("ocr"));

    let info = match stored(s, coll, &hash) {
        Ok(v) => v,
        Err(e) if req.dry_run && is_missing_coll(&e) => Stored::default(),
        Err(e) => return Err(e.into()),
    };
    let complete = info.count > 0 && info.count == info.want && info.version == PIPELINE_VERSION;
    let needs_retry = info.mode == "binary" && ext == "pdf" && (req.repair || with_ocr);
    if complete && !needs_retry {
        return Ok(Done::Skipped);
    }
    let retried = info.count > 0;

    let (mut pages, total_pages) = read_pages(lang, path, with_ocr)?;
    let stats = clean_pages(&mut pages, req.clean);
    let quarantined = usize::from(stats.pii_lines > 0);
    if req.strict && stats.pii_lines > 0 {
        return Err(Failure::File(t(lang, "cli.ingest_suspicious", &[])));
    }
    let textless = pages.is_empty();
    if textless {
        // The file is kept and found by its name; there is no text to index.
        pages.push(Page {
            number: 1,
            text: name.to_owned(),
            ocr: false,
        });
    }
    let doc_hash = if textless { None } else { doc_hash(&pages) };
    let shingles = if textless {
        HashSet::new()
    } else {
        near_shingles(&pages)
    };
    let extractor = if textless || !text_kind {
        "binary"
    } else if ext == "pdf" {
        "pdftotext"
    } else {
        "text"
    };

    let mut duplicates_exact = 0usize;
    let mut duplicates_near = 0usize;
    let mut near_canonical: Option<String> = None;
    if req.dedup != Dedup::Off
        && let Some(dh) = &doc_hash
        && let Some((canon, _score)) = run.near(dh, &shingles)
    {
        duplicates_near += 1;
        near_canonical = Some(canon.to_owned());
    }
    // Document-level exact duplicate: same canonical text in another format or path.
    if req.dedup != Dedup::Off
        && let Some(dh) = &doc_hash
    {
        let canonical = match find_canonical(s, coll, dh, &hash) {
            Ok(v) => v,
            Err(e) if req.dry_run && is_missing_coll(&e) => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(canonical) = canonical {
            duplicates_exact += 1;
            if req.dedup == Dedup::Skip {
                let entry = json!({
                    "name": name,
                    "path": full,
                    "hash": hash,
                    "format": ext,
                });
                let added = if req.dry_run {
                    !canonical
                        .aliases
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x["hash"] == entry["hash"]))
                } else {
                    add_alias(s, coll, &canonical, &entry)?
                };
                return Ok(Done::Aliased { added });
            }
        }
    }

    if req.dedup == Dedup::Skip
        && let Some(canon) = &near_canonical
        && !req.dry_run
    {
        let canonical = find_canonical(s, coll, canon, &hash)?;
        if let Some(canonical) = canonical {
            let entry = json!({
                "name": name,
                "path": full,
                "hash": hash,
                "format": ext,
                "near": true,
            });
            let added = add_alias(s, coll, &canonical, &entry)?;
            return Ok(Done::NearSkipped { added });
        }
    }
    // Inventory pages: drop exact duplicate pages (within the file and, in `skip`, the collection).
    let mut skipped_pages = stats.skipped_pages.clone();
    let mut inventory: Vec<(Page, String)> = Vec::new();
    if req.dedup != Dedup::Off {
        let mut seen: HashSet<String> = HashSet::new();
        for page in pages {
            let placeholder = textless;
            let th = if placeholder {
                String::new()
            } else {
                text_hash(&page.text)
            };
            let mut duplicate = false;
            if !placeholder && !seen.insert(th.clone()) {
                duplicate = true;
            }
            if !placeholder && !duplicate && req.dedup == Dedup::Skip && !req.dry_run {
                match page_exists(s, coll, &th) {
                    Ok(true) => duplicate = true,
                    Ok(false) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            if duplicate {
                duplicates_exact += 1;
                skipped_pages.push(page.number);
                continue;
            }
            inventory.push((page, th));
        }
    } else {
        for page in pages {
            let th = if textless {
                String::new()
            } else {
                text_hash(&page.text)
            };
            inventory.push((page, th));
        }
    }
    if inventory.is_empty() {
        // Every page was a duplicate of another page in the collection: keep one record.
        let page = Page {
            number: 1,
            text: name.to_owned(),
            ocr: false,
        };
        inventory.push((page, String::new()));
        duplicates_exact = duplicates_exact.saturating_sub(1);
    }
    skipped_pages.sort_unstable();
    skipped_pages.dedup();

    if req.dry_run {
        if let Some(dh) = &doc_hash {
            run.add(dh.clone(), shingles.clone());
        }
        return Ok(Done::Inserted {
            records: inventory.len(),
            textless,
            duplicates_exact,
            duplicates_near,
            boilerplate_removed: stats.removed_lines,
            quarantined,
            retried,
        });
    }
    if info.count > 0 {
        // An interrupted load or an older pipeline: start this content again.
        delete(s, coll, "DOC.source.hash = $h", json!({ "h": hash }))?;
    }
    let graph = "SET self:Page MERGE (d:Document {hash: $h}) CREATE (self)-[:PAGE_OF]->(d)";
    let records = inventory.len();
    let mut next = 0;
    while next < records {
        let mut params = Map::new();
        params.insert("h".into(), json!(hash));
        params.insert("g".into(), json!(graph));
        let (mut parts, mut bytes) = (Vec::new(), 0);
        while next < records && parts.len() < BATCH_RECORDS && bytes < BATCH_BYTES {
            let (page, th) = &inventory[next];
            let letters_now = page.text.chars().filter(|c| c.is_alphanumeric()).count();
            let ratio = (replacement_ratio(&page.text) * 1000.0).round() / 1000.0;
            let suspicious =
                ratio > REPLACEMENT_LIMIT || (!textless && letters_now < MIN_PAGE_LETTERS);
            let mode = if textless {
                "binary"
            } else if page.ocr {
                "ocr"
            } else {
                "text"
            };
            let mut ingest = json!({
                "version": PIPELINE_VERSION,
                "extractor": extractor,
                "mode": mode,
                "quality": {
                    "letters": letters_now,
                    "replacement_ratio": ratio,
                    "suspicious": suspicious,
                    "no_text": textless,
                },
            });
            if !th.is_empty() {
                ingest["text_hash"] = json!(th);
            }
            if next == 0 {
                if let Some(dh) = &doc_hash {
                    ingest["doc_hash"] = json!(dh);
                }
                ingest["pages_total"] = json!(total_pages);
                ingest["pages_indexed"] = json!(records);
                ingest["boilerplate_removed"] = json!(stats.removed_lines);
                if !skipped_pages.is_empty() {
                    ingest["skipped_pages"] = json!(skipped_pages);
                }
            }
            let mut doc = json!({
                "source": {"name": name, "path": full, "hash": hash, "raw_hash": hash},
                "page": page.number,
                "pages": total_pages.max(1),
                "records": records,
                "ingest": ingest,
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
        progress.file_pages(next, records);
    }
    // Only now that the new content is in: drop what this path held before.
    delete(
        s,
        coll,
        "DOC.source.path = $p AND DOC.source.hash != $h",
        json!({ "p": full, "h": hash }),
    )?;
    if let Some(dh) = &doc_hash {
        run.add(dh.clone(), shingles);
    }
    Ok(Done::Inserted {
        records,
        textless,
        duplicates_exact,
        duplicates_near,
        boilerplate_removed: stats.removed_lines,
        quarantined,
        retried,
    })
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
    if let Some(m) = &req.mode
        && !["none", "ocr"].contains(&m.to_ascii_lowercase().as_str())
    {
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
            for path in ["source.hash", "ingest.doc_hash", "ingest.text_hash"] {
                match s.run(&format!("CREATE INDEX ON {coll} ({path})"), json!({})) {
                    Err(e) if e.code() != Some("4QL-INDEX-EXISTS") => return Err(e),
                    _ => {}
                }
            }
            Ok(())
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
        mut duplicates_exact,
        mut duplicates_near,
        mut aliases,
        mut boilerplate_removed,
        mut quarantined,
        mut retried,
    ] = [0usize; 11];
    let mut run = RunState::default();
    let mut progress = Progress::new(lang, !req.quiet, files.len(), coll);
    for (i, path) in files.iter().enumerate() {
        if req.limit.is_some_and(|n| records >= n as usize) {
            break;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        progress.file_start(i + 1, name);
        let done = ingest_file(&mut s, lang, req, coll, path, &mut progress, &mut run);
        match done {
            Ok(Done::Skipped) => {
                skipped += 1;
                progress.file_end(FileEnd::Skipped);
            }
            Ok(Done::Aliased { added }) => {
                duplicates_exact += 1;
                aliases += usize::from(added);
                progress.file_end(FileEnd::Skipped);
            }
            Ok(Done::NearSkipped { added }) => {
                duplicates_near += 1;
                aliases += usize::from(added);
                progress.file_end(FileEnd::Skipped);
            }
            Ok(Done::Inserted {
                records: n,
                textless: empty,
                duplicates_exact: dup,
                duplicates_near: near,
                boilerplate_removed: clean,
                quarantined: quaran,
                retried: retry,
            }) => {
                inserted += 1;
                records += n;
                textless += usize::from(empty);
                duplicates_exact += dup;
                duplicates_near += near;
                boilerplate_removed += clean;
                quarantined += quaran;
                retried += usize::from(retry);
                if req.dry_run && !req.quiet {
                    eprintln!("{}", path.display());
                }
                progress.file_end(FileEnd::Inserted {
                    records: n,
                    textless: empty,
                });
            }
            Err(Failure::File(m)) => {
                failed += 1;
                progress.file_end(FileEnd::Failed);
                eprintln!("{}: {m}", path.display());
            }
            Err(Failure::Run(m)) => {
                progress.finish();
                eprintln!("{m}");
                return 2;
            }
        }
    }
    progress.finish();
    let counts = [
        ("files", inserted),
        ("records", records),
        ("skipped", skipped),
        ("duplicates_exact", duplicates_exact),
        ("duplicates_near", duplicates_near),
        ("aliases", aliases),
        ("boilerplate_removed", boilerplate_removed),
        ("quarantined", quarantined),
        ("textless", textless),
        ("retried", retried),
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

    // @id TEST-UNIT-ing-003 @fr FR-121 @type UNIT
    #[test]
    fn display_and_canonical_text_are_stable_and_versioned() {
        let raw = "  ﬁnance  \u{00AD}re\r\nPort-\nfolio\tétudes  ";
        let shown = normalize_display(raw);
        assert!(shown.contains("finance"), "{shown}");
        assert!(shown.contains("Portfolio"), "{shown}");
        assert!(shown.contains("études"), "{shown}");
        assert!(!shown.contains('\u{00AD}') && !shown.contains('\t'));
        assert_eq!(canonical_text("Análise  de\nDados!"), "analise de dados");
        assert_eq!(
            text_hash("Análise de\nDados"),
            text_hash("analise de dados")
        );
        // Data URIs and base64 payloads never enter the canonical text.
        let md = format!(
            "Before ![x](data:image/png;base64,{}) after",
            "QUJD".repeat(200)
        );
        let shown = normalize_display(&md);
        assert!(
            !shown.contains("QUJD") && shown.contains("Before"),
            "{shown}"
        );
        assert!(!normalize_display("a;base64,QUJDREVGR0g=").contains("QUJD"));
    }

    // @id TEST-UNIT-ing-004 @fr FR-121 @type UNIT
    #[test]
    fn markdown_segments_get_distinct_page_numbers_and_respect_the_limit() {
        let md = "# One\nalpha body\n# Two\nbeta body\n# Three\ngamma body";
        let segs = split_segments(md);
        assert_eq!(segs.len(), 3, "{segs:?}");
        assert!(segs[0].starts_with("# One") && segs[1].starts_with("# Two"));
        let long = format!("# Big\n{}", "palavra ".repeat(250_000));
        let segs = split_segments(&long);
        assert!(segs.len() > 1 && segs.iter().all(|s| s.len() <= NOTE_LIMIT));
        // Same text in different formats produces the same document fingerprint.
        let a = vec![Page {
            number: 1,
            text: normalize_display("Hello   world"),
            ocr: false,
        }];
        let b = vec![Page {
            number: 2,
            text: normalize_display("Hello\nworld"),
            ocr: false,
        }];
        assert_eq!(doc_hash(&a), doc_hash(&b));
    }

    // @id TEST-UNIT-ing-005 @fr FR-122 @type UNIT
    #[test]
    fn boilerplate_page_numbers_rights_and_pii_are_removed_but_body_and_code_stay() {
        let page = |n: usize, body: &str| Page {
            number: n,
            text: normalize_display(&format!(
                "Shared Header\n{body}\nCopyright 2026 Example\nPage {n}\nLicensed to reader@example.com\nShared Footer"
            )),
            ocr: false,
        };
        let mut pages = vec![
            page(
                1,
                "Primeiro capítulo com conteúdo único e suficiente para busca.",
            ),
            page(
                2,
                "Segundo capítulo com conteúdo único e suficiente para busca.",
            ),
            page(
                3,
                "Terceiro capítulo com conteúdo único e suficiente para busca.",
            ),
        ];
        let stats = clean_pages(&mut pages, Clean::Boilerplate);
        assert_eq!(pages.len(), 3, "{pages:?}");
        assert!(stats.removed_lines >= 3 * 4, "{stats:?}");
        assert!(stats.pii_lines >= 3, "{stats:?}");
        for p in &pages {
            assert!(
                !p.text.contains("Shared Header") && !p.text.contains("Shared Footer"),
                "{}",
                p.text
            );
            assert!(!p.text.contains("Page "), "{}", p.text);
            assert!(!p.text.contains("Copyright"), "{}", p.text);
            assert!(!p.text.contains("reader@example.com"), "{}", p.text);
            assert!(p.text.contains("capítulo"), "{}", p.text);
        }
        // A legitimate line repeated in code (body, code-like) is not boilerplate.
        let mut code_pages = vec![
            Page {
                number: 1,
                text: "fn main() {\nlet value = compute();\nbody one".into(),
                ocr: false,
            },
            Page {
                number: 2,
                text: "fn main() {\nlet value = compute();\nbody two".into(),
                ocr: false,
            },
            Page {
                number: 3,
                text: "fn main() {\nlet value = compute();\nbody three".into(),
                ocr: false,
            },
        ];
        clean_pages(&mut code_pages, Clean::Boilerplate);
        assert!(
            code_pages
                .iter()
                .all(|p| p.text.contains("let value = compute();")),
            "{code_pages:?}"
        );
        // Boilerplate-only pages vanish; a single-page short text is kept.
        let mut only = vec![
            Page {
                number: 1,
                text: "Page 1\nCopyright 2026\nPage 1".into(),
                ocr: false,
            },
            Page {
                number: 2,
                text: "Page 2\nCopyright 2026\nPage 2".into(),
                ocr: false,
            },
            Page {
                number: 3,
                text: "Page 3\nCopyright 2026\nPage 3".into(),
                ocr: false,
            },
        ];
        let stats = clean_pages(&mut only, Clean::Boilerplate);
        assert!(only.is_empty(), "{only:?}");
        assert_eq!(stats.skipped_pages, vec![1, 2, 3]);
        // `none` leaves everything untouched.
        let mut raw = vec![Page {
            number: 1,
            text: "Copyright 2026\nPage 1".into(),
            ocr: false,
        }];
        let stats = clean_pages(&mut raw, Clean::None);
        assert_eq!(stats.removed_lines, 0);
        assert!(raw[0].text.contains("Copyright"));
    }

    // @id TEST-UNIT-ing-006 @fr FR-122 @fr FR-121 @type UNIT
    #[test]
    fn quality_gate_flags_replacement_noise_and_page_number_patterns() {
        assert!(
            is_page_number("Page 3")
                && is_page_number("página 12 de 40")
                && is_page_number("- 7 -")
        );
        assert!(!is_page_number("Page 3 explains the method") && !is_page_number("42 reais"));
        assert!(replacement_ratio("abc\u{FFFD}\u{FFFD}") > 0.05);
        assert_eq!(replacement_ratio("abc"), 0.0);
        let mut noisy = vec![
            Page {
                number: 1,
                text: "normal page with enough clean words to stay".into(),
                ocr: false,
            },
            Page {
                number: 2,
                text: "corrupted \u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD} text".into(),
                ocr: false,
            },
            Page {
                number: 3,
                text: "another normal page with enough words to stay".into(),
                ocr: false,
            },
        ];
        let stats = clean_pages(&mut noisy, Clean::Boilerplate);
        assert_eq!(noisy.len(), 2, "{noisy:?}");
        assert_eq!(stats.skipped_pages, vec![2]);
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
