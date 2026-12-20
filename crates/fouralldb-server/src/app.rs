// SPDX-License-Identifier: AGPL-3.0-only
//! The `4alldbd` command line, shared by every edition (UC-20). Configuration: TOML file < flags
//! < `FOURALLDB_*` env.

use crate::config::{Config, KEYS};
use crate::edition::Edition;
use crate::service;
use fouralldb_core::i18n::{Lang, t};
use std::process::ExitCode;

fn lang_from(args: &[String]) -> Lang {
    let flag = args
        .iter()
        .position(|a| a == "--lang")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let env = std::env::var("FOURALLDB_DEFAULT_LANGUAGE")
        .ok()
        .or_else(|| std::env::var("LANG").ok());
    fouralldb_core::i18n::resolve(flag.as_deref(), env.as_deref(), None).0
}

/// The configuration file: `--config`, `FOURALLDB_CONFIG` or `/etc/4alldb.conf` (ADR-0021).
pub fn system_config(flag: Option<String>) -> Option<String> {
    crate::config::config_path(
        flag,
        std::env::var("FOURALLDB_CONFIG").ok(),
        std::path::Path::new(crate::config::DEFAULT_CONFIG)
            .is_file()
            .then(|| crate::config::DEFAULT_CONFIG.to_owned()),
    )
}

/// Prints a coded error with its hint and returns the failure exit code.
pub fn fail(lang: Lang, code: &str, args: &[(String, String)]) -> ExitCode {
    let a: Vec<(&str, String)> = args.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    eprintln!(
        "{} {code}: {}",
        t(lang, "label.error", &[]),
        t(lang, &format!("err.{code}"), &a)
    );
    let hint = t(lang, &format!("hint.{code}"), &a);
    if !hint.starts_with("hint.") {
        eprintln!("{}: {hint}", t(lang, "label.hint", &[]));
    }
    ExitCode::from(1)
}

/// Config file path and flag pairs.
type Flags = (Option<String>, Vec<(String, String)>);

/// Flags as (key, value): `--port 1`, `--data-dir x`, `--port=1`.
fn parse_flags(args: &[String], lang: Lang) -> Result<Flags, ExitCode> {
    let mut file = None;
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let Some(name) = a.strip_prefix("--") else {
            return Err(fail(
                lang,
                "SRV-CONFIG",
                &[("detail".into(), format!("unexpected argument {a}"))],
            ));
        };
        let (name, inline) = match name.split_once('=') {
            Some((n, v)) => (n.to_owned(), Some(v.to_owned())),
            None => (name.to_owned(), None),
        };
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                args.get(i).cloned().ok_or_else(|| {
                    fail(
                        lang,
                        "SRV-CONFIG",
                        &[("detail".into(), format!("--{name} needs a value"))],
                    )
                })?
            }
        };
        let key = name.replace('-', "_");
        match key.as_str() {
            "config" => file = Some(value),
            "lang" => out.push(("default_language".into(), value)),
            k if KEYS.contains(&k) => out.push((k.to_owned(), value)),
            _ => {
                return Err(fail(
                    lang,
                    "SRV-CONFIG",
                    &[("detail".into(), format!("unknown option --{name}"))],
                ));
            }
        }
        i += 1;
    }
    Ok((file, out))
}

fn restore(args: &[String], lang: Lang) -> ExitCode {
    let get = |n: &str| {
        args.iter()
            .position(|a| a == n)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(from), Some(dir)) = (get("--from"), get("--data-dir")) else {
        eprintln!("{}", t(lang, "srv.restore_usage", &[]));
        return ExitCode::from(2);
    };
    let force = args.iter().any(|a| a == "--force");
    match fouralldb_core::engine::restore_verified(
        std::path::Path::new(&from),
        std::path::Path::new(&dir),
        fouralldb_core::engine::Overwrite::from(force),
    ) {
        Ok(r) => {
            println!(
                "{}",
                t(
                    lang,
                    "log.restored",
                    &[("size", r.bytes.to_string()), ("name", dir)]
                )
            );
            println!(
                "{}",
                t(
                    lang,
                    "log.restore_verified",
                    &[("count", r.records.to_string())]
                )
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(lang, &e.code, &e.args),
    }
}

fn compact(args: &[String], lang: Lang) -> ExitCode {
    let Some(dir) = args
        .iter()
        .position(|a| a == "--data-dir")
        .and_then(|i| args.get(i + 1))
    else {
        eprintln!("{}", t(lang, "srv.compact_usage", &[]));
        return ExitCode::from(2);
    };
    match fouralldb_core::engine::compact_database(std::path::Path::new(dir)) {
        Ok((before, after)) => {
            println!(
                "{}",
                t(
                    lang,
                    "log.compacted",
                    &[
                        ("name", dir.clone()),
                        ("before", before.to_string()),
                        ("after", after.to_string())
                    ]
                )
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(lang, &e.code, &e.args),
    }
}

/// `4alldbd export|import`: the EXPORT / IMPORT statements on a stopped server (ADR-0022).
fn transfer(kind: &str, args: &[String], lang: Lang, edition: &dyn Edition) -> ExitCode {
    let get = |n: &str| {
        args.iter()
            .position(|a| a == n)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let path_flag = if kind == "export" { "--to" } else { "--from" };
    let (Some(dir), Some(path)) = (get("--data-dir"), get(path_flag)) else {
        eprintln!("{}", t(lang, "srv.transfer_usage", &[]));
        return ExitCode::from(2);
    };
    let database = get("--database").unwrap_or_else(|| "default".into());
    let text = if kind == "export" {
        format!("IN DATABASE {database} EXPORT TO $path")
    } else {
        format!("IN DATABASE {database} IMPORT FROM $path")
    };
    let stmt = match fouralldb_core::fql::parse(&text) {
        Ok(s) => s,
        Err(e) => return fail(lang, &e.code, &e.args),
    };
    let mut cfg = fouralldb_core::engine::EngineConfig {
        workers: std::thread::available_parallelism().map_or(2, |n| n.get()),
        ..Default::default()
    };
    // The configuration file also applies here (an edition may need it to read binaries).
    let file = system_config(get("--config"));
    // ohmyrust:allow BLOCKING_IN_ASYNC_FILE reason="sync maintenance command; no tokio runtime here"
    let text = file.and_then(|p| std::fs::read_to_string(p).ok());
    let env: Vec<(String, String)> = std::env::vars().collect();
    let config = match Config::load(text.as_deref(), &[], &env) {
        Ok(c) => c,
        Err(e) => {
            return fail(
                lang,
                e.code,
                &[("detail".into(), format!("{}: {}", e.key, e.detail))],
            );
        }
    };
    cfg.note_graph = config.note_graph != "off";
    if let Err(e) = edition.engine_config(&config, &mut cfg) {
        return fail(
            lang,
            e.code,
            &[("detail".into(), format!("{}: {}", e.key, e.detail))],
        );
    }
    let dbs = match edition.open(std::path::Path::new(&dir), cfg, &config) {
        Ok(d) => d,
        Err(e) => return fail(lang, &e.code, &e.args),
    };
    let mut params = fouralldb_core::engine::Params::new();
    params.insert("path".into(), serde_json::Value::String(path));
    let mut session = fouralldb_core::engine::Session::admin();
    match dbs.execute(&stmt, &mut session, &params, None, Default::default()) {
        Ok(o) => {
            if let Some(s) = &o.summary {
                let a: Vec<(&str, String)> = s
                    .args
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.clone()))
                    .collect();
                println!("{}", t(lang, &s.key, &a));
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(lang, &e.code, &e.args),
    }
}

fn storage_cmd(args: &[String], lang: Lang) -> ExitCode {
    if args.first().map(String::as_str) != Some("convert") {
        eprintln!("{}", t(lang, "srv.storage_usage", &[]));
        return ExitCode::from(2);
    }
    let mut to: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut segment_mib = fouralldb_core::engine::StorageLayout::DEFAULT_SEGMENT_MIB;
    let mut i = 1;
    while i < args.len() {
        let (name, inline) = match args[i].split_once('=') {
            Some((n, v)) => (n.to_owned(), Some(v.to_owned())),
            None => (args[i].clone(), None),
        };
        let value = match inline {
            Some(v) => Some(v),
            None => {
                i += 1;
                args.get(i).cloned()
            }
        };
        match name.as_str() {
            "--to" => to = value,
            "--data-dir" => dir = value,
            "--segment-mib" => {
                let Some(v) = value else {
                    eprintln!("{}", t(lang, "srv.storage_usage", &[]));
                    return ExitCode::from(2);
                };
                match v.parse::<u64>() {
                    Ok(n) if n > 0 => segment_mib = n,
                    _ => {
                        return fail(
                            lang,
                            "SRV-CONFIG",
                            &[(
                                "detail".into(),
                                format!("--segment-mib {v}: use a number above 0"),
                            )],
                        );
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let (Some(to), Some(dir)) = (to, dir) else {
        eprintln!("{}", t(lang, "srv.storage_usage", &[]));
        return ExitCode::from(2);
    };
    let layout = match to.as_str() {
        "segmented" => fouralldb_core::engine::StorageLayout::Segmented { segment_mib },
        "file" => fouralldb_core::engine::StorageLayout::File,
        _ => {
            eprintln!("{}", t(lang, "srv.storage_usage", &[]));
            return ExitCode::from(2);
        }
    };
    match fouralldb_core::engine::convert_layout(std::path::Path::new(&dir), &layout) {
        Ok(r) => {
            println!(
                "{}",
                t(
                    lang,
                    "log.storage_converted",
                    &[
                        ("name", dir),
                        ("from", r.from.name().into()),
                        ("to", r.to.name().into()),
                        ("records", r.records.to_string()),
                        ("bytes", r.bytes.to_string()),
                        ("resumed", r.resumed.to_string()),
                    ]
                )
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(lang, &e.code, &e.args),
    }
}

/// Runs `4alldbd` with the given edition.
pub fn run(edition: &dyn Edition) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let lang = lang_from(&args);
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            println!("{}", t(lang, "srv.usage", &[]));
            return ExitCode::SUCCESS;
        }
        Some("--version" | "-V") => {
            println!("4alldbd {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("storage") => return storage_cmd(&args[1..], lang),
        Some("restore") => return restore(&args[1..], lang),
        Some("compact") => return compact(&args[1..], lang),
        Some(k @ ("export" | "import")) => return transfer(k, &args[1..], lang, edition),
        Some(name) => {
            if let Some(code) = edition.command(name, &args[1..], lang) {
                return code;
            }
        }
        None => {}
    }
    let (file, flags) = match parse_flags(&args, lang) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let file = system_config(file);
    let text = match &file {
        // ohmyrust:allow BLOCKING_IN_ASYNC_FILE reason="runs in sync main before the tokio runtime exists: reads the config file once"
        Some(p) => match std::fs::read_to_string(p) {
            Ok(t) => Some(t),
            Err(e) => {
                return fail(
                    lang,
                    "SRV-CONFIG",
                    &[("detail".into(), format!("{p}: {e}"))],
                );
            }
        },
        None => None,
    };
    let env: Vec<(String, String)> = std::env::vars().collect();
    let cfg = match Config::load(text.as_deref(), &flags, &env) {
        Ok(c) => c,
        Err(e) => {
            return fail(
                lang,
                e.code,
                &[
                    ("detail".into(), format!("{}: {}", e.key, e.detail)),
                    ("address".into(), String::new()),
                ],
            );
        }
    };
    // Messages for the administrator: --lang / FOURALLDB_DEFAULT_LANGUAGE / file setting, else LANG.
    let explicit = flags.iter().any(|(k, _)| k == "default_language")
        || text
            .as_deref()
            .is_some_and(|t| t.contains("default_language"))
        || std::env::var("FOURALLDB_DEFAULT_LANGUAGE").is_ok();
    let lang = if explicit {
        Lang::parse(&cfg.default_language).unwrap_or(lang)
    } else {
        lang
    };
    let filter = tracing_subscriber::EnvFilter::try_new(&cfg.log_level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if cfg.log_format == "json" {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    let user = edition.admin_name();
    let password = std::env::var("FOURALLDB_ADMIN_PASSWORD").ok().or_else(|| {
        std::env::var("FOURALLDB_ADMIN_PASSWORD_FILE")
            .ok()
            // ohmyrust:allow BLOCKING_IN_ASYNC_FILE reason="runs in sync main before the tokio runtime exists: reads the password file once"
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|s| s.trim().to_owned())
    });
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(lang, "SRV-CONFIG", &[("detail".into(), e.to_string())]),
    };
    let code = rt.block_on(async move {
        let running = match service::start_edition(cfg, password.map(|p| (user, p)), edition).await
        {
            Ok(r) => r,
            Err(e) => return fail(lang, &e.code, &e.args),
        };
        wait_for_signal().await;
        tracing::info!(target: "4alldbd", "{}", t(lang, "log.stopping", &[]));
        running.stop().await;
        ExitCode::SUCCESS
    });
    // Dropping the runtime would wait for every blocking thread, without limit: one stuck in
    // long work kept the process alive until the service manager killed it.
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    code
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            (Ok(mut term), Ok(mut int)) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
            }
            _ => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
