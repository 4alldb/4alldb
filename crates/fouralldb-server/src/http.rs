// SPDX-License-Identifier: AGPL-3.0-only
//! The HTTP API (ADR-0029, contract in docs/spec/http-api.yaml): the same statements, JSON and
//! error codes as the TCP protocol, one authenticated request at a time.

use crate::config::Config;
use crate::edition::Edition;
use crate::service::{self, AUTH_DELAY, Io, Job, StartError, Transfer};
use fouralldb_core::engine::{
    BinaryIo, DEFAULT_DATABASE, DbError, DownloadMeta, Host, Outcome, Params, Session,
};
use fouralldb_core::fql::{self, Format, Role, Verbosity};
use fouralldb_core::i18n::Lang;
use fouralldb_core::render;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use uuid::Uuid;

/// Largest JSON request, the same as a TCP frame (FR-55).
const MAX_REQUEST_BYTES: usize = 8 << 20;
/// A connection that sends no request head within this time is closed: it holds a slot shared
/// with TCP.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence inside a request body.
const BODY_IDLE: Duration = Duration::from_secs(30);

type Reply = Response<BoxBody<Bytes, std::io::Error>>;

/// An upload nobody has consumed yet.
struct Upload {
    user: String,
    /// The `name` of the request; the statement must repeat it.
    name: String,
    expires: Instant,
}

fn remove(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(error = %e, "removing an upload failed");
    }
}

/// Removes large files without holding a runtime worker.
async fn discard(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let task = tokio::task::spawn_blocking(move || paths.iter().for_each(|p| remove(p)));
    if let Err(e) = task.await {
        tracing::warn!(error = %e, "removing uploads did not finish");
    }
}

/// What every HTTP connection shares.
pub(crate) struct State {
    dbs: Arc<dyn Host>,
    cfg: Arc<Config>,
    edition: &'static str,
    capabilities: &'static [&'static str],
    dir: PathBuf,
    uploads: Mutex<HashMap<Uuid, Upload>>,
    /// Bounds concurrent Argon2 checks: `Basic` costs one per request.
    passwords: Arc<Semaphore>,
}

impl State {
    /// Empties the upload directory: pending uploads do not survive a restart.
    pub(crate) fn new(
        dbs: Arc<dyn Host>,
        cfg: Arc<Config>,
        edition: &dyn Edition,
    ) -> Result<State, StartError> {
        let dir = cfg.data_dir.join("http-uploads");
        let prepare = || -> std::io::Result<()> {
            match std::fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            std::fs::create_dir_all(&dir)
        };
        prepare().map_err(|e| StartError {
            code: "SRV-STORAGE".into(),
            args: vec![("detail".into(), format!("{}: {e}", dir.display()))],
        })?;
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        Ok(State {
            dbs,
            edition: edition.name(),
            capabilities: edition.capabilities(),
            cfg,
            dir,
            uploads: Mutex::default(),
            passwords: Arc::new(Semaphore::new(workers)),
        })
    }

    fn uploads(&self) -> MutexGuard<'_, HashMap<Uuid, Upload>> {
        self.uploads.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.dir.join(id.to_string())
    }

    /// Blocking: async code uses [`discard`].
    fn remove_file(&self, id: Uuid) {
        remove(&self.path(id));
    }

    /// Takes an upload of `user` out of the registry; expired and foreign ones are not found.
    fn take(&self, id: Uuid, user: &str) -> Option<Upload> {
        let mut all = self.uploads();
        let found = all.get(&id)?;
        if found.user != user || found.expires <= Instant::now() {
            return None;
        }
        all.remove(&id)
    }

    /// Deletes uploads past their time.
    pub(crate) async fn sweep(&self) {
        let now = Instant::now();
        let mut expired = Vec::new();
        self.uploads().retain(|id, u| {
            let keep = u.expires > now;
            if !keep {
                expired.push(self.path(*id));
            }
            keep
        });
        discard(expired).await;
    }

    fn default_lang(&self) -> Lang {
        Lang::parse(&self.cfg.default_language).unwrap_or(Lang::EnUs)
    }
}

/// Serves one connection; `refused` answers its first request with `SRV-CONN-LIMIT`.
pub(crate) async fn serve(
    stream: Box<dyn Io>,
    state: Arc<State>,
    mut stop: watch::Receiver<bool>,
    refused: bool,
) {
    let stopping = stop.clone();
    let service = hyper::service::service_fn(move |req| {
        let state = state.clone();
        let stopping = *stopping.borrow();
        async move {
            let lang = state.default_lang();
            let refusal = if refused {
                Some("SRV-CONN-LIMIT")
            } else {
                stopping.then_some("SRV-SHUTDOWN")
            };
            let mut reply = match refusal {
                Some(code) => error(&DbError::new(code, &[]), "", lang),
                None => handle(state, req)
                    .await
                    .unwrap_or_else(|e| error(&e, "", lang)),
            };
            let headers = reply.headers_mut();
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if refusal.is_some() {
                headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
            }
            Ok::<_, Infallible>(reply)
        }
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service);
    let mut conn = std::pin::pin!(conn);
    let result = tokio::select! {
        r = conn.as_mut() => r,
        _ = stop.changed() => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    };
    if let Err(e) = result {
        tracing::debug!(error = %e, "http connection ended");
    }
}

/// HTTP status of an error code; the code stays the authority.
fn status(code: &str) -> StatusCode {
    // `4QL-SYNTAX-001` is the family `4QL-SYNTAX`.
    let family = code
        .rsplit_once('-')
        .filter(|(_, n)| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(code, |(base, _)| base);
    match family {
        "AUTH-REQUIRED" | "AUTH-FAILED" => StatusCode::UNAUTHORIZED,
        "AUTH-FORBIDDEN"
        | "GRF-FORBIDDEN"
        | "DB-FORBIDDEN"
        | "4QL-EDITION"
        | "SRV-EDITION-REQUIRED" => StatusCode::FORBIDDEN,
        "REC-VERSION-CONFLICT" | "MASK-CONFLICT" | "4QL-EXPECT-MISMATCH" | "4QL-INDEX-UNIQUE" => {
            StatusCode::CONFLICT
        }
        "SRV-STATEMENT-LIMIT"
        | "SRV-RESULT-LIMIT"
        | "API-REQUEST-LIMIT"
        | "4QL-DOC-TOO-LARGE"
        | "4QL-NOTE-TOO-LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "MASK-VIOLATION" => StatusCode::UNPROCESSABLE_ENTITY,
        "SRV-SHUTDOWN" | "SRV-CONN-LIMIT" => StatusCode::SERVICE_UNAVAILABLE,
        "SRV-TIMEOUT" => StatusCode::GATEWAY_TIMEOUT,
        "SRV-DISK-FULL" => StatusCode::INSUFFICIENT_STORAGE,
        "SRV-STORAGE" | "BIN-CORRUPT" => StatusCode::INTERNAL_SERVER_ERROR,
        c if c.ends_with("-NOT-FOUND") => StatusCode::NOT_FOUND,
        c if c.ends_with("-EXISTS") => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    }
}

fn full(bytes: Vec<u8>) -> BoxBody<Bytes, std::io::Error> {
    Full::new(Bytes::from(bytes))
        .map_err(|never| match never {})
        .boxed()
}

fn reply(code: StatusCode, v: &Value) -> Reply {
    let mut r = Response::new(full(v.to_string().into_bytes()));
    *r.status_mut() = code;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r
}

fn error(e: &DbError, stmt: &str, lang: Lang) -> Reply {
    let code = status(&e.code);
    let mut r = reply(code, &render::error_json(e, stmt, lang));
    if code == StatusCode::UNAUTHORIZED {
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    r
}

fn bad_request(detail: &str) -> DbError {
    DbError::new("API-REQUEST", &[("detail", detail.into())])
}

fn storage(e: std::io::Error) -> DbError {
    if e.kind() == std::io::ErrorKind::StorageFull {
        DbError::new("SRV-DISK-FULL", &[])
    } else {
        DbError::new("SRV-STORAGE", &[("detail", e.to_string())])
    }
}

/// Authenticates, then routes: nothing of the body is read before the credentials are checked.
async fn handle(state: Arc<State>, req: Request<Incoming>) -> Result<Reply, DbError> {
    let (user, role) = authenticate(&state, req.headers().get(header::AUTHORIZATION)).await?;
    let path = req.uri().path().to_owned();
    match (req.method(), path.as_str()) {
        (&Method::GET, "/v1/server") => Ok(server_info(&state, &user, role)),
        (&Method::POST, "/v1/query") => query(state, user, role, req).await,
        (&Method::POST, "/v1/uploads") => upload(&state, user, role, req).await,
        (&Method::DELETE, p) if p.starts_with("/v1/uploads/") => {
            let text = p.trim_start_matches("/v1/uploads/");
            let not_found = || DbError::new("BIN-UPLOAD-NOT-FOUND", &[("id", text.into())]);
            let id = Uuid::parse_str(text).map_err(|_| not_found())?;
            state.take(id, &user).ok_or_else(not_found)?;
            discard(vec![state.path(id)]).await;
            let mut r = Response::new(full(Vec::new()));
            *r.status_mut() = StatusCode::NO_CONTENT;
            Ok(r)
        }
        (m, p) => Err(DbError::new(
            "API-NOT-FOUND",
            &[("detail", format!("{m} {p}"))],
        )),
    }
}

async fn authenticate(
    state: &Arc<State>,
    header: Option<&HeaderValue>,
) -> Result<(String, Role), DbError> {
    let Some(header) = header else {
        return Err(DbError::new("AUTH-REQUIRED", &[]));
    };
    let failed = || DbError::new("AUTH-FAILED", &[]);
    let found = match header.to_str().ok().and_then(|h| h.split_once(' ')) {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => {
            let (s, token) = (state.clone(), token.trim().to_owned());
            tokio::task::spawn_blocking(move || {
                s.dbs
                    .default_engine()
                    .authenticate_token(&token)
                    .ok()
                    .filter(|(user, _)| s.dbs.may_log_in(user))
            })
            .await
            .ok()
            .flatten()
        }
        Some((scheme, basic)) if scheme.eq_ignore_ascii_case("basic") => {
            let pair = base64(basic.trim()).and_then(|b| String::from_utf8(b).ok());
            match pair.as_deref().and_then(|p| p.split_once(':')) {
                Some((user, password)) if state.dbs.may_log_in(user) => {
                    let permit = state.passwords.clone().acquire_owned().await;
                    let (s, user, password) = (state.clone(), user.to_owned(), password.to_owned());
                    tokio::task::spawn_blocking(move || {
                        // Held by the check itself: a client that leaves does not free the slot early.
                        let _permit = permit;
                        let role = s.dbs.default_engine().authenticate(&user, &password);
                        role.ok().map(|r| (user, r))
                    })
                    .await
                    .ok()
                    .flatten()
                }
                _ => None,
            }
        }
        _ => None,
    };
    match found {
        Some(x) => Ok(x),
        None => {
            tokio::time::sleep(AUTH_DELAY).await;
            Err(failed())
        }
    }
}

fn server_info(state: &State, user: &str, role: Role) -> Reply {
    let c = &state.cfg;
    reply(
        StatusCode::OK,
        &json!({
            "product": "4alldb",
            "server": env!("CARGO_PKG_VERSION"),
            "api": 1,
            "edition": state.edition,
            "user": user,
            "role": role.as_str(),
            "database": DEFAULT_DATABASE,
            "capabilities": state.capabilities,
            "storage": storage_json(state),
            "limits": {
                "max_statement_bytes": c.max_statement_bytes,
                "max_request_bytes": MAX_REQUEST_BYTES,
                "max_upload_bytes": c.http_max_upload_bytes,
                "max_result_rows": c.max_result_rows,
                "query_timeout_secs": c.query_timeout_secs,
            },
        }),
    )
}

fn storage_json(state: &State) -> Value {
    match state.dbs.default_engine().storage_probe() {
        Some(p) => json!({
            "tolerance": p.tolerance.as_str(),
            "write_fsync_ms": p.write_fsync_ms,
            "read_ms": p.read_ms,
        }),
        None => json!({"tolerance": "local"}),
    }
}

/// The next piece of a request body, or `None` at its end.
async fn chunk(body: &mut Incoming) -> Result<Option<Bytes>, DbError> {
    loop {
        let frame = tokio::time::timeout(BODY_IDLE, body.frame())
            .await
            .map_err(|_| bad_request("the body stalled"))?;
        match frame {
            None => return Ok(None),
            Some(Err(e)) => return Err(bad_request(&e.to_string())),
            // Trailers carry nothing for us.
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}

fn too_large(limit: u64) -> DbError {
    DbError::new("API-REQUEST-LIMIT", &[("limit", limit.to_string())])
}

/// Sets the statement's cancel flag if the request is dropped before an answer: the client left.
struct CancelOnDrop(Option<Arc<AtomicBool>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

async fn query(
    state: Arc<State>,
    user: String,
    role: Role,
    req: Request<Incoming>,
) -> Result<Reply, DbError> {
    let is_json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Err(bad_request("Content-Type must be application/json"));
    }
    let mut body = req.into_body();
    let limit = MAX_REQUEST_BYTES as u64;
    if body.size_hint().lower() > limit {
        return Err(too_large(limit));
    }
    let mut raw = Vec::new();
    while let Some(data) = chunk(&mut body).await? {
        if raw.len() + data.len() > MAX_REQUEST_BYTES {
            return Err(too_large(limit));
        }
        raw.extend_from_slice(&data);
    }
    let payload: Value =
        serde_json::from_slice(&raw).map_err(|_| bad_request("the body is not JSON"))?;
    let Some(text) = payload["text"].as_str() else {
        return Err(bad_request("\"text\" is required"));
    };
    let asked = payload["language"].as_str();
    let resolve = |stmt: Option<&str>| {
        fouralldb_core::i18n::resolve(stmt.or(asked), None, Some(state.default_lang().tag())).0
    };
    let mut stmt = match service::parse_statement(state.dbs.as_ref(), &state.cfg, text) {
        Ok(s) => s,
        Err((e, echo)) => return Ok(error(&e, echo, resolve(None))),
    };
    let lang = resolve(stmt.options.language.as_deref());
    let refused = match &stmt.kind {
        fql::Stmt::Set(_) | fql::Stmt::Use { .. } => {
            Some("SET and USE need a session; send language, verbosity and database in the request")
        }
        fql::Stmt::FetchBinary { to: Some(_), .. } => {
            Some("FETCH BINARY ... TO names a client file; remove TO and read the response")
        }
        _ => None,
    };
    if let Some(detail) = refused {
        return Ok(error(&bad_request(detail), text, lang));
    }
    if let Some(v) = payload["verbosity"].as_str().and_then(Verbosity::parse) {
        stmt.options.verbosity.get_or_insert(v);
    }
    let session = Session {
        user: user.clone(),
        role,
        language: None,
        verbosity: Verbosity::Brief,
        format: Format::Json,
        database: payload["database"]
            .as_str()
            .unwrap_or(DEFAULT_DATABASE)
            .to_owned(),
    };
    let params: Params = payload["params"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let timeout = service::timeout_for(&state.cfg, &stmt);
    let (head_tx, head_rx) = oneshot::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut guard = CancelOnDrop(Some(cancel.clone()));
    let mut running = service::execute(Job {
        dbs: state.dbs.clone(),
        cfg: state.cfg.clone(),
        engine: state.dbs.default_engine().clone(),
        stmt,
        text: text.to_owned(),
        session,
        params,
        io: HttpIo {
            state: state.clone(),
            user,
            taken: Vec::new(),
            head: Some(head_tx),
            body: None,
        },
        cancel: cancel.clone(),
    });
    let waited = async {
        tokio::select! {
            // A download sends its head before its first byte, long before the statement ends.
            biased;
            Ok(head) = head_rx => Ok(download(head)),
            done = &mut running => Err(done),
        }
    };
    let waited = if timeout == Duration::MAX {
        Ok(waited.await)
    } else {
        tokio::time::timeout(timeout, waited).await
    };
    match waited {
        Ok(Ok(streaming)) => {
            // The body owns the rest: a client that leaves makes the next write fail.
            guard.0 = None;
            Ok(streaming)
        }
        Ok(Err(Ok((result, _, _)))) => {
            guard.0 = None;
            Ok(match result {
                Ok(o) => outcome(&o, lang),
                Err(e) => error(&e, text, lang),
            })
        }
        Ok(Err(Err(e))) => Err(DbError::new("SRV-STORAGE", &[("detail", e.to_string())])),
        Err(_) => {
            let limit = timeout.as_secs().to_string();
            Ok(error(
                &DbError::new("SRV-TIMEOUT", &[("limit", limit)]),
                text,
                lang,
            ))
        }
    }
}

fn outcome(o: &Outcome, lang: Lang) -> Reply {
    reply(StatusCode::OK, &render::response_json(o, lang))
}

/// What a download sends before its bytes.
struct Head {
    meta: DownloadMeta,
    body: mpsc::Receiver<std::io::Result<Bytes>>,
}

/// A response body fed by the engine thread.
struct Stream(mpsc::Receiver<std::io::Result<Bytes>>);

impl Body for Stream {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::io::Result<Frame<Bytes>>>> {
        self.0.poll_recv(cx).map(|o| o.map(|r| r.map(Frame::data)))
    }
}

fn download(head: Head) -> Reply {
    let Head { meta, body } = head;
    let mut r = Response::new(Stream(body).boxed());
    let headers = r.headers_mut();
    headers.insert(header::CONTENT_LENGTH, meta.size.into());
    let text = |v: &str| {
        HeaderValue::from_str(v)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
    };
    let media = if meta.media_type.is_empty() {
        "application/octet-stream"
    } else {
        &meta.media_type
    };
    headers.insert(header::CONTENT_TYPE, text(media));
    let mut named = |name: &'static str, v: &str| {
        if !v.is_empty() {
            headers.insert(HeaderName::from_static(name), text(v));
        }
    };
    named("x-4alldb-name", &encode(meta.name.as_deref().unwrap_or("")));
    named("x-4alldb-hash", &meta.hash);
    named("x-4alldb-warnings", &meta.warnings.join(","));
    r
}

/// [`BinaryIo`] of one request: uploads come from disk, a download becomes the response body.
struct HttpIo {
    state: Arc<State>,
    user: String,
    /// Uploads in use: deleted if the statement succeeds, given back if not.
    taken: Vec<(Uuid, Upload)>,
    head: Option<oneshot::Sender<Head>>,
    body: Option<mpsc::Sender<std::io::Result<Bytes>>>,
}

struct BodyWriter(mpsc::Sender<std::io::Result<Bytes>>);

impl std::io::Write for BodyWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        // Pieces, so the queue holds 2 MiB and not eight whole chunks (NFR-04).
        let n = b.len().min(256 << 10);
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(&b[..n])))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client went away"))?;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl BinaryIo for HttpIo {
    fn upload(
        &mut self,
        _index: usize,
        source: &str,
    ) -> Result<Box<dyn std::io::Read + Send + '_>, DbError> {
        let not_found = || DbError::new("BIN-UPLOAD-NOT-FOUND", &[("id", source.into())]);
        let (id, name) = source
            .strip_prefix("upload:")
            .and_then(|s| s.split_once('/'))
            .and_then(|(id, name)| Some((Uuid::parse_str(id).ok()?, name)))
            .ok_or_else(not_found)?;
        if !self.taken.iter().any(|(t, _)| *t == id) {
            let upload = self.state.take(id, &self.user).ok_or_else(not_found)?;
            self.taken.push((id, upload));
        }
        // A refused name keeps the upload: a failed statement returns it.
        if !self.taken.iter().any(|(t, u)| *t == id && u.name == name) {
            return Err(not_found());
        }
        // Only the server-made id reaches the file system.
        let file = std::fs::File::open(self.state.path(id)).map_err(storage)?;
        Ok(Box::new(file))
    }

    fn download(&mut self, meta: &DownloadMeta) -> Result<Box<dyn std::io::Write + '_>, DbError> {
        let gone = || DbError::new("SRV-STORAGE", &[("detail", "client went away".into())]);
        let (tx, rx) = mpsc::channel(8);
        let head = Head {
            meta: meta.clone(),
            body: rx,
        };
        let sender = self.head.take().ok_or_else(gone)?;
        sender.send(head).map_err(|_| gone())?;
        self.body = Some(tx.clone());
        Ok(Box::new(BodyWriter(tx)))
    }
}

impl Transfer for HttpIo {
    fn finished(&mut self, ok: bool) {
        // A failure after the first byte aborts the connection: the status is already sent.
        if let Some(body) = self.body.take()
            && !ok
            && body
                .blocking_send(Err(std::io::Error::other("download failed")))
                .is_err()
        {
            tracing::debug!("peer gone before the download failure");
        }
        for (id, upload) in self.taken.drain(..) {
            if ok {
                self.state.remove_file(id);
            } else {
                self.state.uploads().insert(id, upload);
            }
        }
    }
}

/// Removes a partly written upload unless it was kept.
struct Partial(Option<PathBuf>);

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(p) = self.0.take()
            && let Err(e) = std::fs::remove_file(&p)
        {
            tracing::debug!(error = %e, "removing a partial upload failed");
        }
    }
}

async fn upload(
    state: &State,
    user: String,
    role: Role,
    req: Request<Incoming>,
) -> Result<Reply, DbError> {
    if !state.dbs.may_upload(&user, role) {
        return Err(DbError::new(
            "AUTH-FORBIDDEN",
            &[("role", role.as_str().into()), ("required", "write".into())],
        ));
    }
    let name = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("name=")))
        .and_then(decode);
    let valid = |n: &str| {
        !n.is_empty()
            && n != "."
            && n != ".."
            && !n.contains(['/', '\\'])
            && !n.chars().any(char::is_control)
    };
    let Some(name) = name.filter(|n| valid(n)) else {
        return Err(bad_request("name must be a file name without directories"));
    };
    let limit = state.cfg.http_max_upload_bytes;
    let mut body = req.into_body();
    if body.size_hint().lower() > limit {
        return Err(too_large(limit));
    }
    let id = Uuid::new_v4();
    let path = state.path(id);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path).await.map_err(storage)?;
    let mut partial = Partial(Some(path));
    let mut size = 0u64;
    while let Some(data) = chunk(&mut body).await? {
        size += data.len() as u64;
        if size > limit {
            return Err(too_large(limit));
        }
        file.write_all(&data).await.map_err(storage)?;
    }
    file.flush().await.map_err(storage)?;
    state.sweep().await;
    let ttl = Duration::from_secs(state.cfg.http_upload_ttl_secs);
    state.uploads().insert(
        id,
        Upload {
            user,
            name,
            expires: Instant::now() + ttl,
        },
    );
    partial.0 = None;
    let expires = fouralldb_core::engine::time::rfc3339(SystemTime::now() + ttl);
    Ok(reply(
        StatusCode::CREATED,
        &json!({"upload_id": id.to_string(), "size": size, "expires": expires}),
    ))
}

/// Standard base64 with optional padding (the `Basic` header); `None` when malformed.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = ((acc << 6) | u32::from(v)) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Percent-decoding; `None` for a broken escape or bytes that are not UTF-8.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// Percent-encodes everything outside the unreserved characters (RFC 3986).
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    // @id TEST-UNIT-http-017 @fr FR-93 @type UNIT
    #[test]
    fn basic_credentials_decode_and_malformed_ones_do_not() {
        assert_eq!(base64("YWRtaW46cHc=").unwrap(), b"admin:pw");
        assert_eq!(base64("YWRtaW46cHc").unwrap(), b"admin:pw");
        assert_eq!(base64("+/8=").unwrap(), [0xFB, 0xFF]);
        assert_eq!(base64("a b"), None);
    }

    // @id TEST-SEC-http-018 @fr FR-95 @type SEC
    // Why: community has one account, so ownership is checked here; enterprise tests two users.
    #[test]
    fn an_upload_belongs_to_the_user_who_sent_it() {
        let dir = tempfile::tempdir().unwrap();
        let engine =
            Arc::new(fouralldb_core::engine::Engine::open(dir.path(), Default::default()).unwrap());
        let state = State::new(
            Arc::new(fouralldb_core::engine::SingleDatabase(engine)),
            Arc::new(Config {
                data_dir: dir.path().to_owned(),
                ..Config::default()
            }),
            &crate::edition::Community,
        )
        .unwrap();
        let id = Uuid::new_v4();
        let upload = Upload {
            user: "ana".into(),
            name: "a".into(),
            expires: Instant::now() + Duration::from_secs(60),
        };
        state.uploads().insert(id, upload);
        assert!(state.take(id, "bob").is_none());
        assert!(state.take(id, "ana").is_some());
    }
}
