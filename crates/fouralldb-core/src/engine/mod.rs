// SPDX-License-Identifier: AGPL-3.0-only
//! The 4alldb engine: executes 4QL statements over redb, the blob store and the vector index.

mod admin;
mod autograph;
mod derive;
mod derive_admin;
mod discover;
mod discover_graph;
mod duplicates;
mod evidence;
mod ext;
mod features;
mod group_commit;
mod guard;
mod host;
mod join;
pub(crate) mod kg;
mod layered;
pub use admin::{
    HELP_TOPICS, HelpTopic, Overwrite, RestoreReport, compact_database, help_key, restore,
    restore_verified,
};
pub use derive::DeriveMode;
pub use evidence::EvidenceMode;
pub use ext::{ChunkRow, ExtDocs, ExtRows, ExtTable, ExtTx, ExtView};
pub use features::{EXTERNAL_BINARIES, MASKS};
pub use guard::{Change, JoinSchema, WriteGuard};
pub use host::{DEFAULT_DATABASE, Host, SingleDatabase};
pub(crate) mod find_kinds;
pub(crate) mod graph;
pub mod hnsw;
pub(crate) mod kv;
pub mod segmented;
mod storage;
pub use storage::{
    ConvertReport, StorageLayout, StorageProbe, StorageTolerance, convert_layout, layout_of_dir,
    probe_json, probe_storage, store_bytes,
};
mod lexical;
mod records;
pub use admin::{check_password, hash_secret};
pub use records::cmp_values;
pub mod time;
mod transfer;
pub(crate) mod vector;

use crate::fql::{Role, Statement, Verbosity};
use crate::i18n::Lang;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// Engine configuration (subset of the server configuration that the engine needs).
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Document limits.
    pub doc_limits: crate::doc::DocLimits,
    /// Maximum note size in bytes.
    pub max_note_size: usize,
    /// Graph limits.
    pub graph_limits: crate::cypher::Limits,
    /// Default compression level for new collections.
    pub default_compression: crate::blob::Level,
    /// Chunking parameters.
    pub chunk_params: crate::blob::ChunkParams,
    /// Worker threads for CPU work.
    pub workers: usize,
    /// Vector count at which a collection switches to HNSW.
    pub hnsw_threshold: usize,
    /// Maximum rows in one result.
    pub max_result_rows: usize,
    /// Cap for mass writes (UPDATE/DELETE over a multi scope); `MAX n` can only lower it.
    pub max_affected: usize,
    /// Maximum entries listed by archive extractors.
    pub extract_max_entries: usize,
    /// Time limit per extractor.
    pub extract_timeout: Duration,
    /// Bytes an extractor may read.
    pub extract_max_bytes: u64,
    /// Page cache of the database file in bytes (redb's own default is 1 GiB; a05).
    pub db_cache_bytes: usize,
    /// Storage layout of this database directory (ADR-0047).
    pub storage: StorageLayout,
    /// Backend for new binary chunks, already scoped to this database (ADR-0021).
    pub binaries: crate::blob::BinaryBackend,
    /// Name of this database (catalog, FR-85; export manifests and ID maps).
    pub database: String,
    /// Data-directory features this edition can honor (ADR-0026).
    pub supports: &'static [&'static str],
    /// HELP topics of the edition; empty in the community edition.
    pub help: &'static [HelpTopic],
    /// Checks every document write; `None` in the community edition.
    pub guard: Option<std::sync::Arc<dyn WriteGuard>>,
    /// How much of the derived layer runs (ADR-0040).
    pub derive: DeriveMode,
    /// Whether the note graph is generated (ADR-0050; default true).
    pub note_graph: bool,
    /// Whether record writes are recorded in the evidence log (ADR-0034).
    pub evidence: EvidenceMode,
    /// Leaves between automatic checkpoints.
    pub evidence_checkpoint_every: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            doc_limits: crate::doc::DocLimits::default(),
            max_note_size: 1 << 20,
            graph_limits: crate::cypher::Limits::default(),
            default_compression: crate::blob::Level::Balanced,
            chunk_params: crate::blob::ChunkParams::default(),
            workers: std::thread::available_parallelism().map_or(4, |n| n.get()),
            hnsw_threshold: 20_000,
            max_result_rows: 100_000,
            max_affected: 1_000,
            extract_max_entries: 1000,
            extract_timeout: Duration::from_secs(5),
            extract_max_bytes: 64 << 20,
            db_cache_bytes: 128 << 20,
            storage: StorageLayout::File,
            binaries: crate::blob::BinaryBackend::Internal,
            database: "default".into(),
            supports: &[],
            help: &[],
            guard: None,
            derive: DeriveMode::default(),
            note_graph: true,
            evidence: EvidenceMode::default(),
            evidence_checkpoint_every: 256,
        }
    }
}

/// A message reference: catalog key plus arguments (rendered in the session language).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MsgRef {
    /// Catalog key.
    pub key: String,
    /// Arguments.
    pub args: Vec<(String, String)>,
}

impl MsgRef {
    /// Builds a message reference.
    pub fn new(key: &str, args: &[(&str, String)]) -> Self {
        MsgRef {
            key: key.to_owned(),
            args: args
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        }
    }
}

/// A warning attached to a response.
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    /// Stable code.
    pub code: String,
    /// Catalog arguments.
    pub args: Vec<(String, String)>,
}

/// Final status of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Completed.
    Ok,
    /// Cancelled by the client.
    Cancelled,
}

/// Result of a statement, independent of language and output format (FR-50, FR-61).
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Status.
    pub status: Status,
    /// Counters (e.g. `matched`, `returned`, `inserted`).
    pub counts: BTreeMap<String, u64>,
    /// Record IDs affected or returned.
    pub ids: Vec<String>,
    /// Column order for tabular output.
    pub columns: Vec<String>,
    /// Result rows.
    pub rows: Vec<Map<String, Value>>,
    /// Rows are records (`FIND`/`GET`): `full`/`debug` text renders them as record blocks.
    pub record_rows: bool,
    /// Warnings.
    pub warnings: Vec<Warning>,
    /// One-line summary (brief and above).
    pub summary: Option<MsgRef>,
    /// Query plan (debug / EXPLAIN).
    pub plan: Option<Value>,
    /// Effective verbosity.
    pub verbosity: Verbosity,
    /// Elapsed time.
    pub elapsed: Duration,
    /// Extra structured data (DESCRIBE sample and indexes, STATS details, HELP text).
    pub extra: Map<String, Value>,
}

impl Outcome {
    /// An empty successful response.
    pub fn new(verbosity: Verbosity) -> Self {
        Outcome {
            status: Status::Ok,
            counts: BTreeMap::new(),
            ids: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            record_rows: false,
            warnings: Vec::new(),
            summary: None,
            plan: None,
            verbosity,
            elapsed: Duration::ZERO,
            extra: Map::new(),
        }
    }

    /// Adds a `count` entry to the response.
    pub fn count(mut self, k: &str, v: u64) -> Self {
        self.counts.insert(k.to_owned(), v);
        self
    }

    /// Adds a `summary` entry to the response.
    pub fn summary(mut self, key: &str, args: &[(&str, String)]) -> Self {
        self.summary = Some(MsgRef::new(key, args));
        self
    }

    /// Adds a `warn` entry to the response.
    pub fn warn(&mut self, code: &str, args: &[(&str, String)]) {
        self.warnings.push(Warning {
            code: code.to_owned(),
            args: args
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        });
    }
}

/// An error with a stable code (FR-52).
#[derive(Debug, Clone, PartialEq)]
pub struct DbError {
    /// Stable code, e.g. `4QL-NOTE-EMPTY`.
    pub code: String,
    /// Catalog arguments.
    pub args: Vec<(String, String)>,
    /// Byte span in the statement.
    pub span: Option<(usize, usize)>,
    /// English detail for logs and debug output.
    pub detail: String,
}

impl DbError {
    /// Builds an error.
    pub fn new(code: &str, args: &[(&str, String)]) -> Self {
        DbError {
            code: code.to_owned(),
            args: args
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
            span: None,
            detail: String::new(),
        }
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for DbError {}

/// Per-connection state used by the engine.
#[derive(Debug, Clone)]
pub struct Session {
    /// Authenticated user name.
    pub user: String,
    /// Role.
    pub role: Role,
    /// Session language (SET LANGUAGE or HELLO).
    pub language: Option<String>,
    /// Session verbosity.
    pub verbosity: Verbosity,
    /// Session output format.
    pub format: crate::fql::Format,
    /// Current database (USE; FR-85).
    pub database: String,
}

impl Session {
    /// A session for an embedded admin user (tests, tools).
    pub fn admin() -> Session {
        Session {
            user: "admin".into(),
            role: Role::Admin,
            language: None,
            verbosity: Verbosity::Brief,
            format: crate::fql::Format::Json,
            database: host::DEFAULT_DATABASE.to_owned(),
        }
    }

    /// Effective language for a statement (FR-60).
    pub fn lang(&self, stmt_lang: Option<&str>) -> Lang {
        crate::i18n::resolve(stmt_lang, self.language.as_deref(), None).0
    }
}

/// Metadata announced before a binary download.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadMeta {
    /// Bytes that will be sent.
    pub size: u64,
    /// BLAKE3 of the whole binary (hex).
    pub hash: String,
    /// Media type.
    pub media_type: String,
    /// Original file name.
    pub name: Option<String>,
    /// Warning codes known before the first byte (the HTTP API sends them as a header).
    pub warnings: Vec<String>,
}

/// Binary transfer channel between the engine and the client connection.
pub trait BinaryIo {
    /// Returns a reader for the `index`-th BINARY STREAM of the statement (in statement order).
    fn upload(&mut self, index: usize, source: &str) -> Result<Box<dyn Read + Send + '_>, DbError>;
    /// Returns a writer for a FETCH BINARY result.
    fn download(&mut self, meta: &DownloadMeta) -> Result<Box<dyn Write + '_>, DbError>;
}

/// Statement parameters.
pub type Params = BTreeMap<String, Value>;

/// Slow statements kept for `SHOW SLOW`.
const SLOW_LOG_CAP: usize = 100;

/// Current data directory format (`docs/spec/storage-formats.md`).
pub const FORMAT_VERSION: u32 = 3;

/// The database engine.
pub struct Engine {
    db: std::sync::Arc<redb::Database>,
    blobs: crate::blob::BlobStore,
    model: crate::embed::EmbeddingModel,
    vectors: vector::VectorIndex,
    cfg: EngineConfig,
    evidence: Option<evidence::State>,
    clock: std::sync::Arc<dyn time::Clock>,
    write_lock: std::sync::Mutex<()>,
    /// Odd while a writer holds `write_lock` (a seqlock over every write, ADR-0050).
    write_gen: std::sync::atomic::AtomicU64,
    /// JOIN key indexes valid for one write generation.
    join_cache: std::sync::Mutex<join::Cache>,
    sync: group_commit::GroupSync,
    flushes: std::sync::atomic::AtomicU64,
    dir: std::path::PathBuf,
    started: std::time::Instant,
    queries: std::sync::atomic::AtomicU64,
    slow_queries: std::sync::atomic::AtomicU64,
    slow_log: std::sync::Mutex<std::collections::VecDeque<(String, u64, String)>>,
    storage_layout: StorageLayout,
    storage_probe: std::sync::OnceLock<StorageProbe>,
    /// Set when the server shuts down: every running statement and index load stops at its next
    /// check, so the database can be closed cleanly instead of killed mid-work.
    stopping: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl Drop for Engine {
    /// A background index load must not outlive its engine: it is stopped and waited for, so
    /// the last handle of the file goes with the engine and redb closes it cleanly. A process
    /// that exits with the file still open leaves it to be repaired, and offline tools (storage
    /// convert) refuse it.
    fn drop(&mut self) {
        self.stop_work();
        self.vectors.join_loaders();
        tracing::info!(target: "4alldbd", database = %self.cfg.database, "database closed");
    }
}

impl Engine {
    /// Commits without fsync; the caller must pass [`Engine::barrier`] before acknowledging (FR-83).
    pub(crate) fn commit_deferred(&self, mut tx: redb::WriteTransaction) -> Result<(), DbError> {
        tx.set_durability(redb::Durability::None)
            .map_err(kv::storage)?;
        tx.commit().map_err(kv::storage)
    }

    /// Waits for a shared fsync that covers every commit made before this call.
    pub(crate) fn barrier(&self) -> Result<(), DbError> {
        self.sync.barrier(
            || {
                let mut tx = kv::begin_write(&self.db)?;
                tx.set_durability(redb::Durability::Immediate)
                    .map_err(kv::storage)?;
                Ok(tx)
            },
            |tx| {
                self.flushes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tx.commit().map_err(kv::storage)
            },
        )
    }

    /// Number of durability flushes since start (group commit effectiveness).
    pub fn flush_count(&self) -> u64 {
        self.flushes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Opens (or creates) a data directory.
    pub fn open(dir: &Path, cfg: EngineConfig) -> Result<Engine, DbError> {
        Self::open_with_clock(dir, cfg, std::sync::Arc::new(time::SystemClock))
    }

    /// Opens with an injected clock (tests).
    pub fn open_with_clock(
        dir: &Path,
        cfg: EngineConfig,
        clock: std::sync::Arc<dyn time::Clock>,
    ) -> Result<Engine, DbError> {
        std::fs::create_dir_all(dir).map_err(kv::storage)?;
        let format = dir.join("FORMAT");
        match std::fs::read_to_string(&format) {
            Ok(text) => {
                let v: u32 = text
                    .trim()
                    .strip_prefix("4alldb-format ")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| {
                        DbError::new("SRV-CONFIG", &[("detail", "unreadable FORMAT file".into())])
                    })?;
                if v > FORMAT_VERSION {
                    return Err(DbError::new(
                        "SRV-FORMAT-NEWER",
                        &[("version", v.to_string())],
                    ));
                }
                // No migration executor (ADR-0016): format 1 holds ULID ids.
                if v < FORMAT_VERSION {
                    return Err(DbError::new(
                        "SRV-FORMAT-OLDER",
                        &[("version", v.to_string())],
                    ));
                }
            }
            Err(_) => std::fs::write(&format, format!("4alldb-format {FORMAT_VERSION}\n"))
                .map_err(kv::storage)?,
        }
        let storage_layout = storage::prepare_layout(dir, &cfg.storage)?;
        let db = match &storage_layout {
            StorageLayout::File => redb::Builder::new()
                .set_cache_size(cfg.db_cache_bytes)
                .create(dir.join("db.redb"))
                .map_err(kv::storage)?,
            StorageLayout::Segmented { segment_mib } => {
                let backend =
                    segmented::SegmentedBackend::open(&dir.join("db.redb.d"), *segment_mib)?;
                redb::Builder::new()
                    .set_cache_size(cfg.db_cache_bytes)
                    .create_with_backend(backend)
                    .map_err(kv::storage)?
            }
        };
        kv::create_all(&db)?;
        features::check(&db, &cfg)?;
        let mut blobs =
            crate::blob::BlobStore::open(&dir.join("packs"), cfg.chunk_params, cfg.workers)
                .map_err(|e| kv::storage(e.to_string()))?;
        if let Some(ext) = cfg
            .binaries
            .open()
            .map_err(|e| kv::storage(e.to_string()))?
        {
            blobs = blobs.with_external(ext);
        }
        let model = crate::embed::EmbeddingModel::builtin();
        let db = std::sync::Arc::new(db);
        let stopping = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let vectors = vector::VectorIndex::new(
            model.name(),
            model.version(),
            cfg.hnsw_threshold,
            dir.join("index"),
            std::sync::Arc::clone(&db),
            std::sync::Arc::clone(&stopping),
        );
        vectors.preload_saved();
        let evidence = evidence::open_state(dir, cfg.evidence, cfg.evidence_checkpoint_every)?;
        Ok(Engine {
            db,
            blobs,
            model,
            vectors,
            cfg,
            evidence,
            clock,
            write_lock: std::sync::Mutex::new(()),
            write_gen: std::sync::atomic::AtomicU64::new(0),
            join_cache: std::sync::Mutex::new(join::Cache::default()),
            sync: group_commit::GroupSync::default(),
            flushes: std::sync::atomic::AtomicU64::new(0),
            dir: dir.to_owned(),
            started: std::time::Instant::now(),
            stopping,
            queries: std::sync::atomic::AtomicU64::new(0),
            slow_queries: std::sync::atomic::AtomicU64::new(0),
            slow_log: std::sync::Mutex::new(std::collections::VecDeque::new()),
            storage_layout,
            storage_probe: std::sync::OnceLock::new(),
        })
    }

    /// Data directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Storage layout in use (file or segmented, ADR-0047).
    pub fn storage_layout(&self) -> &StorageLayout {
        &self.storage_layout
    }

    /// Records the startup tolerance probe (FR-127).
    pub fn set_storage_probe(&self, probe: StorageProbe) {
        let _ = self.storage_probe.set(probe);
    }

    /// Startup tolerance probe, when the server ran it.
    pub fn storage_probe(&self) -> Option<&StorageProbe> {
        self.storage_probe.get()
    }

    /// Bytes of the store files of this database.
    pub fn storage_bytes(&self) -> u64 {
        store_bytes(&self.dir, &self.storage_layout)
    }

    /// Embedding model in use.
    pub fn model(&self) -> &crate::embed::EmbeddingModel {
        &self.model
    }

    /// Executes one statement.
    pub fn execute(
        &self,
        stmt: &Statement,
        session: &mut Session,
        params: &Params,
        io: Option<&mut dyn BinaryIo>,
    ) -> Result<Outcome, DbError> {
        self.execute_inner(stmt, session, params, io, None)
    }

    /// Executes with a cooperative cancel flag (FR-70/D9): the server sets it on
    /// timeout or client CANCEL and the engine aborts before committing.
    pub fn execute_with_cancel(
        &self,
        stmt: &Statement,
        session: &mut Session,
        params: &Params,
        io: Option<&mut dyn BinaryIo>,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Outcome, DbError> {
        self.execute_inner(stmt, session, params, io, Some(cancel))
    }

    fn execute_inner(
        &self,
        stmt: &Statement,
        session: &mut Session,
        params: &Params,
        io: Option<&mut dyn BinaryIo>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Outcome, DbError> {
        let started = std::time::Instant::now();
        self.queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let verbosity = stmt.options.verbosity.unwrap_or(session.verbosity);
        let needed = required_role(&stmt.kind);
        if session.role < needed {
            return Err(DbError::new(
                "AUTH-FORBIDDEN",
                &[
                    ("role", session.role.as_str().into()),
                    ("required", needed.as_str().into()),
                ],
            ));
        }
        let ctx = Ctx {
            engine: self,
            params,
            verbosity,
            cancel,
        };
        let mut out = if stmt.explain {
            admin::explain(&ctx, &stmt.kind)?
        } else {
            self.dispatch(&ctx, stmt, session, io)?
        };
        if mass_scope(&stmt.kind) {
            // FR-69: one audit line per mass write, values never logged.
            let kind = if matches!(stmt.kind, crate::fql::Stmt::Update { .. }) {
                "update"
            } else {
                "delete"
            };
            tracing::info!(
                target: "audit",
                user = %session.user,
                role = session.role.as_str(),
                kind,
                dry_run = out.extra.contains_key("dry_run"),
                affected = out.ids.len() as u64,
                "mass statement executed"
            );
        }
        out.verbosity = verbosity;
        out.elapsed = started.elapsed();
        if verbosity == Verbosity::Quiet {
            out.summary = None;
        }
        Ok(out)
    }

    /// `SRV-CANCELLED` once the server is shutting down (long background passes check it).
    pub(crate) fn check_stopping(&self) -> Result<(), DbError> {
        if self.stopping.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(DbError::new("SRV-CANCELLED", &[]));
        }
        Ok(())
    }

    /// Asks every running statement and background index load to stop (server shutdown).
    pub fn stop_work(&self) {
        self.stopping
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Saves the HNSW graphs (periodically and on shutdown, OR-07); returns how many were saved.
    pub fn save_indexes(&self) -> Result<usize, DbError> {
        self.vectors.save()
    }

    /// How a collection's vectors are indexed (`exact`, `hnsw`, `hnsw-loaded`, `hnsw-rebuilt`),
    /// or `None` before its first vector search.
    pub fn index_status(&self, coll: &str) -> Option<String> {
        self.vectors.status(coll).map(str::to_owned)
    }

    /// The vector index, for discovery passes that reuse the stored passages.
    pub(crate) fn vector_index(&self) -> &vector::VectorIndex {
        &self.vectors
    }

    /// Takes the single write lock, saying so when another statement held it for long: that wait
    /// is otherwise indistinguishable from a slow disk.
    pub(crate) fn write_guard(&self) -> WriteHold<'_> {
        let started = std::time::Instant::now();
        let guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let wait_ms = started.elapsed().as_millis() as u64;
        if wait_ms >= 1000 {
            tracing::warn!(target: "slow_query", wait_ms, "waited for the write lock");
        }
        self.write_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        WriteHold {
            _guard: guard,
            generation: &self.write_gen,
        }
    }

    /// The write generation: even when no writer holds the lock (ADR-0050).
    pub(crate) fn write_gen(&self) -> u64 {
        self.write_gen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Records a slow statement: counts it and keeps the last 100 for `SHOW SLOW` (NFR-07).
    /// The caller passes the text already masked of secrets.
    pub fn record_slow(&self, statement: &str, elapsed_ms: u64) {
        self.slow_queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut q = self.slow_log.lock().unwrap_or_else(|p| p.into_inner());
        if q.len() == SLOW_LOG_CAP {
            q.pop_back();
        }
        q.push_front((self.now_rfc3339(), elapsed_ms, statement.to_owned()));
    }

    /// The recent slow statements, newest first: (time, milliseconds, statement).
    pub(crate) fn slow_statements(&self) -> Vec<(String, u64, String)> {
        let q = self.slow_log.lock().unwrap_or_else(|p| p.into_inner());
        q.iter().cloned().collect()
    }

    fn now_rfc3339(&self) -> String {
        time::rfc3339(self.clock.now())
    }

    fn dispatch(
        &self,
        ctx: &Ctx<'_>,
        stmt: &Statement,
        session: &mut Session,
        io: Option<&mut dyn BinaryIo>,
    ) -> Result<Outcome, DbError> {
        use crate::fql::Stmt;
        match &stmt.kind {
            Stmt::Insert {
                collection,
                records,
            } => durable(ctx, records::insert(ctx, collection, records, io)),
            Stmt::Find(f) => {
                if let Some(kind) = f.kind {
                    find_kinds::run(ctx, kind, f)
                } else {
                    records::find(ctx, f)
                }
            }
            Stmt::Get {
                collection,
                id,
                ret,
            } => records::get(ctx, collection, id, ret),
            Stmt::ShowOntology { collection } => {
                kg::validate::show_ontology(ctx, collection.as_deref())
            }
            Stmt::CheckGraph {
                collection,
                kind,
                top,
            } => {
                let lang = session.lang(stmt.options.language.as_deref());
                let top = top
                    .as_ref()
                    .map(|a| ctx.bind_u64(a))
                    .transpose()?
                    .map(|n| n as usize);
                kg::validate::check_graph(ctx, lang, collection.as_deref(), kind.as_deref(), top)
            }
            Stmt::Discover {
                collection,
                kind,
                top,
            } => {
                let lang = session.lang(stmt.options.language.as_deref());
                let top = top
                    .as_ref()
                    .map(|a| ctx.bind_u64(a))
                    .transpose()?
                    .map_or(100, |n| (n as usize).min(1000));
                discover::discover(ctx, lang, collection.as_deref(), kind.as_deref(), top)
            }
            Stmt::Related {
                collection,
                id,
                top,
            } => {
                let lang = session.lang(stmt.options.language.as_deref());
                let top = top
                    .as_ref()
                    .map(|a| ctx.bind_u64(a))
                    .transpose()?
                    .map_or(10, |n| (n as usize).min(100));
                let s = ctx.bind_str(id)?;
                let uid = crate::id::parse_id(&s)
                    .ok_or_else(|| DbError::new("4QL-ID-INVALID", &[("name", s)]))?;
                discover::related(ctx, lang, collection, uid, top)
            }
            Stmt::Evidence(cmd) => evidence::run(ctx, cmd),
            Stmt::Derive(cmd) => durable(ctx, derive_admin::run(ctx, cmd)),
            Stmt::ProveInsight { collection, id } => evidence::prove_insight(ctx, collection, id),
            Stmt::ProveRecord {
                collection,
                id,
                payload,
            } => evidence::prove_record(ctx, collection, id, *payload),
            Stmt::ProveAbsence { collection, id } => evidence::prove_absence(ctx, collection, id),
            Stmt::ProveFind { find, payload } => evidence::prove_find(ctx, find, *payload),
            Stmt::Update {
                scope,
                target,
                if_version,
                expect,
                max,
                actions,
                join,
            } => durable(
                ctx,
                records::update(
                    ctx,
                    scope,
                    target,
                    if_version.as_ref(),
                    expect.as_ref(),
                    max.as_ref(),
                    actions,
                    join.as_deref(),
                    io,
                ),
            ),
            Stmt::Delete {
                scope,
                target,
                expect,
                max,
                join,
            } => durable(
                ctx,
                records::delete(
                    ctx,
                    scope,
                    target,
                    expect.as_ref(),
                    max.as_ref(),
                    join.as_deref(),
                ),
            ),

            Stmt::GraphWrite {
                text,
                expect,
                max,
                force,
            } => durable(
                ctx,
                records::graph_write(ctx, text, expect.as_ref(), max.as_ref(), (*force).into()),
            ),
            Stmt::FetchBinary {
                collection,
                id,
                range,
                ..
            } => records::fetch(ctx, collection, id, range.as_ref(), io),
            Stmt::Set(setting) => admin::set(ctx, setting, session),
            other => admin::run(ctx, other),
        }
    }
}

/// Execution context of one statement.
pub(crate) struct Ctx<'a> {
    pub engine: &'a Engine,
    pub params: &'a Params,
    pub verbosity: Verbosity,
    /// Set when the client or the query timeout asked to cancel (FR-70, D9).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Ctx<'_> {
    /// Graph limits of the engine plus this statement's cancel flag.
    pub fn graph_limits(&self) -> crate::cypher::Limits {
        crate::cypher::Limits {
            cancel: self.cancel.clone(),
            ..self.engine.cfg.graph_limits.clone()
        }
    }

    /// True when cancellation was requested (FR-70) or the server is shutting down.
    pub fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            || self
                .engine
                .stopping
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn bind(&self, a: &crate::fql::Arg) -> Result<Value, DbError> {
        match a {
            crate::fql::Arg::Lit(v) => Ok(v.clone()),
            crate::fql::Arg::Param(n, at) => self.params.get(n).cloned().ok_or_else(|| {
                let mut e = DbError::new("4QL-PARAM-MISSING", &[("name", n.clone())]);
                e.span = Some((*at, n.len() + 1));
                e
            }),
        }
    }

    pub fn bind_str(&self, a: &crate::fql::Arg) -> Result<String, DbError> {
        match self.bind(a)? {
            Value::String(s) => Ok(s),
            other => Err(DbError::new(
                "4QL-VALUE",
                &[("detail", format!("text expected, got {other}"))],
            )),
        }
    }

    pub fn bind_u64(&self, a: &crate::fql::Arg) -> Result<u64, DbError> {
        self.bind(a)?.as_u64().ok_or_else(|| {
            DbError::new(
                "4QL-VALUE",
                &[("detail", "non-negative integer expected".into())],
            )
        })
    }

    pub fn now(&self) -> String {
        time::rfc3339(self.engine.clock.now())
    }
}

/// The write lock, held; the generation becomes even again when it is released.
pub(crate) struct WriteHold<'a> {
    _guard: std::sync::MutexGuard<'a, ()>,
    generation: &'a std::sync::atomic::AtomicU64,
}

impl Drop for WriteHold<'_> {
    fn drop(&mut self) {
        // Runs before `_guard` is released: no other writer can start in between.
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn required_role(s: &crate::fql::Stmt) -> Role {
    use crate::fql::Stmt::*;
    match s {
        Find(_)
        | Get { .. }
        | FetchBinary { .. }
        | Cypher { .. }
        | Describe { .. }
        | ShowCollections
        | ShowIndexes { .. }
        | Help { .. }
        | Stats
        | Discover { .. }
        | ShowOntology { .. }
        | CheckGraph { .. }
        | Related { .. }
        | ProveRecord { .. }
        | ProveAbsence { .. }
        | ProveFind { .. }
        | Evidence(crate::fql::EvidenceCmd::Status)
        | Derive(crate::fql::DeriveCmd::Status | crate::fql::DeriveCmd::ShowRules { .. })
        | Set(_) => Role::Read,
        GraphWrite { force, .. } if *force => Role::Admin,
        GraphWrite { .. } => Role::Write,
        // It appends a leaf to the log.
        ProveInsight { .. } => Role::Write,
        Insert { .. } => Role::Write,
        Update { scope, .. } | Delete { scope, .. } if scope.is_multi() => Role::Admin,
        Update { .. } | Delete { .. } => Role::Write,
        _ => Role::Admin,
    }
}

/// True for statements whose scope addresses more than one collection (audit, FR-69).
fn mass_scope(s: &crate::fql::Stmt) -> bool {
    matches!(
        s,
        crate::fql::Stmt::Update { scope, .. } | crate::fql::Stmt::Delete { scope, .. }
            if scope.is_multi()
    ) || matches!(s, crate::fql::Stmt::GraphWrite { force, .. } if *force)
}

// FR-77/D8: `find_multi` shares `&Engine` and `&Ctx` across scoped threads.
const _: () = {
    const fn assert_sync<T: Sync>() {}
    assert_sync::<Engine>();
};

/// Number of entries of the ontology catalog (classes + predicates), for tests and tooling.
pub fn kg_len() -> u64 {
    (kg::ontology::CLASSES.len() + kg::ontology::PREDICATES.len()) as u64
}

/// Acknowledges a write only after a shared fsync covers its commit (group commit, NFR-03).
fn durable(ctx: &Ctx<'_>, done: Result<Outcome, DbError>) -> Result<Outcome, DbError> {
    let out = done?;
    ctx.engine.barrier()?;
    Ok(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
mod audit_tests {
    use super::*;

    // @fr FR-69 @id TEST-UNIT-audit-090 @type UNIT
    #[test]
    fn mass_scope_matches_only_multi_scope_writes() {
        let up = crate::fql::parse("UPDATE * WHERE DOC.x = 1 SET DOC.y = 2").unwrap();
        assert!(mass_scope(&up.kind));
        let one = crate::fql::parse("UPDATE books WHERE DOC.x = 1 SET DOC.y = 2").unwrap();
        assert!(!mass_scope(&one.kind));
        let del = crate::fql::parse("DELETE FROM a, b WHERE DOC.x = 1").unwrap();
        assert!(mass_scope(&del.kind));
        let get = crate::fql::parse("FIND IN books").unwrap();
        assert!(!mass_scope(&get.kind));
    }
}
