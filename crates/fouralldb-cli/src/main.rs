// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldb`: command-line client (OR-08, UC-14): interactive shell, one-shot `-c`, JSON output.

mod codebase;
mod database;
mod ingest;
mod param;
mod repl;
mod shell;
mod verify;
use param::param_value;
use shell::{Paging, Shell, ask_password, ask_user, first_ctrl_c, show};

use fouralldb_client::{Client, ClientError, ConnectOptions, LocalFiles, QueryOptions, Transfers};
use fouralldb_core::i18n::{Lang, t};
use serde_json::{Map, Value, json};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

/// Parsed command line.
#[derive(Debug, Default)]
struct Args {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    token: Option<String>,
    tls: bool,
    ca: Option<String>,
    lang: Option<String>,
    database: Option<String>,
    json: bool,
    quiet: bool,
    force: bool,
    params: Map<String, Value>,
    command: Option<String>,
    file: Option<String>,
    help: bool,
    help_topic: Option<String>,
    version: bool,
    /// `ingest` or `search`, and their options.
    sub: Option<(Subcommand, ingest::Request)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Ingest,
    Search,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut i = 0;
    let next = |i: &mut usize, name: &str| -> Result<String, String> {
        *i += 1;
        argv.get(*i)
            .cloned()
            .ok_or_else(|| format!("{name} needs a value"))
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--host" => a.host = Some(next(&mut i, "--host")?),
            "--port" => {
                a.port = Some(
                    next(&mut i, "--port")?
                        .parse()
                        .map_err(|_| "--port needs a number".to_owned())?,
                )
            }
            "--user" => a.user = Some(next(&mut i, "--user")?),
            "--token" => a.token = Some(next(&mut i, "--token")?),
            "--tls" => a.tls = true,
            "--ca" => a.ca = Some(next(&mut i, "--ca")?),
            "--lang" => a.lang = Some(next(&mut i, "--lang")?),
            "--database" => a.database = Some(next(&mut i, "--database")?),
            "--json" => a.json = true,
            "--quiet" | "-q" => a.quiet = true,
            "--force" => a.force = true,
            "-c" => a.command = Some(next(&mut i, "-c")?),
            "--file" | "-f" => a.file = Some(next(&mut i, "--file")?),
            "--param" | "-p" => {
                let kv = next(&mut i, "--param")?;
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("--param {kv}: use NAME=JSON"))?;
                a.params.insert(k.to_owned(), param_value(v)?);
            }
            "ingest" if a.sub.is_none() => a.sub = Some((Subcommand::Ingest, Default::default())),
            "search" if a.sub.is_none() => a.sub = Some((Subcommand::Search, Default::default())),
            "--collection" | "--mode" | "--limit" | "--clean" | "--dedup" if a.sub.is_some() => {
                let flag = argv[i].clone();
                let value = next(&mut i, &flag)?;
                if let Some((_, req)) = a.sub.as_mut() {
                    match flag.as_str() {
                        "--collection" => req.collection = Some(value),
                        "--mode" => req.mode = Some(value),
                        "--clean" => req.clean = ingest::Clean::parse(&value)?,
                        "--dedup" => req.dedup = ingest::Dedup::parse(&value)?,
                        _ => {
                            req.limit = Some(value.parse().map_err(|_| "--limit needs a number")?);
                        }
                    }
                }
            }
            "--clean=none" | "--clean=boilerplate" if a.sub.is_some() => {
                if let Some((_, req)) = a.sub.as_mut() {
                    let v = argv[i].split_once('=').map(|x| x.1).unwrap_or_default();
                    req.clean = ingest::Clean::parse(v)?;
                }
            }
            "--dedup=off" | "--dedup=report" | "--dedup=skip" if a.sub.is_some() => {
                if let Some((_, req)) = a.sub.as_mut() {
                    let v = argv[i].split_once('=').map(|x| x.1).unwrap_or_default();
                    req.dedup = ingest::Dedup::parse(v)?;
                }
            }
            "--codebase" | "--since" if a.sub.is_some() => {
                let flag = argv[i].clone();
                let value = next(&mut i, &flag)?;
                if let Some((_, req)) = a.sub.as_mut() {
                    if flag == "--codebase" {
                        req.codebase = Some(value);
                    } else {
                        req.since = Some(value);
                    }
                }
            }
            "--full" if a.sub.is_some() => {
                if let Some((_, req)) = a.sub.as_mut() {
                    req.full = true;
                }
            }
            "--dry-run" | "--ocr" | "--no-binary" | "--strict" | "--repair" | "--legacy"
                if a.sub.is_some() =>
            {
                if let Some((_, req)) = a.sub.as_mut() {
                    match argv[i].as_str() {
                        "--dry-run" => req.dry_run = true,
                        "--ocr" => req.ocr = true,
                        "--no-binary" => req.no_binary = true,
                        "--strict" => req.strict = true,
                        "--repair" => req.repair = true,
                        _ => {
                            req.clean = ingest::Clean::None;
                            req.dedup = ingest::Dedup::Off;
                        }
                    }
                }
            }
            word if a.sub.is_some() && !word.starts_with("--") => {
                if let Some((_, req)) = a.sub.as_mut() {
                    req.positional.push(word.to_owned());
                }
            }
            "help" if a.sub.is_none() && !a.help => {
                a.help = true;
                if let Some(topic) = argv.get(i + 1).filter(|t| !t.starts_with('-')) {
                    a.help_topic = Some(topic.clone());
                    i += 1;
                }
            }
            "--help" | "-h" => a.help = true,
            "--version" | "-V" => a.version = true,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok(a)
}

/// Local file transfers with a progress line on stderr for long transfers.
struct Files {
    inner: LocalFiles,
    /// Folder of the `--file` script: where its relative uploads are also looked for.
    base: Option<std::path::PathBuf>,
    lang: Lang,
    show: bool,
    last: std::time::Instant,
}

impl Transfers for Files {
    fn open_upload(
        &mut self,
        source: &str,
    ) -> std::io::Result<(Box<dyn tokio::io::AsyncRead + Unpin + Send>, Option<u64>)> {
        let beside = self.base.as_ref().map(|b| b.join(source));
        match beside.filter(|p| !std::path::Path::new(source).exists() && p.exists()) {
            Some(p) => self.inner.open_upload(&p.to_string_lossy()),
            None => self.inner.open_upload(source),
        }
    }
    fn open_download(
        &mut self,
        meta: &Value,
    ) -> std::io::Result<Box<dyn tokio::io::AsyncWrite + Unpin + Send>> {
        self.inner.open_download(meta).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                let name = meta["to"].as_str().unwrap_or_default().to_owned();
                std::io::Error::new(e.kind(), t(self.lang, "cli.file_exists", &[("name", name)]))
            } else {
                e
            }
        })
    }
    fn progress(&mut self, done: u64, total: Option<u64>) {
        let big = total.is_some_and(|n| n >= 8 << 20);
        if !self.show || !big || (self.last.elapsed().as_millis() < 250 && Some(done) != total) {
            return;
        }
        self.last = std::time::Instant::now();
        let msg = match total {
            Some(n) if n > 0 => t(
                self.lang,
                "cli.progress",
                &[
                    ("done", done.to_string()),
                    ("total", n.to_string()),
                    ("percent", (done * 100 / n).to_string()),
                ],
            ),
            _ => t(
                self.lang,
                "cli.progress_unknown",
                &[("done", done.to_string())],
            ),
        };
        eprint!("\r{msg}");
        if Some(done) == total {
            eprintln!();
        }
    }
}

/// Output choices of the shell or one-shot mode.
#[derive(Debug, Clone, Default)]
struct View {
    json: bool,
    expanded: bool,
    language: Option<String>,
    color: bool,
    /// `\timing` off: the elapsed time is removed from text output.
    hide_timing: bool,
    /// `\pager` off: long output is printed whole.
    no_pager: bool,
}

const RED: &str = "\x1b[31m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// Runs one statement and prints the result; returns whether it succeeded.
fn run_one(
    rt: &tokio::runtime::Runtime,
    c: &mut Client,
    stmt: &str,
    a: &Args,
    view: &View,
    lang: Lang,
) -> Result<bool, ClientError> {
    let opts = QueryOptions {
        format: Some(if view.json { "json" } else { "text" }.into()),
        language: view.language.clone(),
        verbosity: view.expanded.then(|| "full".to_owned()),
        // Only a real terminal has a width worth fitting to; pipes keep the stable layout.
        width: std::io::stdout()
            .is_terminal()
            .then(|| terminal_size::terminal_size().map(|(w, _)| usize::from(w.0)))
            .flatten(),
    };
    let mut files = Files {
        inner: LocalFiles { force: a.force },
        base: a
            .file
            .as_ref()
            .and_then(|f| std::path::Path::new(f).parent().map(Into::into)),
        lang,
        show: std::io::stderr().is_terminal(),
        last: std::time::Instant::now(),
    };
    let params = Value::Object(a.params.clone());
    match rt.block_on(c.query_cancellable(stmt, params, &opts, &mut files, first_ctrl_c())) {
        Ok(r) => {
            if view.json {
                let mut done = r.done;
                if let Value::Object(m) = &mut done {
                    m.insert("rows".into(), Value::Array(r.rows));
                }
                println!("{done}");
            } else {
                let rendered = r.done["rendered"].as_str().unwrap_or_default();
                let text = &if view.hide_timing {
                    repl::strip_timing(rendered)
                } else {
                    rendered.to_owned()
                };
                let shown = if view.color {
                    repl::colorize(text)
                } else {
                    text.clone()
                };
                show(
                    &shown,
                    text,
                    if view.no_pager {
                        Paging::Off
                    } else {
                        Paging::On
                    },
                );
            }
            Ok(true)
        }
        Err(ClientError::Server(e)) => {
            if view.json {
                println!("{e}");
            } else {
                let text = e["rendered"].as_str().map_or_else(
                    || {
                        format!(
                            "{} {}\n",
                            e["code"].as_str().unwrap_or("?"),
                            e["message"].as_str().unwrap_or_default()
                        )
                    },
                    str::to_owned,
                );
                if view.color {
                    // First line (code and position) in red, the rest as is, the hint dimmed.
                    for (i, line) in text.lines().enumerate() {
                        let colored = if i == 0 {
                            format!("{RED}{BOLD}{line}{RESET}")
                        } else if line.contains(':') && i + 1 == text.lines().count() {
                            format!("{DIM}{line}{RESET}")
                        } else {
                            line.to_owned()
                        };
                        eprintln!("{colored}");
                    }
                } else {
                    eprint!("{text}");
                }
            }
            if e["code"] == "AUTH-REQUIRED" {
                eprintln!("{}", t(lang, "cli.need_login", &[]));
            }
            Ok(false)
        }
        Err(other) => Err(other),
    }
}

fn refresh_collections(rt: &tokio::runtime::Runtime, c: &mut Client) -> Vec<String> {
    rt.block_on(c.query("SHOW COLLECTIONS", json!({}), &QueryOptions::default()))
        .map(|r| {
            r.rows
                .iter()
                .filter_map(|r| r["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn shell(
    rt: &tokio::runtime::Runtime,
    c: &mut Client,
    a: &Args,
    lang: Lang,
    address: &str,
    user: &str,
) -> ExitCode {
    let mut lang = lang;
    let interactive = std::io::stdin().is_terminal();
    let color =
        interactive && std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut view = View {
        json: a.json,
        color,
        ..View::default()
    };
    let cfg = rustyline::Config::builder().build();
    let Ok(mut rl) =
        rustyline::Editor::<Shell, rustyline::history::DefaultHistory>::with_config(cfg)
    else {
        return ExitCode::from(2);
    };
    rl.set_helper(Some(Shell {
        collections: std::cell::RefCell::new(refresh_collections(rt, c)),
        color,
        hinter: rustyline::hint::HistoryHinter::new(),
    }));
    let history = std::env::var("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| std::path::Path::new(&h).join(".local/state")))
        .map(|d| d.join("4alldb").join("history"))
        .ok();
    if let Some(h) = &history {
        if let Err(e) = std::fs::create_dir_all(h.parent().unwrap_or(h)) {
            eprintln!(
                "{}",
                t(lang, "cli.history_failed", &[("detail", e.to_string())])
            );
        }
        match rl.load_history(h) {
            Ok(()) => {}
            // First run: there is no history file yet.
            Err(rustyline::error::ReadlineError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!(
                "{}",
                t(lang, "cli.history_failed", &[("detail", e.to_string())])
            ),
        }
    }
    let admin = c.role.as_deref() == Some("admin");
    let server = c.server["server"].as_str().unwrap_or("?").to_owned();
    let who = if user.is_empty() {
        "-".to_owned()
    } else {
        user.to_owned()
    };
    println!(
        "{}",
        t(
            lang,
            "cli.banner",
            &[
                ("server", server.clone()),
                (
                    "edition",
                    c.server["edition"].as_str().unwrap_or("?").into()
                ),
                ("address", address.into()),
                ("user", who.clone())
            ]
        )
    );
    if let Some(tol) = c.server["storage"]["tolerance"].as_str()
        && tol != "local"
    {
        let write_ms = c.server["storage"]["write_fsync_ms"]
            .as_f64()
            .unwrap_or(0.0);
        let read_ms = c.server["storage"]["read_ms"].as_f64().unwrap_or(0.0);
        println!(
            "{}",
            t(
                lang,
                "cli.storage_warning",
                &[
                    ("tolerance", tol.into()),
                    ("write_ms", format!("{write_ms:.2}")),
                    ("read_ms", format!("{read_ms:.2}")),
                ]
            )
        );
    }
    let mut buffer = String::new();
    // A command printed something: leave one blank line before the next prompt (text mode only).
    let mut gap = false;
    // Chosen with `\c`; shown in the prompt and used by a bare `\d`.
    let mut current: Option<String> = None;
    // Chosen with `--database` or `\db`; shown in the prompt unless it is `default` (FR-85).
    let mut database = a.database.clone().unwrap_or_else(|| "default".into());
    loop {
        if gap && !view.json {
            println!();
        }
        gap = false;
        let p = repl::prompt_in(
            if admin {
                repl::Account::Admin
            } else {
                repl::Account::Regular
            },
            if buffer.is_empty() {
                repl::Line::First
            } else {
                repl::Line::Continuation
            },
            repl::location_label(Some(&database), current.as_deref()).as_deref(),
        );
        let line = match rl.readline(&p) {
            Ok(l) => l,
            Err(rustyline::error::ReadlineError::Interrupted) => {
                // Ctrl-C clears the statement being typed, as in psql and Python.
                buffer.clear();
                continue;
            }
            Err(_) => break,
        };
        let force = !buffer.is_empty() && line.trim().is_empty();
        if !buffer.is_empty() {
            buffer.push('\n');
        }
        buffer.push_str(&line);
        let input = repl::classify(
            &buffer,
            if force {
                repl::Submit::Force
            } else {
                repl::Submit::Wait
            },
        );
        if matches!(input, repl::Input::Incomplete) {
            continue;
        }
        let entry = buffer.trim().to_owned();
        buffer.clear();
        gap = !entry.is_empty();
        if !entry.is_empty() {
            let _ = rl.add_history_entry(entry.as_str());
        }
        let statements = match input {
            repl::Input::Empty | repl::Input::Incomplete => continue,
            repl::Input::Statements(s) => s,
            repl::Input::Meta(m) => match m {
                repl::Meta::Quit => break,
                repl::Meta::Help => {
                    println!("{}", t(lang, "cli.meta_help", &[]));
                    continue;
                }
                repl::Meta::List => vec!["SHOW COLLECTIONS".to_owned()],
                repl::Meta::Databases => vec!["SHOW DATABASES".to_owned()],
                repl::Meta::Database(None) => {
                    println!(
                        "{}",
                        t(lang, "cli.database_current", &[("name", database.clone())])
                    );
                    continue;
                }
                repl::Meta::Database(Some(name)) => vec![format!("USE {name}")],
                repl::Meta::Describe(None) => vec![match &current {
                    Some(name) => format!("DESCRIBE {name}"),
                    None => "SHOW COLLECTIONS".to_owned(),
                }],
                repl::Meta::Use(None) => {
                    current = None;
                    println!("{}", t(lang, "cli.use_cleared", &[]));
                    continue;
                }
                repl::Meta::Use(Some(name)) => {
                    let known = refresh_collections(rt, c);
                    if known.contains(&name) {
                        println!("{}", t(lang, "cli.use_set", &[("name", name.clone())]));
                        current = Some(name);
                    } else {
                        eprintln!("{}", t(lang, "cli.use_missing", &[("name", name)]));
                    }
                    if let Some(h) = rl.helper() {
                        *h.collections.borrow_mut() = known;
                    }
                    continue;
                }
                repl::Meta::Describe(Some(n)) => vec![format!("DESCRIBE {n}")],
                repl::Meta::Users => vec!["SHOW USERS".to_owned()],
                repl::Meta::Expanded => {
                    view.expanded = !view.expanded;
                    println!(
                        "{}",
                        t(
                            lang,
                            if view.expanded {
                                "cli.expanded_on"
                            } else {
                                "cli.expanded_off"
                            },
                            &[]
                        )
                    );
                    continue;
                }
                repl::Meta::Format(json) => {
                    view.json = json;
                    println!(
                        "{}",
                        t(
                            lang,
                            if json {
                                "cli.format_json"
                            } else {
                                "cli.format_text"
                            },
                            &[]
                        )
                    );
                    continue;
                }
                repl::Meta::Lang(tag) => {
                    match Lang::parse(&tag) {
                        Some(l) => {
                            lang = l;
                            view.language = Some(l.tag().to_owned());
                            println!("{}", t(lang, "cli.lang_set", &[("lang", l.tag().into())]));
                        }
                        None => eprintln!(
                            "{}",
                            t(
                                lang,
                                "err.I18N-FALLBACK",
                                &[("name", tag), ("lang", lang.tag().into())]
                            )
                        ),
                    }
                    continue;
                }
                repl::Meta::Include(file) => match std::fs::read_to_string(&file) {
                    Ok(text) => fouralldb_core::fql::split_script(&text),
                    Err(e) => {
                        eprintln!(
                            "{}",
                            t(
                                lang,
                                "cli.bad_option",
                                &[("detail", format!("\\i {file}: {e}"))]
                            )
                        );
                        continue;
                    }
                },
                repl::Meta::Timing => {
                    view.hide_timing = !view.hide_timing;
                    let key = if view.hide_timing {
                        "cli.timing_off"
                    } else {
                        "cli.timing_on"
                    };
                    println!("{}", t(lang, key, &[]));
                    continue;
                }
                repl::Meta::Pager => {
                    view.no_pager = !view.no_pager;
                    let key = if view.no_pager {
                        "cli.pager_off"
                    } else {
                        "cli.pager_on"
                    };
                    println!("{}", t(lang, key, &[]));
                    continue;
                }
                repl::Meta::Version => {
                    println!(
                        "{}",
                        t(
                            lang,
                            "cli.version",
                            &[
                                ("server", server.clone()),
                                (
                                    "edition",
                                    c.server["edition"].as_str().unwrap_or("?").into()
                                ),
                            ]
                        )
                    );
                    continue;
                }
                repl::Meta::ConnInfo => {
                    let role = c.role.clone().unwrap_or_else(|| "-".into());
                    println!(
                        "{}",
                        t(
                            lang,
                            "cli.conninfo",
                            &[
                                ("address", address.into()),
                                ("user", who.clone()),
                                ("role", role),
                                ("server", server.clone())
                            ]
                        )
                    );
                    continue;
                }
                repl::Meta::Unknown(cmd) => {
                    eprintln!("{}", t(lang, "cli.unknown_meta", &[("name", cmd)]));
                    continue;
                }
            },
        };
        for stmt in statements {
            match run_one(rt, c, &stmt, a, &view, lang) {
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(2);
                }
                Ok(true) => {
                    if let Some(name) = database::used(&stmt) {
                        database = name;
                        current = None;
                    }
                }
                Ok(false) => {}
            }
            if stmt.to_ascii_uppercase().contains("COLLECTION")
                && let Some(h) = rl.helper()
            {
                *h.collections.borrow_mut() = refresh_collections(rt, c);
            }
        }
    }
    if let Some(h) = &history {
        let _ = rl.save_history(h);
    }
    println!("{}", t(lang, "cli.bye", &[]));
    ExitCode::SUCCESS
}

/// Prints the general help or the help of one command; `Err` carries the unknown topic.
fn print_help(lang: Lang, topic: Option<&str>, sub: Option<Subcommand>) -> Result<(), String> {
    let topic = topic.map(str::to_ascii_lowercase);
    let key = match (topic.as_deref(), sub) {
        (Some("ingest"), _) | (None, Some(Subcommand::Ingest)) => "cli.ingest_help",
        (Some("search"), _) | (None, Some(Subcommand::Search)) => "cli.search_usage",
        (Some("verify"), _) => "cli.verify_usage",
        (Some(other), _) => return Err(format!("help {other}")),
        (None, None) => "cli.usage",
    };
    println!("{}", t(lang, key, &[]));
    Ok(())
}

fn read_ca(path: Option<&str>, lang: Lang) -> Result<Option<Vec<u8>>, ExitCode> {
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) => {
            eprintln!(
                "{}",
                t(
                    lang,
                    "cli.bad_option",
                    &[("detail", format!("--ca {path}: {e}"))]
                )
            );
            Err(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let pre_lang = argv
        .iter()
        .position(|x| x == "--lang")
        .and_then(|i| argv.get(i + 1))
        .cloned();
    // en-US unless `--lang` says otherwise: the OS locale does not pick the language.
    let lang = fouralldb_core::i18n::resolve(pre_lang.as_deref(), None, None).0;
    // `verify` is offline: it never reads the connection options or asks for a password.
    if argv.first().map(String::as_str) == Some("verify") {
        return verify::run(&argv[1..], lang);
    }
    let a = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "{}\n{}",
                t(lang, "cli.bad_option", &[("detail", e)]),
                t(lang, "cli.usage", &[])
            );
            return ExitCode::from(2);
        }
    };
    if a.help {
        let sub = a.sub.as_ref().map(|(kind, _)| *kind);
        match print_help(lang, a.help_topic.as_deref(), sub) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(detail) => {
                eprintln!(
                    "{}\n{}",
                    t(lang, "cli.bad_option", &[("detail", detail)]),
                    t(lang, "cli.usage", &[])
                );
                return ExitCode::from(2);
            }
        }
    }
    let host = a
        .host
        .clone()
        .or_else(|| std::env::var("FOURALLDB_HOST").ok())
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = a
        .port
        .or_else(|| {
            std::env::var("FOURALLDB_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
        })
        .unwrap_or(16180);
    if a.version {
        let ca = match read_ca(a.ca.as_deref(), lang) {
            Ok(ca) => ca,
            Err(code) => return code,
        };
        let opts = ConnectOptions {
            host,
            port,
            tls: a.tls || ca.is_some(),
            tls_ca_pem: ca,
            user: None,
            password: None,
            token: None,
            language: Some(lang.tag().to_owned()),
            database: None,
        };
        let connected = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .and_then(|rt| {
                rt.block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(2), Client::connect(&opts))
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                })
            });
        let edition = connected
            .and_then(|c| {
                c.server["edition"]
                    .as_str()
                    .filter(|e| !e.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "Community".into());
        println!(
            "{}",
            t(
                lang,
                "cli.version_flag",
                &[
                    ("version", env!("CARGO_PKG_VERSION").into()),
                    ("edition", edition)
                ]
            )
        );
        return ExitCode::SUCCESS;
    }
    let user = a
        .user
        .clone()
        .or_else(|| std::env::var("FOURALLDB_USER").ok());
    let token = a
        .token
        .clone()
        .or_else(|| std::env::var("FOURALLDB_TOKEN").ok());
    // Ask only what is missing, and only when someone can answer (a terminal or piped stdin).
    let interactive = std::io::stdin().is_terminal();
    let env_password = std::env::var("FOURALLDB_PASSWORD").ok();
    let (user, password) = match repl::login_plan(repl::Given {
        user: user.is_some(),
        password: env_password.is_some(),
        token: token.is_some(),
        interactive,
    }) {
        repl::LoginPlan::Token | repl::LoginPlan::Anonymous => (user, None),
        repl::LoginPlan::Ready => (user, env_password),
        repl::LoginPlan::AskPassword => (user, ask_password(lang)),
        repl::LoginPlan::AskUserAndPassword => {
            let Some(u) = ask_user(lang) else {
                return ExitCode::from(2);
            };
            (Some(u), env_password.or_else(|| ask_password(lang)))
        }
    };
    let ca = match read_ca(a.ca.as_deref(), lang) {
        Ok(ca) => ca,
        Err(code) => return code,
    };
    let opts_user = user.clone();
    let opts = ConnectOptions {
        host: host.clone(),
        port,
        tls: a.tls || ca.is_some(),
        tls_ca_pem: ca,
        user,
        password,
        token,
        language: Some(lang.tag().to_owned()),
        database: a
            .database
            .clone()
            .or_else(|| std::env::var("FOURALLDB_DATABASE").ok()),
    };
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return ExitCode::from(2);
    };
    let address = format!("{host}:{port}");
    let mut client = match rt.block_on(Client::connect(&opts)) {
        Ok(c) => c,
        Err(ClientError::Server(e)) => {
            eprintln!(
                "{} {}",
                e["code"].as_str().unwrap_or("?"),
                e["message"].as_str().unwrap_or_default()
            );
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!(
                "{}",
                t(
                    lang,
                    "cli.connect_failed",
                    &[("address", address), ("detail", e.to_string())]
                )
            );
            return ExitCode::from(2);
        }
    };
    let mut a = a;
    a.database = a
        .database
        .take()
        .or_else(|| std::env::var("FOURALLDB_DATABASE").ok());
    if let Some(db) = &a.database
        && let Err(msg) = database::select(&rt, &mut client, db)
    {
        eprintln!("{msg}");
        return ExitCode::from(2);
    }
    if let Some((kind, mut req)) = a.sub.take() {
        req.json = a.json;
        req.quiet = a.quiet;
        req.database = a.database.clone();
        let code = match kind {
            Subcommand::Ingest => {
                if req.codebase.is_some() {
                    codebase::ingest_codebase(&rt, &mut client, lang, &req)
                } else {
                    ingest::ingest(&rt, &mut client, lang, &req)
                }
            }
            Subcommand::Search => ingest::search(&rt, &mut client, lang, &req),
        };
        return ExitCode::from(code);
    }
    let script = match (&a.command, &a.file) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(f)) => match std::fs::read_to_string(f) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!(
                    "{}",
                    t(
                        lang,
                        "cli.bad_option",
                        &[("detail", format!("--file {f}: {e}"))]
                    )
                );
                return ExitCode::from(2);
            }
        },
        (None, None) => None,
    };
    match script {
        Some(s) => {
            let mut ok = true;
            for (n, stmt) in fouralldb_core::fql::split_script(&s)
                .into_iter()
                .enumerate()
            {
                // Text mode: a blank line between statements, none after the last one.
                if n > 0 && !a.json {
                    println!();
                }
                match run_one(
                    &rt,
                    &mut client,
                    &stmt,
                    &a,
                    &View {
                        json: a.json,
                        ..View::default()
                    },
                    lang,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::from(2);
                    }
                }
            }
            // stdout closed (e.g. `| head`): there is nobody left to show the prompt to.
            std::io::stdout().flush().ok();
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        None => shell(
            &rt,
            &mut client,
            &a,
            lang,
            &address,
            opts_user.as_deref().unwrap_or_default(),
        ),
    }
}

#[cfg(test)]
mod tests;
