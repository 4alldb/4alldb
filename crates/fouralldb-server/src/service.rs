// SPDX-License-Identifier: AGPL-3.0-only
//! TCP/TLS service: connections, sessions, authentication, statement execution with binary
//! streaming, limits and graceful shutdown (FR-53..FR-58, UC-14, UC-20).

use crate::config::Config;
use crate::edition::{Community, Edition};
use crate::http;
use fouralldb_core::engine::{
    BinaryIo, DEFAULT_DATABASE, DbError, DownloadMeta, Engine, EngineConfig, Host, Outcome, Params,
    Session,
};
use fouralldb_core::fql::{self, Format, Role, Verbosity};
use fouralldb_core::i18n::Lang;
use fouralldb_core::render;
use fouralldb_proto::{Frame, HEADER_LEN, Kind, PROTOCOL_VERSION, parse_header};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, watch};

/// Rows per RESULT frame (FR-56).
const BATCH_ROWS: usize = 500;
/// Fixed delay before answering a failed login (brute force).
pub(crate) const AUTH_DELAY: Duration = Duration::from_millis(300);

/// Startup failure with a stable code and catalog arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartError {
    /// Stable code (`SRV-PORT-IN-USE`, `SRV-CONFIG`, `SRV-TLS-REQUIRED`, `SRV-FORMAT-NEWER`, ...).
    pub code: String,
    /// Catalog arguments.
    pub args: Vec<(String, String)>,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:?}", self.code, self.args)
    }
}

impl From<DbError> for StartError {
    fn from(e: DbError) -> Self {
        StartError {
            code: e.code,
            args: e.args,
        }
    }
}

/// A running server.
pub struct Running {
    /// Bound address.
    pub addr: SocketAddr,
    /// Bound address of the HTTP API, when `http_port` is set.
    pub http_addr: Option<SocketAddr>,
    /// The engine (tests, stats).
    pub engine: Arc<Engine>,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl Running {
    /// Graceful shutdown (OR-03): stop accepting, refuse new statements, wait for running ones.
    pub async fn stop(self) {
        peer_gone(self.shutdown.send(true), "shutdown signal");
        peer_gone(self.task.await, "server task");
    }

    /// Waits until the server stops by itself (shutdown signal from elsewhere).
    pub async fn wait(self) {
        peer_gone(self.task.await, "server task");
    }

    /// Requests a shutdown without waiting.
    pub fn trigger_shutdown(&self) {
        peer_gone(self.shutdown.send(true), "shutdown signal");
    }
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

fn tls_acceptor(cfg: &Config) -> Result<Option<tokio_rustls::TlsAcceptor>, StartError> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    let (Some(cert), Some(key)) = (&cfg.tls_cert, &cfg.tls_key) else {
        return Ok(None);
    };
    let bad = |d: String| StartError {
        code: "SRV-CONFIG".into(),
        args: vec![("detail".into(), d)],
    };
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| bad(format!("tls_cert: {e}")))?
        .collect::<Result<_, _>>()
        .map_err(|e| bad(format!("tls_cert: {e}")))?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| bad(format!("tls_key: {e}")))?;
    // aws-lc-rs offers the hybrid X25519MLKEM768 group first and falls back to X25519 for clients
    // that lack it (ADR-0045; it replaces the ring provider of ADR-0011).
    #[allow(
        deprecated,
        reason = "rustls builder_with_provider is flagged deprecated; the provider is chosen in ADR-0045"
    )]
    let sc = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| bad(e.to_string()))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|e| bad(format!("tls: {e}")))?;
    Ok(Some(tokio_rustls::TlsAcceptor::from(Arc::new(sc))))
}

/// Starts the service (UC-20): opens the data directory, bootstraps the first admin (ADR-0009),
/// binds the port and accepts connections.
pub async fn start(
    cfg: Config,
    bootstrap: Option<(String, String)>,
) -> Result<Running, StartError> {
    start_edition(cfg, bootstrap, &Community).await
}

/// [`start`] with the features of another edition.
pub async fn start_edition(
    cfg: Config,
    bootstrap: Option<(String, String)>,
    edition: &dyn Edition,
) -> Result<Running, StartError> {
    let invalid = |e: crate::config::ConfigError| StartError {
        code: e.code.into(),
        args: vec![
            ("detail".into(), format!("{}: {}", e.key, e.detail)),
            ("address".into(), cfg.bind.clone()),
        ],
    };
    cfg.validate().map_err(invalid)?;
    let mut ecfg = EngineConfig {
        doc_limits: fouralldb_core::doc::DocLimits {
            max_size: cfg.max_document_size,
            ..Default::default()
        },
        default_compression: fouralldb_core::blob::Level::parse(&cfg.default_compression)
            .unwrap_or(fouralldb_core::blob::Level::Balanced),
        workers: if cfg.workers == 0 {
            std::thread::available_parallelism().map_or(4, |n| n.get())
        } else {
            cfg.workers
        },
        max_result_rows: cfg.max_result_rows,
        max_affected: cfg.max_affected,
        db_cache_bytes: cfg.db_cache_mib << 20,
        storage: match cfg.storage_layout.as_str() {
            "segmented" => fouralldb_core::engine::StorageLayout::Segmented {
                segment_mib: cfg.storage_segment_mib,
            },
            _ => fouralldb_core::engine::StorageLayout::File,
        },
        evidence: match cfg.evidence.as_str() {
            "off" => fouralldb_core::engine::EvidenceMode::Off,
            _ => fouralldb_core::engine::EvidenceMode::Enforce,
        },
        evidence_checkpoint_every: cfg.evidence_checkpoint_every,
        derive: match cfg.derive.as_str() {
            "off" => fouralldb_core::engine::DeriveMode::Off,
            "auto" => fouralldb_core::engine::DeriveMode::Auto,
            _ => fouralldb_core::engine::DeriveMode::Suggest,
        },
        note_graph: cfg.note_graph != "off",
        ..EngineConfig::default()
    };
    edition.engine_config(&cfg, &mut ecfg).map_err(invalid)?;
    // Startup only: nothing else runs on this runtime yet, so a plain scoped thread is enough
    // (it also works on a current-thread runtime, unlike `block_in_place`).
    let data_dir = cfg
        .storage_path
        .clone()
        .unwrap_or_else(|| cfg.data_dir.clone());
    let dbs: Arc<dyn Host> = std::thread::scope(|sc| {
        sc.spawn(|| edition.open(&data_dir, ecfg, &cfg))
            .join()
            .unwrap_or_else(|p| std::panic::resume_unwind(p))
    })?;
    let engine = dbs.default_engine().clone();
    let probe = fouralldb_core::engine::probe_storage(engine.dir());
    if let Some(warn) = probe.warning {
        let key = if warn == "storage.remote" {
            "storage.remote"
        } else {
            "storage.degraded"
        };
        let msg = log_msg(
            &cfg,
            key,
            &[
                ("write_ms", format!("{:.2}", probe.write_fsync_ms)),
                ("read_ms", format!("{:.2}", probe.read_ms)),
            ],
        );
        tracing::warn!(target: "4alldbd", "{}", msg);
    }
    engine.set_storage_probe(probe);
    if engine.user_count()? == 0 {
        match bootstrap {
            Some((u, p)) => {
                let e2 = engine.clone();
                tokio::task::spawn_blocking(move || e2.bootstrap_admin(&u, &p))
                    .await
                    .map_err(|e| StartError {
                        code: "SRV-STORAGE".into(),
                        args: vec![("detail".into(), e.to_string())],
                    })??;
                tracing::info!(target: "4alldbd", "{}", log_msg(&cfg, "log.bootstrap", &[]));
            }
            None => tracing::warn!(target: "4alldbd", "{}", log_msg(&cfg, "log.no_users", &[])),
        }
    }
    let tls = tls_acceptor(&cfg)?;
    let (listener, addr) = bind(&cfg, "port", cfg.port).await?;
    let http = match cfg.http_port {
        Some(port) => Some(bind(&cfg, "http_port", port).await?),
        None => None,
    };
    tracing::info!(target: "4alldbd", "{}", log_msg(&cfg, "log.ready", &[("address", addr.to_string()), ("version", env!("CARGO_PKG_VERSION").into())]));
    let (tx, rx) = watch::channel(false);
    let cfg = Arc::new(cfg);
    let http_addr = http.as_ref().map(|(_, a)| *a);
    let http = match http {
        Some((l, a)) => {
            let state = http::State::new(dbs.clone(), cfg.clone(), edition)?;
            tracing::info!(target: "4alldbd", "{}", log_msg(&cfg, "log.ready", &[("address", a.to_string()), ("version", env!("CARGO_PKG_VERSION").into())]));
            Some((l, Arc::new(state)))
        }
        None => None,
    };
    let task = tokio::spawn(accept_loop(
        listener,
        http,
        tls,
        dbs,
        edition.name(),
        cfg,
        rx,
    ));
    Ok(Running {
        addr,
        http_addr,
        engine,
        shutdown: tx,
        task,
    })
}

/// Binds one of the two listeners; `key` is the setting a failure names.
async fn bind(cfg: &Config, key: &str, port: u16) -> Result<(TcpListener, SocketAddr), StartError> {
    let err = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            StartError {
                code: "SRV-PORT-IN-USE".into(),
                args: vec![
                    ("port".into(), port.to_string()),
                    ("address".into(), cfg.bind.clone()),
                    ("key".into(), key.into()),
                    ("flag".into(), key.replace('_', "-")),
                    (
                        "env".into(),
                        format!("FOURALLDB_{}", key.to_ascii_uppercase()),
                    ),
                ],
            }
        } else {
            StartError {
                code: "SRV-CONFIG".into(),
                args: vec![("detail".into(), format!("bind {}:{port}: {e}", cfg.bind))],
            }
        }
    };
    let listener = TcpListener::bind((cfg.bind.as_str(), port))
        .await
        .map_err(err)?;
    let addr = listener.local_addr().map_err(err)?;
    Ok((listener, addr))
}

/// Consumes the change queue of every open database (ADR-0040), a bounded batch each, so a long
/// queue never holds the writer lock for long.
fn derive_all(dbs: &dyn Host) -> Result<(), DbError> {
    for e in dbs.open_engines() {
        e.derive_step(256)?;
    }
    Ok(())
}

fn save_all(dbs: &dyn Host) -> Result<(), DbError> {
    for e in dbs.open_engines() {
        e.save_indexes()?;
    }
    Ok(())
}

fn log_msg(cfg: &Config, key: &str, args: &[(&str, String)]) -> String {
    let lang = Lang::parse(&cfg.default_language).unwrap_or(Lang::EnUs);
    fouralldb_core::i18n::t(lang, key, args)
}

/// The next connection of an optional listener.
async fn accept_on(
    l: Option<&TcpListener>,
) -> std::io::Result<(tokio::net::TcpStream, SocketAddr)> {
    match l {
        Some(l) => l.accept().await,
        None => std::future::pending().await,
    }
}

async fn accept_loop(
    listener: TcpListener,
    http: Option<(TcpListener, Arc<http::State>)>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    dbs: Arc<dyn Host>,
    edition: &'static str,
    cfg: Arc<Config>,
    mut stop: watch::Receiver<bool>,
) {
    let slots = Arc::new(Semaphore::new(cfg.max_connections));
    let mut conns = tokio::task::JoinSet::new();
    let mut save_tick = tokio::time::interval(Duration::from_secs(300));
    save_tick.tick().await;
    let mut derive_tick = tokio::time::interval(Duration::from_millis(250));
    let mut save_job: Option<tokio::task::JoinHandle<()>> = None;
    let mut derive_job: Option<tokio::task::JoinHandle<()>> = None;
    let (http_listener, http_state) = http.unzip();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = save_tick.tick() => {
                if let Some(state) = &http_state {
                    state.sweep().await;
                }
                // OR-07: save the vector graphs of every open database at intervals. Off this
                // loop: writing a graph of hundreds of MB must not hold back new connections.
                if save_job.as_ref().is_none_or(tokio::task::JoinHandle::is_finished) {
                    let d = dbs.clone();
                    save_job = Some(tokio::task::spawn_blocking(move || {
                        if let Err(err) = save_all(d.as_ref()) {
                            tracing::warn!(code = %err.code, "periodic index save failed");
                        }
                    }));
                }
            }
            _ = derive_tick.tick() => {
                // One step at a time, off this loop: a maturation pass over a big collection
                // takes minutes and must not hold back new connections.
                if derive_job.as_ref().is_none_or(tokio::task::JoinHandle::is_finished) {
                    let d = dbs.clone();
                    derive_job = Some(tokio::task::spawn_blocking(move || {
                        if let Err(err) = derive_all(d.as_ref()) {
                            tracing::warn!(code = %err.code, "derived-layer step failed");
                        }
                    }));
                }
            }
            // A finished task stays in the set until joined.
            Some(_) = conns.join_next() => {}
            (accepted, api) = async {
                tokio::select! {
                    a = listener.accept() => (a, None),
                    a = accept_on(http_listener.as_ref()) => (a, http_state.clone()),
                }
            } => {
                let Ok((tcp, peer)) = accepted else { continue };
                let _ = tcp.set_nodelay(true);
                let permit = slots.clone().try_acquire_owned();
                let (dbs, cfg, tls, stop) = (dbs.clone(), cfg.clone(), tls.clone(), stop.clone());
                conns.spawn(async move {
                    let stream: Box<dyn Io> = match tls {
                        Some(acc) => match tokio::time::timeout(Duration::from_secs(10), acc.accept(tcp)).await {
                            Ok(Ok(s)) => Box::new(s),
                            _ => return,
                        },
                        None => Box::new(tcp),
                    };
                    match (permit, api) {
                        (permit, Some(state)) => http::serve(stream, state, stop, permit.is_err()).await,
                        (Ok(p), None) => {
                            connection(stream, dbs, edition, cfg, stop).await;
                            drop(p);
                        }
                        (Err(_), None) => refuse(stream, &cfg).await,
                    }
                    tracing::debug!(target: "4alldbd", %peer, "connection closed");
                });
            }
        }
    }
    drop((listener, http_listener));
    let grace = Duration::from_secs(cfg.shutdown_grace_secs);
    let _ = tokio::time::timeout(grace, async { while conns.join_next().await.is_some() {} }).await;
    // What still runs after the grace (a statement, an index load) stops at its next check, so
    // every database is closed cleanly instead of killed in the middle of the work.
    for e in dbs.open_engines() {
        e.stop_work();
    }
    conns.abort_all();
    for job in [save_job, derive_job].into_iter().flatten() {
        let _ = tokio::time::timeout(Duration::from_secs(5), job).await;
    }
    let d = dbs.clone();
    if let Ok(Err(err)) = tokio::task::spawn_blocking(move || save_all(d.as_ref())).await {
        tracing::error!(target: "4alldbd", code = %err.code, "saving vector indexes failed");
    }
    tracing::info!(target: "4alldbd", "{}", log_msg(&cfg, "log.stopped", &[]));
}

async fn refuse(mut s: Box<dyn Io>, cfg: &Config) {
    let lang = Lang::parse(&cfg.default_language).unwrap_or(Lang::EnUs);
    let e = render::error_json(&DbError::new("SRV-CONN-LIMIT", &[]), "", lang);
    peer_gone(
        s.write_all(&Frame::new(Kind::Error, 0, e.to_string().into_bytes()).encode())
            .await,
        "273",
    );
    let _ = s.shutdown().await;
}

async fn read_frame(
    r: &mut (impl AsyncRead + Unpin),
) -> std::io::Result<Result<Frame, fouralldb_proto::ProtoError>> {
    let mut h = [0u8; HEADER_LEN];
    r.read_exact(&mut h).await?;
    let (kind, request_id, len) = match parse_header(&h) {
        Ok(x) => x,
        Err(e) => return Ok(Err(e)),
    };
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).await?;
    Ok(Ok(Frame {
        kind,
        request_id,
        payload,
    }))
}

/// Messages from the reader to a running statement's upload stream.
enum DataMsg {
    Bytes(Vec<u8>),
    /// The client gave up; the text is its reason (e.g. the local file is missing).
    Abort(String),
}

/// Shared state between the connection reader and the running statement.
#[derive(Default)]
struct Pipes {
    upload: std::sync::Mutex<Option<mpsc::Sender<DataMsg>>>,
    cancelled: AtomicBool,
    /// The statement running now, so a CANCEL frame can reach it.
    running: std::sync::Mutex<Option<RunningStmt>>,
}

/// What a CANCEL needs to stop the statement being executed.
struct RunningStmt {
    /// Polled by the engine (record loops, Cypher steps).
    flag: Arc<AtomicBool>,
    /// Wakes the waiter so a pure read is answered `SRV-CANCELLED` without waiting for the engine.
    stop: Arc<tokio::sync::Notify>,
    /// Only reads that leave nothing half done are answered early (writes wait for the engine).
    early: bool,
}

/// [`BinaryIo`] over the connection: uploads are fed by DATA frames, downloads become DATA frames.
struct NetIo {
    out: mpsc::Sender<Frame>,
    id: u32,
    pipes: Arc<Pipes>,
    fetch_to: Option<String>,
    downloaded: bool,
}

struct ChannelReader {
    rx: mpsc::Receiver<DataMsg>,
    buf: Vec<u8>,
    pos: usize,
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.blocking_recv() {
                Some(DataMsg::Bytes(b)) => {
                    self.buf = b;
                    self.pos = 0;
                }
                Some(DataMsg::Abort(reason)) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        reason,
                    ));
                }
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct FrameWriter {
    out: mpsc::Sender<Frame>,
    id: u32,
    buf: Vec<u8>,
}

impl FrameWriter {
    /// Sends the buffer as DATA frames of at most 1 MiB (frames are capped at 8 MiB, FR-55).
    fn send(&mut self) -> std::io::Result<()> {
        let buf = std::mem::take(&mut self.buf);
        for chunk in buf.chunks(fouralldb_client_frame()) {
            self.out
                .blocking_send(Frame::new(Kind::Data, self.id, chunk.to_vec()))
                .map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client went away")
                })?;
        }
        Ok(())
    }
}

impl std::io::Write for FrameWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= fouralldb_client_frame() {
            self.send()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.send()
    }
}

impl Drop for FrameWriter {
    fn drop(&mut self) {
        peer_gone(self.send(), "final frame flush");
    }
}

const fn fouralldb_client_frame() -> usize {
    1 << 20
}

impl BinaryIo for NetIo {
    fn upload(
        &mut self,
        index: usize,
        source: &str,
    ) -> Result<Box<dyn std::io::Read + Send + '_>, DbError> {
        let (tx, rx) = mpsc::channel(4);
        *self.pipes.upload.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        let ready =
            json!({"index": index, "source": source, "max_frame": fouralldb_proto::MAX_PAYLOAD});
        self.out
            .blocking_send(Frame::new(
                Kind::UploadReady,
                self.id,
                ready.to_string().into_bytes(),
            ))
            .map_err(|_| DbError::new("SRV-STORAGE", &[("detail", "client went away".into())]))?;
        Ok(Box::new(ChannelReader {
            rx,
            buf: Vec::new(),
            pos: 0,
        }))
    }

    fn download(&mut self, meta: &DownloadMeta) -> Result<Box<dyn std::io::Write + '_>, DbError> {
        let start = json!({"size": meta.size, "hash": meta.hash, "media_type": meta.media_type, "name": meta.name, "to": self.fetch_to});
        self.out
            .blocking_send(Frame::new(
                Kind::DownloadStart,
                self.id,
                start.to_string().into_bytes(),
            ))
            .map_err(|_| DbError::new("SRV-STORAGE", &[("detail", "client went away".into())]))?;
        self.downloaded = true;
        Ok(Box::new(FrameWriter {
            out: self.out.clone(),
            id: self.id,
            buf: Vec::with_capacity(1 << 20),
        }))
    }
}

struct Conn {
    engine: Arc<Engine>,
    edition: &'static str,
    dbs: Arc<dyn Host>,
    hello_database: Option<String>,
    cfg: Arc<Config>,
    out: mpsc::Sender<Frame>,
    session: Option<Session>,
    hello_lang: Option<String>,
    default_lang: Lang,
}

impl Conn {
    fn lang(&self, stmt: Option<&str>) -> Lang {
        let session = self.session.as_ref().and_then(|s| s.language.clone());
        fouralldb_core::i18n::resolve(
            stmt.or(session.as_deref()),
            self.hello_lang.as_deref(),
            Some(self.default_lang.tag()),
        )
        .0
    }

    async fn send(&self, kind: Kind, id: u32, v: &Value) -> bool {
        self.out
            .send(Frame::new(kind, id, v.to_string().into_bytes()))
            .await
            .is_ok()
    }

    async fn error(&self, id: u32, e: &DbError, stmt: &str, lang: Lang, format: Format) -> bool {
        let mut v = render::error_json(e, stmt, lang);
        if format == Format::Text
            && let Value::Object(m) = &mut v
        {
            m.insert("rendered".into(), json!(render::error_text(e, stmt, lang)));
        }
        self.send(Kind::Error, id, &v).await
    }
}

async fn connection(
    stream: Box<dyn Io>,
    dbs: Arc<dyn Host>,
    edition: &'static str,
    cfg: Arc<Config>,
    mut stop: watch::Receiver<bool>,
) {
    let engine = dbs.default_engine().clone();
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (out, mut out_rx) = mpsc::channel::<Frame>(16);
    let writer = tokio::spawn(async move {
        while let Some(f) = out_rx.recv().await {
            if wr.write_all(&f.encode()).await.is_err() {
                break;
            }
            if out_rx.is_empty() && wr.flush().await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    let default_lang = Lang::parse(&cfg.default_language).unwrap_or(Lang::EnUs);
    let mut c = Conn {
        engine,
        edition,
        dbs,
        hello_database: None,
        cfg,
        out,
        session: None,
        hello_lang: None,
        default_lang,
    };
    let pipes = Arc::new(Pipes::default());
    let mut greeted = false;
    let mut running: Option<tokio::task::JoinHandle<Option<Session>>> = None;
    loop {
        let frame = tokio::select! {
            biased;
            _ = stop.changed() => {
                // Finish the running statement, then close (OR-03).
                if let Some(h) = running.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(c.cfg.shutdown_grace_secs), h).await;
                }
                break;
            }
            f = read_frame(&mut rd) => f,
        };
        let frame = match frame {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                let mut d = DbError::new("PROTO-FRAME", &[("detail", e.to_string())]);
                d.detail = e.to_string();
                c.error(0, &d, "", c.lang(None), Format::Json).await;
                break;
            }
            Err(_) => break,
        };
        match frame.kind {
            Kind::Data => {
                let tx = pipes
                    .upload
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                if let Some(tx) = tx {
                    peer_gone(tx.send(DataMsg::Bytes(frame.payload)).await, "upload data");
                }
                continue;
            }
            Kind::End => {
                pipes
                    .upload
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                continue;
            }
            Kind::Cancel => {
                pipes.cancelled.store(true, Ordering::SeqCst);
                let tx = pipes
                    .upload
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                if tx.is_none() {
                    // No upload in progress: the cancel is for the statement that is running.
                    let running = pipes.running.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(r) = running.as_ref() {
                        r.flag.store(true, Ordering::Relaxed);
                        if r.early {
                            r.stop.notify_one();
                        }
                    }
                }
                if let Some(tx) = tx {
                    // The client says why in {"reason": ...}; an empty cancel keeps the generic text.
                    let reason = serde_json::from_slice::<Value>(&frame.payload)
                        .ok()
                        .and_then(|v| v["reason"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| "upload cancelled".to_owned());
                    peer_gone(tx.send(DataMsg::Abort(reason)).await, "upload abort");
                }
                continue;
            }
            _ => {}
        }
        // Statements run one at a time per connection (protocol §order); SET changes apply after.
        if let Some(h) = running.take()
            && let Ok(Some(s)) = h.await
            && c.session.is_some()
        {
            c.session = Some(s);
        }
        let payload: Value = match serde_json::from_slice(&frame.payload) {
            Ok(v) => v,
            Err(_) => {
                c.error(
                    frame.request_id,
                    &DbError::new("PROTO-FRAME", &[("detail", "payload is not JSON".into())]),
                    "",
                    c.lang(None),
                    Format::Json,
                )
                .await;
                continue;
            }
        };
        match (frame.kind, greeted, c.session.is_some()) {
            (Kind::Hello, false, _) => {
                if payload["protocol"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
                    let e = DbError::new(
                        "PROTO-VERSION",
                        &[("version", payload["protocol"].to_string())],
                    );
                    c.error(0, &e, "", c.lang(None), Format::Json).await;
                    break;
                }
                greeted = true;
                let asked = payload["language"].as_str().map(str::to_owned);
                let mut warnings = Vec::new();
                match asked.as_deref().map(Lang::parse) {
                    Some(Some(l)) => c.hello_lang = Some(l.tag().into()),
                    Some(None) => {
                        let name = asked.clone().unwrap_or_default();
                        warnings.push(json!({"code": "I18N-FALLBACK", "message": fouralldb_core::i18n::t(c.default_lang, "err.I18N-FALLBACK", &[("name", name), ("lang", c.default_lang.tag().into())])}));
                    }
                    None => {}
                }
                // Optional starting database (FR-85); checked when the first statement runs.
                c.hello_database = payload["database"].as_str().map(str::to_owned);
                let database = c
                    .hello_database
                    .clone()
                    .unwrap_or_else(|| DEFAULT_DATABASE.into());
                let mut storage = json!({"tolerance": "local"});
                if let Some(p) = c.engine.storage_probe() {
                    storage = fouralldb_core::engine::probe_json(Some(p));
                    if let Some(code) = p.warning {
                        let key = if code == "storage.remote" {
                            "storage.remote"
                        } else {
                            "storage.degraded"
                        };
                        let msg = fouralldb_core::i18n::t(
                            c.lang(None),
                            key,
                            &[
                                ("write_ms", format!("{:.2}", p.write_fsync_ms)),
                                ("read_ms", format!("{:.2}", p.read_ms)),
                            ],
                        );
                        warnings.push(json!({"code": code, "message": msg}));
                    }
                }
                let ack = json!({"protocol": PROTOCOL_VERSION, "server": env!("CARGO_PKG_VERSION"), "edition": c.edition, "language": c.lang(None).tag(), "auth": ["password", "token"], "database": database, "storage": storage, "warnings": warnings});
                c.send(Kind::HelloAck, 0, &ack).await;
            }
            (Kind::Hello, true, _) => {
                c.error(
                    0,
                    &DbError::new("PROTO-FRAME", &[("detail", "HELLO sent twice".into())]),
                    "",
                    c.lang(None),
                    Format::Json,
                )
                .await;
            }
            (_, false, _) => {
                c.error(
                    0,
                    &DbError::new("PROTO-FRAME", &[("detail", "HELLO expected".into())]),
                    "",
                    c.lang(None),
                    Format::Json,
                )
                .await;
                break;
            }
            (Kind::Auth, true, false) => {
                let host = c.dbs.clone();
                let p2 = payload.clone();
                let database = c
                    .hello_database
                    .clone()
                    .unwrap_or_else(|| DEFAULT_DATABASE.into());
                let result = tokio::task::spawn_blocking(move || match p2["token"].as_str() {
                    Some(t) => host
                        .authenticate_token_in(&database, t)
                        .and_then(|(user, role)| {
                            if host.may_log_in_database(&database, &user) {
                                Ok((user, role))
                            } else {
                                Err(DbError::new("AUTH-FAILED", &[]))
                            }
                        }),
                    None if !host.may_log_in_database(
                        &database,
                        p2["user"].as_str().unwrap_or_default(),
                    ) =>
                    {
                        Err(DbError::new("AUTH-FAILED", &[]))
                    }
                    None => {
                        let user = p2["user"].as_str().unwrap_or_default().to_owned();
                        host.authenticate_in(
                            &database,
                            &user,
                            p2["password"].as_str().unwrap_or_default(),
                        )
                        .map(|r| (user, r))
                    }
                })
                .await;
                match result {
                    Ok(Ok((user, role))) => {
                        c.session = Some(Session {
                            user,
                            role,
                            language: None,
                            verbosity: Verbosity::Brief,
                            format: Format::Json,
                            database: c
                                .hello_database
                                .clone()
                                .unwrap_or_else(|| DEFAULT_DATABASE.into()),
                        });
                        c.send(
                            Kind::Done,
                            0,
                            &json!({"status": "ok", "role": role.as_str()}),
                        )
                        .await;
                    }
                    _ => {
                        tokio::time::sleep(AUTH_DELAY).await;
                        c.error(
                            0,
                            &DbError::new("AUTH-FAILED", &[]),
                            "",
                            c.lang(None),
                            Format::Json,
                        )
                        .await;
                        break;
                    }
                }
            }
            (Kind::Query, true, authed) => {
                if *stop.borrow() {
                    c.error(
                        frame.request_id,
                        &DbError::new("SRV-SHUTDOWN", &[]),
                        "",
                        c.lang(None),
                        Format::Json,
                    )
                    .await;
                    break;
                }
                pipes.cancelled.store(false, Ordering::SeqCst);
                running = run_query(
                    &mut c,
                    frame.request_id,
                    payload,
                    if authed { Auth::Yes } else { Auth::No },
                    pipes.clone(),
                )
                .await;
                if c.out.is_closed() {
                    break;
                }
            }
            _ => {
                c.error(
                    frame.request_id,
                    &DbError::new(
                        "PROTO-FRAME",
                        &[("detail", format!("unexpected {:?}", frame.kind))],
                    ),
                    "",
                    c.lang(None),
                    Format::Json,
                )
                .await;
            }
        }
    }
    if let Some(h) = running.take() {
        let _ = h.await;
    }
    drop(c);
    let _ = writer.await;
}

/// Validates and starts one statement. Returns a handle when the statement keeps running in the
/// background (so the reader can feed its upload); `None` when it finished or failed immediately.
async fn run_query(
    c: &mut Conn,
    id: u32,
    payload: Value,
    auth: Auth,
    pipes: Arc<Pipes>,
) -> Option<tokio::task::JoinHandle<Option<Session>>> {
    let text = payload["text"].as_str().unwrap_or_default().to_owned();
    let lang_opt = payload["language"].as_str().map(str::to_owned);
    let format = if payload["format"].as_str() == Some("text") {
        Format::Text
    } else {
        Format::Json
    };
    // Untrusted: keep it in a sane range so a hostile value cannot blow up rendering.
    let width = payload["width"].as_u64().map(|w| w.clamp(20, 500) as usize);
    let mut stmt = match parse_statement(c.dbs.as_ref(), &c.cfg, &text) {
        Ok(s) => s,
        Err((e, echo)) => {
            let lang = c.lang(lang_opt.as_deref());
            c.error(id, &e, echo, lang, format).await;
            return None;
        }
    };
    if let Some(v) = payload["verbosity"].as_str().and_then(Verbosity::parse) {
        stmt.options.verbosity.get_or_insert(v);
    }
    let lang = c.lang(stmt.options.language.as_deref().or(lang_opt.as_deref()));
    let is_help = matches!(stmt.kind, fql::Stmt::Help { .. });
    if auth == Auth::No && !is_help {
        c.error(id, &DbError::new("AUTH-REQUIRED", &[]), &text, lang, format)
            .await;
        return None;
    }
    let session = match &c.session {
        Some(s) => {
            let mut s = s.clone();
            // Role changes apply from the next statement (UC-15 1.3.4).
            if let Ok(Some(r)) = c.engine.role_of(&s.user) {
                s.role = r;
            }
            s
        }
        None => Session {
            user: String::new(),
            role: Role::Read,
            language: c.hello_lang.clone(),
            verbosity: Verbosity::Brief,
            format: Format::Json,
            database: c
                .hello_database
                .clone()
                .unwrap_or_else(|| DEFAULT_DATABASE.into()),
        },
    };
    let params: Params = payload["params"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let fetch_to = match &stmt.kind {
        fql::Stmt::FetchBinary { to: Some(a), .. } => match a {
            fql::Arg::Lit(Value::String(s)) => Some(s.clone()),
            fql::Arg::Param(n, _) => params.get(n).and_then(Value::as_str).map(str::to_owned),
            _ => None,
        },
        _ => None,
    };
    let out = c.out.clone();
    let timeout = timeout_for(&c.cfg, &stmt);
    let pipes2 = pipes.clone();
    let text2 = text.clone();
    let io = NetIo {
        out: out.clone(),
        id,
        pipes: pipes.clone(),
        fetch_to,
        downloaded: false,
    };
    let engine_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_for_handle = engine_cancel.clone();
    let stop = Arc::new(tokio::sync::Notify::new());
    *pipes.running.lock().unwrap_or_else(|p| p.into_inner()) = Some(RunningStmt {
        flag: engine_cancel.clone(),
        stop: stop.clone(),
        early: stmt.kind.cancellable_read(),
    });
    let exec = execute(Job {
        dbs: c.dbs.clone(),
        cfg: c.cfg.clone(),
        engine: c.engine.clone(),
        stmt,
        text,
        session,
        params,
        io,
        cancel: engine_cancel,
    });
    let conn_lang = lang;
    let handle = tokio::spawn(async move {
        let waited = async {
            if timeout == Duration::MAX {
                Ok(exec.await)
            } else {
                tokio::time::timeout(timeout, exec).await
            }
        };
        let joined = tokio::select! {
            j = waited => Some(j),
            () = stop.notified() => None,
        };
        pipes2
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let Some(joined) = joined else {
            // The client cancelled a pure read: tell it now; the engine thread stops by itself
            // at its next check of the flag (set by the CANCEL handler).
            let e = DbError::new("SRV-CANCELLED", &[]);
            peer_gone(
                out.send(Frame::new(
                    Kind::Error,
                    id,
                    render::error_json(&e, &text2, conn_lang)
                        .to_string()
                        .into_bytes(),
                ))
                .await,
                "cancel reply",
            );
            return None;
        };
        let Ok(Ok((result, session, io))) = joined else {
            pipes2.cancelled.store(true, Ordering::SeqCst);
            cancel_for_handle.store(true, Ordering::Relaxed);
            let e = DbError::new("SRV-TIMEOUT", &[("limit", timeout.as_secs().to_string())]);
            peer_gone(
                out.send(Frame::new(
                    Kind::Error,
                    id,
                    render::error_json(&e, &text2, conn_lang)
                        .to_string()
                        .into_bytes(),
                ))
                .await,
                "timeout reply",
            );
            return None;
        };
        if io.downloaded {
            peer_gone(
                out.send(Frame::new(Kind::End, id, b"{}".to_vec())).await,
                "download end",
            );
        }
        let lang = if session.language.is_some() {
            session.lang(None)
        } else {
            conn_lang
        };
        match result {
            Ok(mut o) => {
                if pipes2.cancelled.load(Ordering::SeqCst) {
                    o.status = fouralldb_core::engine::Status::Cancelled;
                }
                send_outcome(&out, id, &o, lang, format, width).await;
            }
            Err(e) => {
                let mut v = render::error_json(&e, &text2, lang);
                if format == Format::Text
                    && let Value::Object(m) = &mut v
                {
                    m.insert(
                        "rendered".into(),
                        json!(render::error_text(&e, &text2, lang)),
                    );
                }
                peer_gone(
                    out.send(Frame::new(Kind::Error, id, v.to_string().into_bytes()))
                        .await,
                    "error reply",
                );
            }
        }
        Some(session)
    });
    Some(handle)
}

/// Size limit and syntax: what every protocol checks before running a statement.
/// An error comes with the text to echo back: none for an oversized statement.
pub(crate) fn parse_statement<'a>(
    dbs: &dyn Host,
    cfg: &Config,
    text: &'a str,
) -> Result<fql::Statement, (DbError, &'a str)> {
    if text.len() > cfg.max_statement_bytes {
        let limit = [("limit", cfg.max_statement_bytes.to_string())];
        return Err((DbError::new("SRV-STATEMENT-LIMIT", &limit), ""));
    }
    dbs.parse(text).map_err(|e| {
        let mut args = e.args;
        if !args.iter().any(|(k, _)| k == "detail") {
            args.push(("detail".into(), e.detail.clone()));
        }
        let error = DbError {
            code: e.code,
            args,
            span: Some((e.offset, e.len)),
            detail: e.detail,
        };
        (error, text)
    })
}

/// Binary transfers may take as long as the file needs (FR-23, vision §10.1); other statements
/// are bounded by the query timeout.
pub(crate) fn timeout_for(cfg: &Config, stmt: &fql::Statement) -> Duration {
    let transfers = matches!(
        &stmt.kind,
        fql::Stmt::FetchBinary { .. } | fql::Stmt::Extension { .. }
    ) || matches!(&stmt.kind, fql::Stmt::Insert { records, .. } if records.iter().any(|r| r.binary.is_some()))
        || matches!(&stmt.kind, fql::Stmt::Update { actions, .. } if actions.iter().any(|a| matches!(a, fql::UpdateAction::Binary(_))));
    if transfers {
        Duration::MAX
    } else {
        Duration::from_secs(cfg.query_timeout_secs)
    }
}

/// The binary channel of one protocol.
pub(crate) trait Transfer: BinaryIo + Send + 'static {
    /// Called on the engine thread when the statement ends, even if nobody waits any more.
    fn finished(&mut self, _ok: bool) {}
}

impl Transfer for NetIo {}

/// One statement to run.
pub(crate) struct Job<T> {
    pub dbs: Arc<dyn Host>,
    pub cfg: Arc<Config>,
    pub engine: Arc<Engine>,
    pub stmt: fql::Statement,
    pub text: String,
    pub session: Session,
    pub params: Params,
    pub io: T,
    pub cancel: Arc<AtomicBool>,
}

pub(crate) type Done<T> = (Result<Outcome, DbError>, Session, T);

/// Runs a statement on a blocking thread and keeps the slow-query log (NFR-07, BR-32).
pub(crate) fn execute<T: Transfer>(job: Job<T>) -> tokio::task::JoinHandle<Done<T>> {
    tokio::task::spawn_blocking(move || {
        let Job {
            dbs,
            cfg,
            engine,
            stmt,
            text,
            mut session,
            params,
            mut io,
            cancel,
        } = job;
        let started = Instant::now();
        let r = dbs.execute(&stmt, &mut session, &params, Some(&mut io), cancel);
        let elapsed = started.elapsed();
        if elapsed > Duration::from_millis(cfg.slow_query_ms) {
            let ms = elapsed.as_millis() as u64;
            // SHOW SLOW is for the administrator, who can read the data; the journal is not.
            engine.record_slow(&fql::redact(&text, true), ms);
            let logged = fql::redact(&text, cfg.slow_query_literals);
            tracing::warn!(target: "slow_query", ms, statement = %logged, "slow statement");
        }
        io.finished(r.is_ok());
        (r, session, io)
    })
}

async fn send_outcome(
    out: &mpsc::Sender<Frame>,
    id: u32,
    o: &Outcome,
    lang: Lang,
    format: Format,
    width: Option<usize>,
) {
    let mut done = render::response_json(o, lang);
    let rows = done
        .as_object_mut()
        .and_then(|m| m.remove("rows"))
        .and_then(|r| match r {
            Value::Array(a) => Some(a),
            _ => None,
        });
    for batch in rows.unwrap_or_default().chunks(BATCH_ROWS) {
        if out
            .send(Frame::new(
                Kind::Result,
                id,
                json!({"rows": batch}).to_string().into_bytes(),
            ))
            .await
            .is_err()
        {
            return;
        }
    }
    if format == Format::Text
        && let Value::Object(m) = &mut done
    {
        m.insert(
            "rendered".into(),
            json!(render::response_text_w(o, lang, width)),
        );
    }
    peer_gone(
        out.send(Frame::new(Kind::Done, id, done.to_string().into_bytes()))
            .await,
        "924",
    );
}

/// A peer that already hung up cannot get the reply or the signal: note it and move on.
fn peer_gone<T, E: std::fmt::Display>(r: Result<T, E>, site: &str) {
    if let Err(e) = r {
        tracing::debug!(site, error = %e, "peer gone");
    }
}

/// Whether the connection has passed AUTH.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Auth {
    No,
    Yes,
}
