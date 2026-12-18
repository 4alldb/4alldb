// SPDX-License-Identifier: AGPL-3.0-only
//! Async client library for 4alldb (OR-09): connect, run statements with parameters, upload and
//! download binaries as streams.

use fouralldb_proto::{Frame, HEADER_LEN, Kind, PROTOCOL_VERSION, parse_header};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// Size of the DATA frames the client sends.
pub const DATA_FRAME: usize = 1 << 20;

/// Connection options.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Server host.
    pub host: String,
    /// Server port (default 16180).
    pub port: u16,
    /// Use TLS; `tls_ca_pem` adds a trusted root (PEM).
    pub tls: bool,
    /// Extra CA certificate in PEM.
    pub tls_ca_pem: Option<Vec<u8>>,
    /// User name.
    pub user: Option<String>,
    /// Password.
    pub password: Option<String>,
    /// API token.
    pub token: Option<String>,
    /// Message language sent in HELLO.
    pub language: Option<String>,
    /// Starting database sent in HELLO (local auth, FR-128).
    pub database: Option<String>,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            host: "127.0.0.1".into(),
            port: 16180,
            tls: false,
            tls_ca_pem: None,
            user: None,
            password: None,
            token: None,
            language: None,
            database: None,
        }
    }
}

/// Per-statement options.
#[derive(Debug, Clone, Default)]
pub struct QueryOptions {
    /// quiet | brief | full | debug.
    pub verbosity: Option<String>,
    /// json | text (text: the server adds `rendered` to the final response).
    pub format: Option<String>,
    /// Language tag for this statement.
    pub language: Option<String>,
    /// Terminal width in columns; the server fits text tables to it.
    pub width: Option<usize>,
}

/// A complete response.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    /// The DONE payload (status, counts, summary, ...).
    pub done: Value,
    /// All rows received in RESULT batches.
    pub rows: Vec<Value>,
    /// Number of RESULT frames received.
    pub batches: usize,
}

/// Client errors.
#[derive(Debug)]
pub enum ClientError {
    /// Network error.
    Io(std::io::Error),
    /// Error response from the server (FR-52 object).
    Server(Value),
    /// Protocol violation.
    Protocol(String),
}

impl ClientError {
    /// Stable error code, if the server sent one.
    pub fn code(&self) -> Option<&str> {
        match self {
            ClientError::Server(v) => v["code"].as_str(),
            _ => None,
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "{e}"),
            ClientError::Server(v) => write!(
                f,
                "{}: {}",
                v["code"].as_str().unwrap_or("?"),
                v["message"].as_str().unwrap_or("")
            ),
            ClientError::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Io(e)
    }
}

/// Source and sink of binaries for a statement (BINARY STREAM / FETCH BINARY).
pub trait Transfers: Send {
    /// Opens the local source named in `BINARY STREAM 'source'`.
    fn open_upload(
        &mut self,
        source: &str,
    ) -> std::io::Result<(Box<dyn AsyncRead + Unpin + Send>, Option<u64>)>;
    /// Opens the sink for a download; `meta` is the DOWNLOAD_START payload (`to` holds the TO path).
    fn open_download(
        &mut self,
        meta: &Value,
    ) -> std::io::Result<Box<dyn AsyncWrite + Unpin + Send>>;
    /// Transfer progress (bytes so far, total when known).
    fn progress(&mut self, done: u64, total: Option<u64>) {
        let _ = (done, total);
    }
}

/// Local files: uploads read the named file; downloads write the `TO` file (refusing to overwrite
/// an existing file unless `force`).
#[derive(Debug, Clone, Default)]
pub struct LocalFiles {
    /// Overwrite existing download targets.
    pub force: bool,
}

impl Transfers for LocalFiles {
    fn open_upload(
        &mut self,
        source: &str,
    ) -> std::io::Result<(Box<dyn AsyncRead + Unpin + Send>, Option<u64>)> {
        // ohmyrust:allow BLOCKING_IN_ASYNC_FILE reason="Transfers is a sync trait; one open+stat of a local file, data then flows through tokio::fs"
        let f = std::fs::File::open(source)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{source}: {e}")))?;
        let len = f.metadata()?.len();
        Ok((Box::new(tokio::fs::File::from_std(f)), Some(len)))
    }
    fn open_download(
        &mut self,
        meta: &Value,
    ) -> std::io::Result<Box<dyn AsyncWrite + Unpin + Send>> {
        let path = meta["to"]
            .as_str()
            .or_else(|| meta["name"].as_str())
            .unwrap_or("download.bin")
            .to_owned();
        // ohmyrust:allow BLOCKING_IN_ASYNC_FILE reason="Transfers is a sync trait; one open of the target file, data then flows through tokio::fs"
        let mut o = std::fs::OpenOptions::new();
        o.write(true);
        if self.force {
            o.create(true).truncate(true)
        } else {
            o.create_new(true)
        };
        Ok(Box::new(tokio::fs::File::from_std(o.open(path)?)))
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A connection to a 4alldb server.
pub struct Client {
    stream: Box<dyn Stream>,
    next_id: u32,
    /// HELLO acknowledgement from the server.
    pub server: Value,
    /// Role granted at login.
    pub role: Option<String>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

async fn read_frame(s: &mut (dyn Stream + '_)) -> Result<Frame, ClientError> {
    read_frame_from(s).await
}

async fn put<W: AsyncWrite + Unpin + ?Sized>(w: &mut W, f: Frame) -> Result<(), ClientError> {
    w.write_all(&f.encode()).await?;
    w.flush().await?;
    Ok(())
}

fn cancel_frame(id: u32, reason: &std::io::Error) -> Frame {
    Frame::new(
        Kind::Cancel,
        id,
        json!({"reason": reason.to_string()})
            .to_string()
            .into_bytes(),
    )
}

async fn read_frame_from<R: AsyncRead + Unpin + ?Sized>(s: &mut R) -> Result<Frame, ClientError> {
    let mut h = [0u8; HEADER_LEN];
    s.read_exact(&mut h).await?;
    let (kind, request_id, len) =
        parse_header(&h).map_err(|e| ClientError::Protocol(e.to_string()))?;
    let mut payload = vec![0u8; len as usize];
    s.read_exact(&mut payload).await?;
    Ok(Frame {
        kind,
        request_id,
        payload,
    })
}

fn json_of(f: &Frame) -> Result<Value, ClientError> {
    serde_json::from_slice(&f.payload).map_err(|e| ClientError::Protocol(e.to_string()))
}

impl Client {
    /// Connects, sends HELLO and authenticates (when credentials are given).
    pub async fn connect(opts: &ConnectOptions) -> Result<Client, ClientError> {
        let tcp = TcpStream::connect((opts.host.as_str(), opts.port)).await?;
        tcp.set_nodelay(true)?;
        let stream: Box<dyn Stream> = if opts.tls {
            let mut roots = rustls::RootCertStore::empty();
            if let Some(pem) = &opts.tls_ca_pem {
                use rustls::pki_types::{CertificateDer, pem::PemObject};
                for c in CertificateDer::pem_slice_iter(pem) {
                    let c = c.map_err(|e| ClientError::Protocol(format!("CA: {e}")))?;
                    roots
                        .add(c)
                        .map_err(|e| ClientError::Protocol(format!("CA: {e}")))?;
                }
            }
            // aws-lc-rs offers the hybrid X25519MLKEM768 group first; a server without it gets
            // X25519 (ADR-0045, which replaces the ring provider of ADR-0011).
            #[allow(
                deprecated,
                reason = "rustls builder_with_provider is flagged deprecated; the provider is chosen in ADR-0045"
            )]
            let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| ClientError::Protocol(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = rustls::pki_types::ServerName::try_from(opts.host.clone())
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            Box::new(
                tokio_rustls::TlsConnector::from(Arc::new(cfg))
                    .connect(name, tcp)
                    .await?,
            )
        } else {
            Box::new(tcp)
        };
        let mut c = Client {
            stream,
            next_id: 1,
            server: Value::Null,
            role: None,
        };
        c.send(Kind::Hello, 0, json!({"protocol": PROTOCOL_VERSION, "client": "4alldb-client/0.1", "language": opts.language, "database": opts.database})).await?;
        let ack = read_frame(c.stream.as_mut()).await?;
        match ack.kind {
            Kind::HelloAck => c.server = json_of(&ack)?,
            Kind::Error => return Err(ClientError::Server(json_of(&ack)?)),
            other => return Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
        let auth = match (&opts.token, &opts.user) {
            (Some(t), _) => Some(json!({"token": t})),
            (None, Some(u)) => {
                Some(json!({"user": u, "password": opts.password.clone().unwrap_or_default()}))
            }
            _ => None,
        };
        if let Some(a) = auth {
            c.send(Kind::Auth, 0, a).await?;
            let r = read_frame(c.stream.as_mut()).await?;
            match r.kind {
                Kind::Done => c.role = json_of(&r)?["role"].as_str().map(str::to_owned),
                Kind::Error => return Err(ClientError::Server(json_of(&r)?)),
                other => return Err(ClientError::Protocol(format!("unexpected {other:?}"))),
            }
        }
        Ok(c)
    }

    async fn send(&mut self, kind: Kind, id: u32, v: Value) -> Result<(), ClientError> {
        self.send_raw(Frame::new(kind, id, v.to_string().into_bytes()))
            .await
    }

    async fn send_raw(&mut self, f: Frame) -> Result<(), ClientError> {
        self.stream.write_all(&f.encode()).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Runs a statement without binary transfers.
    pub async fn query(
        &mut self,
        text: &str,
        params: Value,
        opts: &QueryOptions,
    ) -> Result<Response, ClientError> {
        struct NoTransfers;
        impl Transfers for NoTransfers {
            fn open_upload(
                &mut self,
                _: &str,
            ) -> std::io::Result<(Box<dyn AsyncRead + Unpin + Send>, Option<u64>)> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "no upload source",
                ))
            }
            fn open_download(
                &mut self,
                _: &Value,
            ) -> std::io::Result<Box<dyn AsyncWrite + Unpin + Send>> {
                Ok(Box::new(tokio::io::sink()))
            }
        }
        self.query_with(text, params, opts, &mut NoTransfers).await
    }

    /// Runs a statement, streaming binaries through `t`.
    pub async fn query_with(
        &mut self,
        text: &str,
        params: Value,
        opts: &QueryOptions,
        t: &mut dyn Transfers,
    ) -> Result<Response, ClientError> {
        self.query_cancellable(text, params, opts, t, std::future::pending())
            .await
    }

    /// Like [`Client::query_with`], and when `cancel` completes it asks the server to stop the
    /// running statement (a `CANCEL` frame) and keeps waiting for the server's answer, which is
    /// the error `SRV-CANCELLED` for a read that was stopped, or the normal result when the
    /// statement had already finished. The connection stays usable.
    pub async fn query_cancellable(
        &mut self,
        text: &str,
        params: Value,
        opts: &QueryOptions,
        t: &mut dyn Transfers,
        cancel: impl std::future::Future<Output = ()>,
    ) -> Result<Response, ClientError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.send(Kind::Query, id, json!({"text": text, "params": params, "verbosity": opts.verbosity, "format": opts.format, "language": opts.language, "width": opts.width})).await?;
        let mut cancel = std::pin::pin!(cancel);
        let mut cancelled = false;
        // Two halves, so a CANCEL can be written while a frame is being read.
        let (mut rd, mut wr) = tokio::io::split(self.stream.as_mut());
        let mut rows = Vec::new();
        let mut batches = 0;
        let mut sink: Option<Box<dyn AsyncWrite + Unpin + Send>> = None;
        let mut received = 0u64;
        let mut total = None;
        loop {
            // The read future lives until its frame is complete: dropping it half way would lose
            // bytes and corrupt the stream, so only the `cancel` branch may fire in between.
            let f = {
                let mut next = std::pin::pin!(read_frame_from(&mut rd));
                loop {
                    tokio::select! {
                        r = &mut next => break r?,
                        () = &mut cancel, if !cancelled => {
                            cancelled = true;
                            put(&mut wr, Frame::new(Kind::Cancel, id, b"{}".to_vec())).await?;
                        }
                    }
                }
            };
            match f.kind {
                Kind::UploadReady => {
                    let ready = json_of(&f)?;
                    let source = ready["source"].as_str().unwrap_or_default().to_owned();
                    match t.open_upload(&source) {
                        Ok((mut r, len)) => {
                            let mut buf = vec![0u8; DATA_FRAME];
                            let mut sent = 0u64;
                            loop {
                                let n = r.read(&mut buf).await?;
                                if n == 0 {
                                    break;
                                }
                                put(&mut wr, Frame::new(Kind::Data, id, buf[..n].to_vec())).await?;
                                sent += n as u64;
                                t.progress(sent, len);
                            }
                            put(&mut wr, Frame::new(Kind::End, id, b"{}".to_vec())).await?;
                        }
                        Err(e) => {
                            // The source is missing locally: cancel so the server stores nothing (UC-04 2c).
                            put(&mut wr, cancel_frame(id, &e)).await?;
                        }
                    }
                }
                Kind::DownloadStart => {
                    let meta = json_of(&f)?;
                    total = meta["size"].as_u64();
                    match t.open_download(&meta) {
                        Ok(w) => sink = Some(w),
                        Err(e) => {
                            put(&mut wr, cancel_frame(id, &e)).await?;
                            return Err(ClientError::Io(e));
                        }
                    }
                }
                Kind::Data => {
                    if let Some(w) = sink.as_mut() {
                        w.write_all(&f.payload).await?;
                        received += f.payload.len() as u64;
                        t.progress(received, total);
                    }
                }
                Kind::End => {
                    if let Some(mut w) = sink.take() {
                        w.flush().await?;
                        w.shutdown().await?;
                    }
                }
                Kind::Result => {
                    batches += 1;
                    let mut b = json_of(&f)?;
                    if let Some(a) = b["rows"].as_array_mut() {
                        rows.append(a);
                    }
                }
                Kind::Done => {
                    return Ok(Response {
                        done: json_of(&f)?,
                        rows,
                        batches,
                    });
                }
                Kind::Error => return Err(ClientError::Server(json_of(&f)?)),
                Kind::Ack => {}
                other => return Err(ClientError::Protocol(format!("unexpected {other:?}"))),
            }
        }
    }

    /// Sends a raw frame (protocol tests).
    pub async fn raw_send(&mut self, f: Frame) -> Result<(), ClientError> {
        self.send_raw(f).await
    }

    /// Reads one raw frame (protocol tests).
    pub async fn raw_read(&mut self) -> Result<Frame, ClientError> {
        read_frame(self.stream.as_mut()).await
    }
}
