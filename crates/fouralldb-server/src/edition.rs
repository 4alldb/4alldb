// SPDX-License-Identifier: AGPL-3.0-only
//! What differs between editions of the server (ADR-0026).

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use fouralldb_core::engine::{DbError, Engine, EngineConfig, Host, SingleDatabase};
use fouralldb_core::i18n::Lang;

use crate::config::{Config, ConfigError};

/// One edition of the server.
pub trait Edition: Send + Sync {
    /// Product edition, sent to clients in the handshake.
    fn name(&self) -> &'static str;

    /// Features beyond the community edition, listed by `GET /v1/server`.
    fn capabilities(&self) -> &'static [&'static str] {
        &[]
    }

    /// Applies the edition's own settings to the engine configuration.
    ///
    /// # Errors
    /// A setting this edition cannot honor.
    fn engine_config(&self, cfg: &Config, engine: &mut EngineConfig) -> Result<(), ConfigError>;

    /// Opens the data directory.
    ///
    /// # Errors
    /// Storage errors, or data that needs another edition.
    fn open(
        &self,
        data_dir: &Path,
        cfg: EngineConfig,
        config: &Config,
    ) -> Result<Arc<dyn Host>, DbError>;

    /// Name of the account created on the first start.
    fn admin_name(&self) -> String {
        "admin".into()
    }

    /// Handles a maintenance subcommand of its own; `None` if `name` is not one.
    fn command(&self, _name: &str, _args: &[String], _lang: Lang) -> Option<ExitCode> {
        None
    }
}

/// The community edition.
#[derive(Debug, Clone, Copy)]
pub struct Community;

impl Edition for Community {
    fn name(&self) -> &'static str {
        "Community"
    }

    fn engine_config(&self, cfg: &Config, _engine: &mut EngineConfig) -> Result<(), ConfigError> {
        if !cfg.databases.is_empty() {
            return Err(ConfigError {
                code: "SRV-CONFIG",
                key: "databases".into(),
                detail: "per-database directories need the enterprise edition".into(),
            });
        }
        match cfg.binaries.get("store") {
            Some(s) if !s.eq_ignore_ascii_case("internal") => Err(ConfigError {
                code: "SRV-CONFIG",
                key: "binaries_store".into(),
                detail: "external binary stores need the enterprise edition".into(),
            }),
            _ => Ok(()),
        }
    }

    fn open(
        &self,
        data_dir: &Path,
        cfg: EngineConfig,
        _config: &Config,
    ) -> Result<Arc<dyn Host>, DbError> {
        let engine = Arc::new(Engine::open(data_dir, cfg)?);
        if data_dir.join("databases").is_dir() {
            tracing::warn!(target: "4alldbd", "databases/ is ignored: it needs the enterprise edition");
        }
        Ok(Arc::new(SingleDatabase(engine)))
    }
}
