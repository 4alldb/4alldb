// SPDX-License-Identifier: AGPL-3.0-only
//! Server configuration: TOML file < command-line flags < environment (vision §9, OR-01).

use std::net::IpAddr;
use std::path::PathBuf;

/// All server settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Bind address (default 127.0.0.1, FR-54).
    pub bind: String,
    /// TCP port (default 16180, FR-53).
    pub port: u16,
    /// HTTP API port (ADR-0029); absent = the HTTP listener is off.
    pub http_port: Option<u16>,
    /// Largest binary accepted by `POST /v1/uploads`.
    pub http_max_upload_bytes: u64,
    /// Seconds an unused upload is kept.
    pub http_upload_ttl_secs: u64,
    /// Data directory.
    pub data_dir: PathBuf,
    /// Default compression for new collections.
    pub default_compression: String,
    /// Maximum document size in bytes.
    pub max_document_size: usize,
    /// Log level (error, warn, info, debug, trace).
    pub log_level: String,
    /// Log format (text or json).
    pub log_format: String,
    /// Default message language.
    pub default_language: String,
    /// TLS certificate chain (PEM).
    pub tls_cert: Option<PathBuf>,
    /// TLS private key (PEM).
    pub tls_key: Option<PathBuf>,
    /// Maximum simultaneous connections.
    pub max_connections: usize,
    /// Statement time limit in seconds.
    pub query_timeout_secs: u64,
    /// Slow-query log threshold in milliseconds.
    pub slow_query_ms: u64,
    /// Keeps the values of slow statements in the journal (passwords are hidden either way).
    pub slow_query_literals: bool,
    /// Maximum statement size in bytes.
    pub max_statement_bytes: usize,
    /// Maximum rows in one result.
    pub max_result_rows: usize,
    /// Cap for mass writes (max_affected engine config).
    pub max_affected: usize,
    /// Seconds to wait for running statements on shutdown.
    pub shutdown_grace_secs: u64,
    /// CPU worker threads (0 = number of cores).
    pub workers: usize,
    /// Page cache of the database file in MiB (a05).
    pub db_cache_mib: usize,
    /// Storage layout: `file` or `segmented` (ADR-0047).
    pub storage_layout: String,
    /// Segment size in MiB for the segmented layout.
    pub storage_segment_mib: u64,
    /// Data directory of the default database when it differs from `data_dir`.
    pub storage_path: Option<PathBuf>,
    /// Derived layer: `off`, `suggest` or `auto` (ADR-0040).
    pub derive: String,
    /// Generated note graph: `on` or `off` (ADR-0050).
    pub note_graph: String,
    /// Evidence log: `enforce` or `off` (ADR-0034).
    pub evidence: String,
    /// Leaves between automatic checkpoints.
    pub evidence_checkpoint_every: u64,
    /// The `[binaries]` table (`store`, `path`, …), read by the edition that supports it.
    pub binaries: std::collections::BTreeMap<String, String>,
    /// Per-database settings from `[databases.<name>]` (`path`, `layout`, `auth`).
    pub databases: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind: "127.0.0.1".into(),
            port: 16180,
            http_port: None,
            http_max_upload_bytes: 1 << 30,
            http_upload_ttl_secs: 3600,
            data_dir: PathBuf::from("/var/lib/4alldb"),
            default_compression: "balanced".into(),
            max_document_size: 16 << 20,
            log_level: "info".into(),
            log_format: "text".into(),
            default_language: "en-US".into(),
            tls_cert: None,
            tls_key: None,
            max_connections: 64,
            query_timeout_secs: 30,
            slow_query_ms: 1000,
            slow_query_literals: false,
            max_statement_bytes: 1 << 20,
            max_result_rows: 100_000,
            max_affected: 1_000,
            shutdown_grace_secs: 10,
            workers: 0,
            db_cache_mib: 128,
            storage_layout: "file".into(),
            storage_segment_mib: 64,
            storage_path: None,
            derive: "suggest".into(),
            note_graph: "on".into(),
            evidence: "enforce".into(),
            evidence_checkpoint_every: 256,
            binaries: Default::default(),
            databases: Default::default(),
        }
    }
}

/// Configuration error: setting and reason (`SRV-CONFIG`, `SRV-TLS-REQUIRED`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// Stable code.
    pub code: &'static str,
    /// Offending key.
    pub key: String,
    /// Detail.
    pub detail: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {} ({})", self.code, self.key, self.detail)
    }
}

fn bad(key: &str, detail: impl Into<String>) -> ConfigError {
    ConfigError {
        code: "SRV-CONFIG",
        key: key.to_owned(),
        detail: detail.into(),
    }
}

/// Recognized keys (TOML names; env is `FOURALLDB_` + upper case; flags are `--` + dashes).
pub const KEYS: [&str; 38] = [
    "bind",
    "port",
    "http_port",
    "http_max_upload_bytes",
    "http_upload_ttl_secs",
    "data_dir",
    "default_compression",
    "max_document_size",
    "log_level",
    "log_format",
    "default_language",
    "tls_cert",
    "tls_key",
    "max_connections",
    "query_timeout_secs",
    "slow_query_ms",
    "slow_query_literals",
    "max_statement_bytes",
    "max_result_rows",
    "max_affected",
    "shutdown_grace_secs",
    "workers",
    "db_cache_mib",
    "derive",
    "note_graph",
    "evidence",
    "evidence_checkpoint_every",
    "storage_layout",
    "storage_segment_mib",
    "storage_path",
    "binaries_store",
    "binaries_path",
    "binaries_url",
    "binaries_endpoint",
    "binaries_region",
    "binaries_path_style",
    "binaries_allow_http",
    "binaries_credentials",
];

/// System configuration file read when nothing else names one (ADR-0021).
pub const DEFAULT_CONFIG: &str = "/etc/4alldb.conf";

/// Which configuration file to read: `--config`, else `FOURALLDB_CONFIG` (empty = none), else the
/// system file (passed in only when it exists).
pub fn config_path(
    flag: Option<String>,
    env: Option<String>,
    system: Option<String>,
) -> Option<String> {
    if flag.is_some() {
        return flag;
    }
    match env {
        Some(e) if e.is_empty() => None,
        Some(e) => Some(e),
        None => system,
    }
}

impl Config {
    /// Builds the configuration from a TOML text, flag pairs and environment pairs (later wins).
    pub fn load(
        toml_text: Option<&str>,
        flags: &[(String, String)],
        env: &[(String, String)],
    ) -> Result<Config, ConfigError> {
        let mut c = Config::default();
        if let Some(text) = toml_text {
            let table: toml::Table =
                toml::from_str(text).map_err(|e| bad("file", e.to_string()))?;
            let mut flat = Vec::new();
            for (k, v) in table {
                match v {
                    // `[databases.<name>]` holds per-database settings (ADR-0048).
                    toml::Value::Table(t) if k == "databases" => {
                        for (name, entry) in t {
                            let toml::Value::Table(ct) = entry else {
                                return Err(bad(&format!("databases_{name}"), "expected a table"));
                            };
                            let mut map = std::collections::BTreeMap::new();
                            for (ck, cv) in ct {
                                let s = match cv {
                                    toml::Value::String(s) => s,
                                    toml::Value::Integer(i) => i.to_string(),
                                    toml::Value::Boolean(b) => b.to_string(),
                                    other => {
                                        return Err(bad(
                                            &format!("databases_{name}_{ck}"),
                                            format!("unsupported value {other}"),
                                        ));
                                    }
                                };
                                map.insert(ck, s);
                            }
                            c.databases.insert(name, map);
                        }
                    }
                    // `[binaries] store = …` is the setting `binaries_store`.
                    toml::Value::Table(t) => {
                        flat.extend(t.into_iter().map(|(k2, v2)| (format!("{k}_{k2}"), v2)));
                    }
                    v => flat.push((k, v)),
                }
            }
            for (k, v) in flat {
                let s = match v {
                    toml::Value::String(s) => s,
                    toml::Value::Integer(i) => i.to_string(),
                    toml::Value::Boolean(b) => b.to_string(),
                    other => return Err(bad(&k, format!("unsupported value {other}"))),
                };
                c.set(&k, &s)?;
            }
        }
        for (k, v) in flags {
            c.set(k, v)?;
        }
        for (k, v) in env {
            if let Some(key) = k.strip_prefix("FOURALLDB_") {
                let key = key.to_ascii_lowercase();
                if KEYS.contains(&key.as_str()) {
                    c.set(&key, v)?;
                }
            }
        }
        Ok(c)
    }

    fn set(&mut self, key: &str, v: &str) -> Result<(), ConfigError> {
        fn num<T: std::str::FromStr>(key: &str, v: &str) -> Result<T, ConfigError> {
            v.trim()
                .parse()
                .map_err(|_| bad(key, format!("invalid number {v:?}")))
        }
        match key {
            "bind" => self.bind = v.to_owned(),
            "port" => self.port = num(key, v)?,
            "http_port" => {
                self.http_port = (!v.is_empty()).then(|| num(key, v)).transpose()?;
            }
            "http_max_upload_bytes" => self.http_max_upload_bytes = num(key, v)?,
            "http_upload_ttl_secs" => self.http_upload_ttl_secs = num(key, v)?,
            "data_dir" => self.data_dir = PathBuf::from(v),
            "default_compression" => self.default_compression = v.to_ascii_lowercase(),
            "max_document_size" => self.max_document_size = num(key, v)?,
            "log_level" => self.log_level = v.to_ascii_lowercase(),
            "log_format" => self.log_format = v.to_ascii_lowercase(),
            "default_language" => self.default_language = v.to_owned(),
            "tls_cert" => self.tls_cert = (!v.is_empty()).then(|| PathBuf::from(v)),
            "tls_key" => self.tls_key = (!v.is_empty()).then(|| PathBuf::from(v)),
            "max_connections" => self.max_connections = num(key, v)?,
            "query_timeout_secs" => self.query_timeout_secs = num(key, v)?,
            "slow_query_ms" => self.slow_query_ms = num(key, v)?,
            "slow_query_literals" => {
                self.slow_query_literals = v
                    .parse()
                    .map_err(|_| bad(key, "use true or false".to_owned()))?;
            }
            "max_statement_bytes" => self.max_statement_bytes = num(key, v)?,
            "max_result_rows" => self.max_result_rows = num(key, v)?,
            "max_affected" => self.max_affected = num(key, v)?,
            "shutdown_grace_secs" => self.shutdown_grace_secs = num(key, v)?,
            "workers" => self.workers = num(key, v)?,
            "db_cache_mib" => self.db_cache_mib = num(key, v)?,
            "storage_layout" => {
                if !matches!(v, "file" | "segmented") {
                    return Err(bad(key, "use file or segmented".to_owned()));
                }
                self.storage_layout = v.to_owned();
            }
            "storage_segment_mib" => self.storage_segment_mib = num(key, v)?,
            "storage_path" => {
                self.storage_path = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            "evidence" => {
                if !matches!(v, "off" | "enforce") {
                    return Err(bad(key, "use off or enforce".to_owned()));
                }
                self.evidence = v.to_owned();
            }
            "evidence_checkpoint_every" => {
                self.evidence_checkpoint_every = num(key, v)?;
                if self.evidence_checkpoint_every == 0 {
                    return Err(bad(key, "use a number above 0".to_owned()));
                }
            }
            "derive" => {
                if !matches!(v, "off" | "suggest" | "auto") {
                    return Err(bad(key, "use off, suggest or auto".to_owned()));
                }
                self.derive = v.to_owned();
            }
            "note_graph" => {
                if !matches!(v, "on" | "off") {
                    return Err(bad(key, "use on or off".to_owned()));
                }
                self.note_graph = v.to_owned();
            }
            _ if key.starts_with("binaries_")
                && (key.contains("secret") || key.contains("key_id") || key.contains("token")) =>
            {
                return Err(bad(
                    key,
                    "credentials come only from S3_* environment variables",
                ));
            }
            _ if key.starts_with("binaries_") && KEYS.contains(&key) => {
                let name = key.trim_start_matches("binaries_").to_owned();
                self.binaries.insert(name, v.to_owned());
            }
            _ => return Err(bad(key, "unknown setting")),
        }
        Ok(())
    }

    /// Checks cross-field rules (TLS required for remote binds, FR-57).
    pub fn validate(&self) -> Result<(), ConfigError> {
        if fouralldb_core::blob::Level::parse(&self.default_compression).is_none() {
            return Err(bad(
                "default_compression",
                "use none, fast, balanced, high or ultra",
            ));
        }
        if !["text", "json"].contains(&self.log_format.as_str()) {
            return Err(bad("log_format", "use text or json"));
        }
        if self.storage_segment_mib == 0 {
            return Err(bad("storage_segment_mib", "must be at least 1"));
        }
        if self.http_port == Some(self.port) && self.port != 0 {
            return Err(bad("http_port", "must differ from port"));
        }
        if self.http_upload_ttl_secs > 31_536_000 {
            return Err(bad("http_upload_ttl_secs", "at most 31536000 (one year)"));
        }
        if self.max_connections == 0 {
            return Err(bad("max_connections", "must be at least 1"));
        }
        match (&self.tls_cert, &self.tls_key) {
            (Some(_), None) => return Err(bad("tls_key", "tls_cert needs tls_key")),
            (None, Some(_)) => return Err(bad("tls_cert", "tls_key needs tls_cert")),
            _ => {}
        }
        if !self.is_loopback() && self.tls_cert.is_none() {
            return Err(ConfigError {
                code: "SRV-TLS-REQUIRED",
                key: "bind".into(),
                detail: self.bind.clone(),
            });
        }
        Ok(())
    }

    /// True when the bind address accepts only local clients.
    pub fn is_loopback(&self) -> bool {
        self.bind == "localhost" || self.bind.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    // @id TEST-UNIT-cfg-090 @fr OR-01 @fr FR-53 @type UNIT
    #[test]
    fn environment_beats_flags_which_beat_the_file_which_beats_defaults() {
        assert_eq!(Config::load(None, &[], &[]).unwrap().port, 16180);
        let file = "port = 1111\ndata_dir = \"/srv/x\"\n";
        assert_eq!(Config::load(Some(file), &[], &[]).unwrap().port, 1111);
        assert_eq!(
            Config::load(Some(file), &kv(&[("port", "2222")]), &[])
                .unwrap()
                .port,
            2222
        );
        let c = Config::load(
            Some(file),
            &kv(&[("port", "2222")]),
            &kv(&[("FOURALLDB_PORT", "3333"), ("HOME", "/x")]),
        )
        .unwrap();
        assert_eq!(c.port, 3333);
        assert_eq!(c.data_dir, PathBuf::from("/srv/x"));
        assert_eq!(c.bind, "127.0.0.1", "FR-54 default");
    }

    // @id TEST-UNIT-cfg-091 @fr FR-54 @fr FR-57 @surface UC-20-EXCEPTION-2C @type UNIT
    #[test]
    fn remote_binds_require_tls() {
        let remote = Config::load(None, &kv(&[("bind", "0.0.0.0")]), &[]).unwrap();
        assert_eq!(remote.validate().unwrap_err().code, "SRV-TLS-REQUIRED");
        let tls = Config::load(
            None,
            &kv(&[
                ("bind", "0.0.0.0"),
                ("tls_cert", "/c.pem"),
                ("tls_key", "/k.pem"),
            ]),
            &[],
        )
        .unwrap();
        assert!(tls.validate().is_ok());
        for local in ["127.0.0.1", "::1", "localhost"] {
            assert!(
                Config::load(None, &kv(&[("bind", local)]), &[])
                    .unwrap()
                    .validate()
                    .is_ok(),
                "{local}"
            );
        }
        let half = Config::load(None, &kv(&[("tls_cert", "/c.pem")]), &[]).unwrap();
        assert_eq!(half.validate().unwrap_err().key, "tls_key");
    }

    // @id TEST-UNIT-cfg-092 @surface UC-20-EXCEPTION-2B @type UNIT
    #[test]
    fn unknown_keys_and_bad_values_name_the_setting() {
        assert_eq!(
            Config::load(Some("prot = 1"), &[], &[]).unwrap_err().key,
            "prot"
        );
        assert_eq!(
            Config::load(Some("port = \"x\""), &[], &[])
                .unwrap_err()
                .key,
            "port"
        );
        assert_eq!(
            Config::load(None, &kv(&[("port", "70000")]), &[])
                .unwrap_err()
                .key,
            "port"
        );
        assert_eq!(
            Config::load(None, &[], &kv(&[("FOURALLDB_MAX_CONNECTIONS", "-1")]))
                .unwrap_err()
                .key,
            "max_connections"
        );
        assert_eq!(
            Config::load(None, &kv(&[("default_compression", "turbo")]), &[])
                .unwrap()
                .validate()
                .unwrap_err()
                .key,
            "default_compression"
        );
        assert_eq!(
            Config::load(Some("port = ["), &[], &[]).unwrap_err().key,
            "file"
        );
    }

    // @id TEST-UNIT-cfg-102 @fr FR-113 @type UNIT
    #[test]
    fn evidence_defaults_to_enforce_and_validates_its_keys() {
        let c = Config::load(None, &[], &[]).unwrap();
        assert_eq!(
            (c.evidence.as_str(), c.evidence_checkpoint_every),
            ("enforce", 256)
        );
        let c = Config::load(
            Some("evidence = \"off\"\nevidence_checkpoint_every = 8\n"),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            (c.evidence.as_str(), c.evidence_checkpoint_every),
            ("off", 8)
        );
        assert_eq!(
            Config::load(None, &kv(&[("evidence", "shadow")]), &[])
                .unwrap_err()
                .key,
            "evidence"
        );
        assert_eq!(
            Config::load(None, &kv(&[("evidence_checkpoint_every", "0")]), &[])
                .unwrap_err()
                .key,
            "evidence_checkpoint_every"
        );
    }

    // @id TEST-UNIT-cfg-101 @fr FR-107 @type UNIT
    #[test]
    fn derive_accepts_only_off_suggest_or_auto() {
        assert_eq!(Config::load(None, &[], &[]).unwrap().derive, "suggest");
        assert_eq!(
            Config::load(Some("derive = \"auto\"\n"), &[], &[])
                .unwrap()
                .derive,
            "auto"
        );
        let e = Config::load(None, &kv(&[("derive", "always")]), &[]).unwrap_err();
        assert_eq!(e.key, "derive");
    }

    // @id TEST-UNIT-cfg-100 @fr NFR-01 @type UNIT
    // Finding a05: the page cache of the database file is bounded and configurable (redb's own
    // default is 1 GiB, far above the idle-memory goal).
    #[test]
    fn the_database_cache_is_bounded_by_default_and_configurable() {
        let c = Config::load(None, &[], &[]).unwrap();
        assert!(
            c.db_cache_mib > 0 && c.db_cache_mib <= 256,
            "{}",
            c.db_cache_mib
        );
        let c = Config::load(Some("db_cache_mib = 32\n"), &[], &[]).unwrap();
        assert_eq!(c.db_cache_mib, 32);
        let e = Config::load(None, &kv(&[("db_cache_mib", "lots")]), &[]).unwrap_err();
        assert_eq!(e.key, "db_cache_mib");
    }

    // @id TEST-UNIT-cfg-103 @fr OR-01 @type UNIT
    // Why: the system file must not leak into tests or other installations by accident: `--config`
    // wins, then FOURALLDB_CONFIG (empty = no file), then /etc/4alldb.conf if it exists.
    #[test]
    fn the_config_file_comes_from_the_flag_then_the_environment_then_the_system_default() {
        let p = |a: Option<&str>, e: Option<&str>, sys: bool| {
            let system = sys.then(|| DEFAULT_CONFIG.to_owned());
            config_path(a.map(str::to_owned), e.map(str::to_owned), system)
        };
        assert_eq!(
            p(Some("/x.toml"), Some("/y.toml"), true).as_deref(),
            Some("/x.toml")
        );
        assert_eq!(p(None, Some("/y.toml"), true).as_deref(), Some("/y.toml"));
        assert_eq!(p(None, Some(""), true), None, "empty means no file");
        assert_eq!(
            p(Some("/x.toml"), Some(""), true).as_deref(),
            Some("/x.toml"),
            "the flag still wins over an empty variable"
        );
        assert_eq!(p(None, None, true).as_deref(), Some("/etc/4alldb.conf"));
        assert_eq!(p(None, None, false), None);
    }

    // @id TEST-UNIT-cfg-110 @fr FR-127 @type UNIT
    #[test]
    fn storage_settings_accept_layout_segment_size_and_path_and_reject_bad_layouts() {
        let table =
            "[storage]\nlayout = \"segmented\"\nsegment_mib = 16\npath = \"/mnt/arquivos/x\"\n";
        let c = Config::load(Some(table), &[], &[]).unwrap();
        assert_eq!(c.storage_layout, "segmented");
        assert_eq!(c.storage_segment_mib, 16);
        assert_eq!(
            c.storage_path.as_deref(),
            Some(std::path::Path::new("/mnt/arquivos/x"))
        );
        assert!(c.validate().is_ok());
        let err = Config::load(None, &kv(&[("storage_layout", "tape")]), &[]).unwrap_err();
        assert_eq!(
            (err.code, err.key.as_str()),
            ("SRV-CONFIG", "storage_layout")
        );
        let zero = Config::load(None, &kv(&[("storage_segment_mib", "0")]), &[]).unwrap();
        assert_eq!(zero.validate().unwrap_err().key, "storage_segment_mib");
        let env = kv(&[("FOURALLDB_STORAGE_LAYOUT", "segmented")]);
        assert_eq!(
            Config::load(None, &[], &env).unwrap().storage_layout,
            "segmented"
        );
    }
}
