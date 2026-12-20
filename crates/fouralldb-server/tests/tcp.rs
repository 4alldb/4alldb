// SPDX-License-Identifier: AGPL-3.0-only
//! Integration tests through the real TCP port (vision §12.3).
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_client::{Client, ClientError, ConnectOptions, LocalFiles, QueryOptions, Transfers};
use fouralldb_proto::{Frame, Kind};
use fouralldb_server::config::Config;
use fouralldb_server::service::{self, Running};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";

async fn server_with(f: impl FnOnce(&mut Config)) -> (Running, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        port: 0,
        data_dir: dir.path().join("data"),
        workers: 2,
        ..Config::default()
    };
    f(&mut cfg);
    let r = service::start(cfg, Some(("admin".into(), PW.into())))
        .await
        .unwrap();
    (r, dir)
}

async fn server() -> (Running, tempfile::TempDir) {
    server_with(|_| {}).await
}

fn opts(r: &Running) -> ConnectOptions {
    ConnectOptions {
        port: r.addr.port(),
        user: Some("admin".into()),
        password: Some(PW.into()),
        ..ConnectOptions::default()
    }
}

async fn admin(r: &Running) -> Client {
    Client::connect(&opts(r)).await.unwrap()
}

async fn q(c: &mut Client, text: &str) -> fouralldb_client::Response {
    c.query(text, json!({}), &QueryOptions::default())
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"))
}

// @id TEST-INT-get-048 @fr FR-53 @id UC-14-MAIN @id UC-14-VARIANT-1A @id OP-hello @id OP-auth @type INTEGRATION
// @id TEST-INT-lib-097 @fr OR-09 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_library_connects_authenticates_and_runs_statements_with_parameters() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    assert_eq!(c.server["protocol"], json!(1));
    assert_eq!(c.role.as_deref(), Some("admin"));
    q(&mut c, "CREATE COLLECTION books").await;
    let ins = c
        .query(
            "INSERT INTO books DOC $d NOTE $n GRAPH 'SET self:Book'",
            json!({"d": {"title": "Dune"}, "n": "desert planet"}),
            &QueryOptions::default(),
        )
        .await
        .unwrap();
    let id = ins.done["ids"][0].as_str().unwrap().to_owned();
    let get = c
        .query(
            "GET FROM books ID $id RETURN DOC.title",
            json!({"id": id}),
            &QueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(get.rows, vec![json!({"DOC.title": "Dune"})]);
    assert_eq!(get.done["status"], json!("ok"));
    r.stop().await;
}

// @id TEST-E2E-T2-proto-020 @fr FR-55 @id OP-connect @type E2E-T2
// @id TEST-E2E-T2-proto-021 @id UC-14-EXCEPTION-2A @type E2E-T2
// @id TEST-E2E-T2-proto-022 @id UC-14-EXCEPTION-2C @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_contract_hello_version_and_auth_order() {
    let (r, _d) = server().await;
    let mut anon = Client::connect(&ConnectOptions {
        port: r.addr.port(),
        language: Some("pt-BR".into()),
        ..ConnectOptions::default()
    })
    .await
    .unwrap();
    for k in ["protocol", "server", "language", "auth", "warnings"] {
        assert!(anon.server.get(k).is_some(), "HELLO ack field {k}");
    }
    assert_eq!(anon.server["language"], json!("pt-BR"));
    let e = anon
        .query("SHOW COLLECTIONS", json!({}), &QueryOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("AUTH-REQUIRED"));
    let help = anon
        .query("HELP FIND", json!({}), &QueryOptions::default())
        .await
        .unwrap();
    assert_eq!(
        help.rows[0]["topic"],
        json!("FIND"),
        "HELP works before AUTH"
    );
    assert!(
        help.rows[0]["description"]
            .as_str()
            .unwrap()
            .starts_with("Busca"),
        "pt-BR from HELLO"
    );
    // Wrong protocol version. Por quê: the draft used Client::connect, which already sends HELLO,
    // so the second HELLO was (correctly) rejected as PROTO-FRAME; a raw socket tests the version.
    let mut raw = tokio::net::TcpStream::connect(r.addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut raw,
        &Frame::new(Kind::Hello, 0, br#"{"protocol": 99}"#.to_vec()).encode(),
    )
    .await
    .unwrap();
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::io::AsyncReadExt::read(&mut raw, &mut buf),
    )
    .await
    .unwrap()
    .unwrap();
    let (f, _) = Frame::decode(&buf[..n]).unwrap().unwrap();
    assert_eq!(f.kind, Kind::Error);
    let v: Value = serde_json::from_slice(&f.payload).unwrap();
    assert_eq!(v["code"], json!("PROTO-VERSION"));
    r.stop().await;
}

// @id TEST-E2E-T2-proto-023 @fr FR-52 @type E2E-T2
// @id TEST-E2E-T2-proto-026 @fr FR-51 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn responses_and_errors_follow_the_documented_schema() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    let e = c
        .query("FIND books", json!({}), &QueryOptions::default())
        .await
        .unwrap_err();
    let ClientError::Server(v) = e else { panic!() };
    for k in ["code", "message", "line", "column", "fragment", "hint"] {
        assert!(v.get(k).is_some(), "error field {k}");
    }
    assert_eq!(v["code"], json!("4QL-SYNTAX-001"));
    assert_eq!(
        (v["line"].as_u64(), v["column"].as_u64()),
        (Some(1), Some(6))
    );
    for stmt in [
        "CREATE COLLECTION b",
        "SHOW COLLECTIONS",
        "STATS",
        "HELP",
        "FIND IN b",
    ] {
        let o = q(&mut c, stmt).await;
        for k in ["status", "counts", "elapsed_ms", "warnings", "summary"] {
            assert!(o.done.get(k).is_some(), "{stmt}: {k}");
        }
    }
    let quiet = c
        .query(
            "FIND IN b",
            json!({}),
            &QueryOptions {
                verbosity: Some("quiet".into()),
                ..QueryOptions::default()
            },
        )
        .await
        .unwrap();
    assert!(quiet.done.get("summary").is_none());
    let text = c
        .query(
            "SHOW COLLECTIONS",
            json!({}),
            &QueryOptions {
                format: Some("text".into()),
                ..QueryOptions::default()
            },
        )
        .await
        .unwrap();
    assert!(
        text.done["rendered"]
            .as_str()
            .unwrap()
            .contains("compression")
    );
    r.stop().await;
}

// @id TEST-UI-proto-030 @fr FR-50 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_tables_fit_the_width_the_client_announces() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION w").await;
    let long = "L".repeat(120);
    q(
        &mut c,
        &format!("INSERT INTO w DOC {{\"title\": \"{long}\", \"year\": 1965}} NOTE 'n' GRAPH 'SET self:W'"),
    )
    .await;
    let ask = |width: Option<usize>| QueryOptions {
        format: Some("text".into()),
        width,
        ..QueryOptions::default()
    };
    let stmt = "FIND IN w RETURN DOC.title, DOC.year";
    let narrow = c.query(stmt, json!({}), &ask(Some(50))).await.unwrap();
    let text = narrow.done["rendered"].as_str().unwrap().to_owned();
    let table: Vec<&str> = text.lines().take(3).collect();
    assert!(table.iter().all(|l| l.chars().count() <= 50), "{text}");
    assert!(table[2].contains('…'), "{text}");
    let none = c.query(stmt, json!({}), &ask(None)).await.unwrap();
    let wide = none.done["rendered"].as_str().unwrap().to_owned();
    assert!(wide.lines().nth(2).unwrap().chars().count() > 50, "{wide}");
    r.stop().await;
}

// @id TEST-E2E-T2-proto-024 @fr FR-56 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_results_arrive_in_several_batches() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION n").await;
    let records: Vec<String> = (0..1200)
        .map(|i| format!("DOC {{\"i\": {i}}} NOTE 'n{i}' GRAPH 'SET self:N'"))
        .collect();
    q(&mut c, &format!("INSERT INTO n {}", records.join(", "))).await;
    let o = c
        .query(
            "FIND IN n RETURN DOC.i",
            json!({}),
            &QueryOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(o.rows.len(), 1200);
    assert!(o.batches >= 3, "batches: {}", o.batches);
    assert_eq!(o.done["counts"]["matched"], json!(1200));
    r.stop().await;
}

// @id TEST-SEC-auth-001 @fr FR-58 @id UC-14-EXCEPTION-4A @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_password_and_unknown_user_look_the_same() {
    let (r, _d) = server().await;
    let try_login = |user: &str, pw: &str| {
        let o = ConnectOptions {
            port: r.addr.port(),
            user: Some(user.into()),
            password: Some(pw.into()),
            ..ConnectOptions::default()
        };
        async move {
            let t = Instant::now();
            let e = Client::connect(&o).await.unwrap_err();
            (e.code().map(str::to_owned), t.elapsed())
        }
    };
    let (a, ta) = try_login("admin", "wrong password").await;
    let (b, tb) = try_login("nobody", "wrong password").await;
    assert_eq!(a.as_deref(), Some("AUTH-FAILED"));
    assert_eq!(a, b);
    let ratio = ta.as_secs_f64() / tb.as_secs_f64();
    assert!((0.5..2.0).contains(&ratio), "timings {ta:?} vs {tb:?}");
    r.stop().await;
}

// @id TEST-SEC-auth-003 @id UC-14-EXCEPTION-4B @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_log_in_until_revoked() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    let t = q(&mut c, "CREATE TOKEN FOR admin").await;
    let token = t.rows[0]["token"].as_str().unwrap().to_owned();
    let o = ConnectOptions {
        port: r.addr.port(),
        token: Some(token.clone()),
        ..ConnectOptions::default()
    };
    let mut viat = Client::connect(&o).await.unwrap();
    q(&mut viat, "SHOW COLLECTIONS").await;
    q(
        &mut c,
        &format!("REVOKE TOKEN '{}'", t.rows[0]["token_id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(
        Client::connect(&o).await.unwrap_err().code(),
        Some("AUTH-FAILED")
    );
    r.stop().await;
}

// @id TEST-SEC-tls-006 @fr FR-57 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_connections_work_and_plain_or_untrusted_clients_fail() {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = (dir.path().join("c.pem"), dir.path().join("k.pem"));
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    let (r, _d) = server_with(|c| {
        c.tls_cert = Some(cert.clone());
        c.tls_key = Some(key.clone());
    })
    .await;
    let good = ConnectOptions {
        host: "localhost".into(),
        tls: true,
        tls_ca_pem: Some(ck.cert.pem().into_bytes()),
        ..opts(&r)
    };
    let mut c = Client::connect(&good).await.unwrap();
    q(&mut c, "SHOW COLLECTIONS").await;
    let plain = ConnectOptions {
        host: "localhost".into(),
        ..opts(&r)
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(5), Client::connect(&plain))
            .await
            .map_or(true, |r| r.is_err())
    );
    let untrusted = ConnectOptions {
        tls_ca_pem: None,
        ..good
    };
    assert!(Client::connect(&untrusted).await.is_err());
    r.stop().await;
}

// @id TEST-SEC-bind-007 @fr FR-54 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_bind_is_loopback_only() {
    let (r, _d) = server().await;
    assert!(r.addr.ip().is_loopback());
    r.stop().await;
}

// @id TEST-SEC-limits-009 @fr NFR-03 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_statements_and_frames_are_refused_and_the_server_survives() {
    let (r, _d) = server_with(|c| c.max_statement_bytes = 1000).await;
    let mut c = admin(&r).await;
    let big = format!("FIND IN b WHERE DOC.x = '{}'", "y".repeat(2000));
    assert_eq!(
        c.query(&big, json!({}), &QueryOptions::default())
            .await
            .unwrap_err()
            .code(),
        Some("SRV-STATEMENT-LIMIT")
    );
    q(&mut c, "SHOW COLLECTIONS").await;
    let mut raw = admin(&r).await;
    let mut header = vec![Kind::Query as u8, 0, 0, 0, 7];
    header.extend_from_slice(&((8u32 << 20) + 1).to_be_bytes());
    raw.raw_send(Frame {
        kind: Kind::Query,
        request_id: 7,
        payload: Vec::new(),
    })
    .await
    .unwrap();
    let f = raw.raw_read().await.unwrap();
    assert_eq!(
        f.kind,
        Kind::Error,
        "empty QUERY payload is a protocol error"
    );
    let mut stream = tokio::net::TcpStream::connect(r.addr).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, &header)
        .await
        .unwrap();
    let mut buf = vec![0u8; 512];
    let n = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::io::AsyncReadExt::read(&mut stream, &mut buf),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("PROTO-FRAME"));
    let mut after = admin(&r).await;
    q(&mut after, "SHOW COLLECTIONS").await;
    r.stop().await;
}

// @id TEST-STRESS-conn-011 @fr NFR-03 @id UC-14-EXCEPTION-1B @type STRESS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_beyond_the_limit_are_refused_with_a_code() {
    let (r, _d) = server_with(|c| c.max_connections = 3).await;
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(admin(&r).await);
    }
    let e = Client::connect(&opts(&r)).await.unwrap_err();
    assert_eq!(e.code(), Some("SRV-CONN-LIMIT"));
    drop(held.pop());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut ok = admin(&r).await;
    q(&mut ok, "SHOW COLLECTIONS").await;
    r.stop().await;
}

struct Mem {
    file: Vec<u8>,
    got: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl tokio::io::AsyncWrite for Shared {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        b: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(b);
        std::task::Poll::Ready(Ok(b.len()))
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl Transfers for Mem {
    fn open_upload(
        &mut self,
        _: &str,
    ) -> std::io::Result<(Box<dyn tokio::io::AsyncRead + Unpin + Send>, Option<u64>)> {
        Ok((
            Box::new(std::io::Cursor::new(self.file.clone())),
            Some(self.file.len() as u64),
        ))
    }
    fn open_download(
        &mut self,
        _: &Value,
    ) -> std::io::Result<Box<dyn tokio::io::AsyncWrite + Unpin + Send>> {
        self.got.lock().unwrap().clear();
        Ok(Box::new(Shared(self.got.clone())))
    }
}

// @id TEST-INT-blob-020 @fr FR-24 @id UC-04-MAIN @id OP-beginUpload @id OP-sendChunk @id OP-endUpload @type INTEGRATION
// @id TEST-INT-blob-023 @fr FR-31 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binaries_stream_up_and_down_through_the_port() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION files").await;
    let data: Vec<u8> = (0..(20u32 << 20))
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut t = Mem {
        file: data.clone(),
        got: got.clone(),
    };
    let ins = c.query_with("INSERT INTO files DOC {} NOTE 'big file' GRAPH 'SET self:F' BINARY STREAM 'big.bin' COMPRESSION fast", json!({}), &QueryOptions::default(), &mut t).await.unwrap();
    let id = ins.done["ids"][0].as_str().unwrap().to_owned();
    c.query_with(
        &format!("FETCH BINARY FROM files ID '{id}'"),
        json!({}),
        &QueryOptions::default(),
        &mut t,
    )
    .await
    .unwrap();
    assert!(*got.lock().unwrap() == data);
    c.query_with(
        &format!("FETCH BINARY FROM files ID '{id}' RANGE 5000000..9000000"),
        json!({}),
        &QueryOptions::default(),
        &mut t,
    )
    .await
    .unwrap();
    assert!(*got.lock().unwrap() == data[5_000_000..9_000_000]);
    r.stop().await;
}

// @id TEST-UI-cli-007 @id UC-04-EXCEPTION-2C @type UI
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_local_file_cancels_the_insert() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION files").await;
    let e = c.query_with("INSERT INTO files DOC {} NOTE 'x' GRAPH 'SET self:F' BINARY STREAM '/no/such/file.bin'", json!({}), &QueryOptions::default(), &mut LocalFiles::default()).await.unwrap_err();
    assert!(e.code().is_some(), "{e}");
    assert_eq!(q(&mut c, "STATS").await.done["counts"]["records"], json!(0));
    r.stop().await;
}

// @id TEST-UI-cli-032 @id UC-04-EXCEPTION-2C @type UI
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_local_file_is_named_in_a_specific_error_not_a_storage_failure() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION files").await;
    let e = c
        .query_with(
            "INSERT INTO files DOC {} NOTE 'x' GRAPH 'SET self:F' BINARY STREAM '/no/such/file.bin'",
            json!({}),
            &QueryOptions::default(),
            &mut LocalFiles::default(),
        )
        .await
        .unwrap_err();
    let ClientError::Server(v) = &e else {
        panic!("expected a server error object, got {e}");
    };
    assert_eq!(v["code"], json!("BIN-UPLOAD-CANCELLED"), "{v}");
    let msg = v["message"].as_str().unwrap();
    assert!(
        msg.contains("/no/such/file.bin"),
        "the path must be named: {msg}"
    );
    assert!(
        !v["hint"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .contains("retry"),
        "retrying cannot fix a missing file: {v}"
    );
    assert_eq!(q(&mut c, "STATS").await.done["counts"]["records"], json!(0));
    r.stop().await;
}

// @id TEST-STRESS-cancel-013 @fr FR-70 @type STRESS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_stops_a_running_graph_query_and_the_connection_stays_usable() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION k").await;
    for i in 0..12 {
        q(
            &mut c,
            &format!("INSERT INTO k DOC {{}} NOTE 'n{i}' GRAPH 'SET self:K MATCH (o:K) CREATE (self)-[:E]->(o)'"),
        )
        .await;
    }
    let started = std::time::Instant::now();
    let e = c
        .query_cancellable(
            "CYPHER 'MATCH (a)-[*1..10]-(b) RETURN count(b)'",
            json!({}),
            &QueryOptions::default(),
            &mut LocalFiles::default(),
            tokio::time::sleep(std::time::Duration::from_millis(400)),
        )
        .await
        .unwrap_err();
    let ClientError::Server(v) = &e else {
        panic!("expected a server error object, got {e}");
    };
    assert_eq!(v["code"], json!("SRV-CANCELLED"), "{v}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "the cancel must not wait for the query: {:?}",
        started.elapsed()
    );
    // Same connection, next statement: answered normally and not marked cancelled.
    let n = q(&mut c, "FIND IN k RETURN ID").await;
    assert_eq!(n.done["counts"]["returned"], json!(12));
    assert_ne!(n.done["status"], json!("cancelled"), "{}", n.done);
    // A cancel that never fires leaves a finished statement alone.
    let ok = c
        .query_cancellable(
            "SHOW COLLECTIONS",
            json!({}),
            &QueryOptions::default(),
            &mut LocalFiles::default(),
            std::future::pending::<()>(),
        )
        .await
        .unwrap();
    assert_eq!(ok.done["status"], json!("ok"));
    r.stop().await;
}

// @id TEST-E2E-T1-i18n-006 @fr FR-59 @fr FR-60 @fr FR-61 @fr FR-62 @type E2E-T1
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_statements_give_the_same_structure_in_both_languages() {
    let (r, _d) = server().await;
    let mut setup = admin(&r).await;
    q(&mut setup, "CREATE COLLECTION books").await;
    q(&mut setup, "INSERT INTO books DOC {\"title\": \"Dune\", \"year\": 1965} NOTE 'desert planet politics' GRAPH 'SET self:Book'").await;
    let stmts = [
        "SHOW COLLECTIONS",
        "DESCRIBE books",
        "FIND IN books WHERE NOTE NEAR 'desert' RETURN DOC.title, SCORE",
        "FIND IN books WHERE DOC.year > 3000",
        "HELP INSERT",
        "FIND books",
        "DELETE FROM books",
        "GET FROM books ID 'nope'",
    ];
    let mut by_lang = Vec::new();
    for lang in ["en-US", "pt-BR"] {
        let mut c = Client::connect(&ConnectOptions {
            language: Some(lang.into()),
            ..opts(&r)
        })
        .await
        .unwrap();
        let mut outs = Vec::new();
        for s in stmts {
            let v = match c.query(s, json!({}), &QueryOptions::default()).await {
                Ok(o) => json!({"done": o.done, "rows": o.rows}),
                Err(ClientError::Server(e)) => e,
                Err(e) => panic!("{e}"),
            };
            outs.push(v);
        }
        by_lang.push(outs);
    }
    fn strip(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for k in [
                    "message",
                    "summary",
                    "hint",
                    "elapsed_ms",
                    "description",
                    "uploaded",
                    "_created",
                    "_updated",
                    "created",
                ] {
                    m.remove(k);
                }
                m.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let (en, pt) = (&mut by_lang[0].clone(), &mut by_lang[1].clone());
    assert_ne!(
        en[0]["done"]["summary"], pt[0]["done"]["summary"],
        "messages differ"
    );
    en.iter_mut().for_each(strip);
    pt.iter_mut().for_each(strip);
    assert_eq!(en, pt);
    r.stop().await;
}

// @id TEST-INT-sigterm-094 @fr OR-03 @id OP-sigterm @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_refuses_new_work_and_closes_cleanly() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION b").await;
    let addr = r.addr;
    let stopping = tokio::spawn(async move { r.stop().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let late = c
        .query("SHOW COLLECTIONS", json!({}), &QueryOptions::default())
        .await;
    assert!(late.is_err(), "no new statements after shutdown started");
    tokio::time::timeout(Duration::from_secs(15), stopping)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::net::TcpStream::connect(addr).await.is_err(),
        "listener closed"
    );
}

// @id TEST-INT-port-093 @fr FR-53 @id UC-20-EXCEPTION-3A @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_port_fails_with_a_clear_code() {
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        port,
        data_dir: dir.path().join("d"),
        ..Config::default()
    };
    let e = service::start(cfg, None).await.unwrap_err();
    assert_eq!(e.code, "SRV-PORT-IN-USE");
    assert!(
        e.args
            .iter()
            .any(|(k, v)| k == "port" && *v == port.to_string())
    );
}

// @id TEST-INT-i18n-099 @fr FR-52 @fr FR-63 @type INTEGRATION
#[tokio::test]
async fn syntax_errors_never_show_unfilled_placeholders() {
    let (r, _d) = server().await;
    let mut c = admin(&r).await;
    for stmt in [
        "FINDD IN books",
        "  BINARY STREAM 'x'",
        "FIND books",
        "INSERT INTO b DOC {",
    ] {
        for lang in ["en-US", "pt-BR"] {
            let o = QueryOptions {
                language: Some(lang.into()),
                ..QueryOptions::default()
            };
            let Err(ClientError::Server(v)) = c.query(stmt, json!({}), &o).await else {
                panic!("{stmt}")
            };
            let msg = v["message"].as_str().unwrap();
            assert!(!msg.contains('{'), "{stmt} [{lang}]: {msg}");
        }
    }
}

// @id TEST-INT-multi-130 @fr FR-66 @fr FR-67 @type INTEGRATION
#[tokio::test]
async fn multi_scope_find_and_mass_dry_run_over_tcp() {
    let (r, _d) = server().await;
    let mut c = Client::connect(&opts(&r)).await.unwrap();
    let o = QueryOptions::default();
    for q in ["CREATE COLLECTION a", "CREATE COLLECTION b"] {
        c.query(q, json!({}), &o).await.unwrap();
    }
    c.query(
        "INSERT INTO a DOC {\"x\":1} NOTE 'na' GRAPH 'SET self:A'",
        json!({}),
        &o,
    )
    .await
    .unwrap();
    c.query(
        "INSERT INTO b DOC {\"x\":2} NOTE 'nb' GRAPH 'SET self:B'",
        json!({}),
        &o,
    )
    .await
    .unwrap();
    let f = c
        .query("FIND IN * RETURN DOC.x, COLLECTION", json!({}), &o)
        .await
        .unwrap();
    assert_eq!(f.done["counts"]["matched"], json!(2));
    for row in &f.rows {
        assert!(
            row["collection"].is_string(),
            "row carries collection: {row}"
        );
    }
    let u = c
        .query("UPDATE * WHERE DOC.x > 0 SET DOC.y = 1", json!({}), &o)
        .await
        .unwrap();
    assert!(
        u.done["extra"]["dry_run"].is_object(),
        "dry run over TCP: {}",
        u.done
    );
    let g = c
        .query("FIND IN a WHERE DOC.y = 1", json!({}), &o)
        .await
        .unwrap();
    assert_eq!(
        g.done["counts"]["matched"],
        json!(0),
        "dry run wrote nothing"
    );
}

// @id TEST-SEC-tls-008 @fr FR-57 @fr FR-58 @fr FR-87 @type SEC
// Why: the remote path end to end over TLS, and a non-loopback bind without a certificate is
// refused at start. Per-database grants moved to the enterprise edition (ADR-0026).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn over_tls_the_password_is_checked_and_remote_bind_needs_a_certificate() {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = (dir.path().join("c.pem"), dir.path().join("k.pem"));
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    let (r, _d) = server_with(|c| {
        c.tls_cert = Some(cert.clone());
        c.tls_key = Some(key.clone());
    })
    .await;
    let tls = |user: &str, pw: &str| ConnectOptions {
        host: "localhost".into(),
        tls: true,
        tls_ca_pem: Some(ck.cert.pem().into_bytes()),
        user: Some(user.into()),
        password: Some(pw.into()),
        ..opts(&r)
    };
    let mut a = Client::connect(&tls("admin", PW)).await.unwrap();
    q(&mut a, "CREATE COLLECTION itens").await;
    let wrong = Client::connect(&tls("admin", "senha-errada-123")).await;
    assert!(wrong.is_err());
    r.stop().await;
    // A remote bind without TLS never starts.
    let d2 = tempfile::tempdir().unwrap();
    let cfg = Config {
        bind: "0.0.0.0".into(),
        port: 0,
        data_dir: d2.path().join("data"),
        workers: 2,
        ..Config::default()
    };
    let e = service::start(cfg, Some(("admin".into(), PW.into())))
        .await
        .unwrap_err();
    assert_eq!(e.code, "SRV-TLS-REQUIRED");
}

// @id TEST-SEC-edition-010 @type SEC
// Why (ADR-0026): the community server lets in only `admin`, even if the data directory holds
// other accounts, and refuses other databases.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_admin_logs_in_and_only_the_default_database_is_served() {
    let (r, _d) = server().await;
    let hash = fouralldb_core::engine::hash_secret("ana-tem-senha-1").unwrap();
    let row = json!({"password_hash": hash, "role": "admin", "created": "x"}).to_string();
    r.engine
        .ext_update(|tx| {
            tx.put(
                fouralldb_core::engine::ExtTable::Users,
                b"ana",
                row.as_bytes(),
            )
        })
        .unwrap();
    let ana = ConnectOptions {
        user: Some("ana".into()),
        password: Some("ana-tem-senha-1".into()),
        ..opts(&r)
    };
    assert!(Client::connect(&ana).await.is_err());
    let mut c = admin(&r).await;
    for s in [
        "IN DATABASE vendas SHOW COLLECTIONS",
        "CREATE DATABASE vendas",
    ] {
        let e = c.query(s, json!({}), &QueryOptions::default()).await;
        assert!(
            matches!(&e, Err(ClientError::Server(e)) if e["code"] == json!("4QL-EDITION")),
            "{s}: {e:?}"
        );
    }
    r.stop().await;
}

// @id TEST-INT-edition-011 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_external_binary_store_in_the_configuration_stops_the_community_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        port: 0,
        data_dir: dir.path().join("data"),
        workers: 2,
        ..Config::default()
    };
    cfg.binaries.insert("store".into(), "directory".into());
    let e = service::start(cfg, Some(("admin".into(), PW.into())))
        .await
        .unwrap_err();
    assert_eq!(e.code, "SRV-CONFIG");
    assert!(!dir.path().join("data").exists(), "nothing created");
}

// @id TEST-INT-found-010 @fr FR-107 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_drains_the_change_queue_in_the_background() {
    // Por quê (2026-12-16): the queue exists only with `derive = "auto"`.
    let (r, _dir) = server_with(|c| c.derive = "auto".into()).await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION notes").await;
    q(&mut c, "INSERT INTO notes DOC {\"t\": 1} NOTE 'n'").await;
    let start = Instant::now();
    loop {
        let stats = q(&mut c, "STATS").await;
        if stats.done["counts"]["derive_pending"] == json!(0)
            && stats.done["counts"]["derive_done"] == json!(1)
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            stats.done
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// @id TEST-INT-found-011 @fr FR-107 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_derive_off_the_queue_stays_empty() {
    let (r, _dir) = server_with(|c| c.derive = "off".into()).await;
    let mut c = admin(&r).await;
    q(&mut c, "CREATE COLLECTION notes").await;
    q(&mut c, "INSERT INTO notes DOC {\"t\": 1} NOTE 'n'").await;
    let stats = q(&mut c, "STATS").await;
    assert_eq!(
        stats.done["counts"]["derive_pending"],
        json!(0),
        "{:?}",
        stats.done
    );
    assert_eq!(stats.done["counts"]["derive_done"], json!(0));
}

fn tls_pair() -> (
    rcgen::CertifiedKey<rcgen::KeyPair>,
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = (dir.path().join("c.pem"), dir.path().join("k.pem"));
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    (ck, dir, cert, key)
}

async fn negotiated_group(
    r: &Running,
    ck: &rcgen::CertifiedKey<rcgen::KeyPair>,
    cfg: rustls::ClientConfig,
) -> String {
    let _ = ck;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", r.addr.port()))
        .await
        .unwrap();
    let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(cfg))
        .connect("localhost".try_into().unwrap(), tcp)
        .await
        .unwrap();
    let group = tls.get_ref().1.negotiated_key_exchange_group().unwrap();
    format!("{:?}", group.name())
}

fn roots(ck: &rcgen::CertifiedKey<rcgen::KeyPair>) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    roots
}

// @id TEST-SEC-pqtls-001 @fr FR-116 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_negotiates_the_post_quantum_hybrid_key_exchange_by_default() {
    let (ck, _dir, cert, key) = tls_pair();
    let (r, _d) = server_with(|c| {
        c.tls_cert = Some(cert.clone());
        c.tls_key = Some(key.clone());
    })
    .await;
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots(&ck))
        .with_no_client_auth();
    assert_eq!(negotiated_group(&r, &ck, cfg).await, "X25519MLKEM768");
    r.stop().await;
}

// @id TEST-SEC-pqtls-002 @fr FR-116 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_without_post_quantum_groups_still_connects_with_x25519() {
    let (ck, _dir, cert, key) = tls_pair();
    let (r, _d) = server_with(|c| {
        c.tls_cert = Some(cert.clone());
        c.tls_key = Some(key.clone());
    })
    .await;
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519];
    let cfg = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots(&ck))
        .with_no_client_auth();
    assert_eq!(negotiated_group(&r, &ck, cfg).await, "X25519");
    r.stop().await;
}

// @id TEST-INT-4ql-alias-tcp @fr FR-141 @type INTEGRATION
#[tokio::test]
async fn aliases_return_the_canonical_columns_over_tcp() {
    let (r, _d) = server().await;
    let mut c = Client::connect(&opts(&r)).await.unwrap();
    let o = QueryOptions::default();
    c.query("CREATE COLLECTION books", json!({}), &o)
        .await
        .unwrap();
    c.query(
        "INSERT INTO books D {\"title\": \"Dune\"} V 'a desert planet'",
        json!({}),
        &o,
    )
    .await
    .unwrap();
    let f = c
        .query(
            "FIND IN books WHERE D.title = 'Dune' RETURN D, D.title, V",
            json!({}),
            &o,
        )
        .await
        .unwrap();
    assert_eq!(f.done["counts"]["matched"], json!(1), "{}", f.done);
    let row = &f.rows[0];
    assert_eq!(row["DOC"]["title"], json!("Dune"), "{row}");
    assert_eq!(row["DOC.title"], json!("Dune"), "{row}");
    assert_eq!(row["NOTE"], json!("a desert planet"), "{row}");
    assert!(row.get("D").is_none(), "{row}");
}

// @id TEST-INT-join-tcp @fr FR-133 @fr FR-134 @fr FR-142 @type INTEGRATION
#[tokio::test]
async fn a_join_runs_in_one_statement_over_tcp_with_params_and_warnings() {
    let (r, _d) = server().await;
    let mut c = Client::connect(&opts(&r)).await.unwrap();
    let o = QueryOptions::default();
    for q in [
        "CREATE COLLECTION customers",
        "CREATE COLLECTION orders",
        r#"INSERT INTO customers D {"name": "Ana Souza", "city": "São Paulo"} V 'n'"#,
        r#"INSERT INTO orders D {"no": 1, "customer": "ana  souza"} V 'n', D {"no": 2, "customer": "Zé"} V 'n'"#,
    ] {
        c.query(q, json!({}), &o).await.unwrap();
    }
    let f = c
        .query(
            "FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name \
             WHERE c.DOC.city = $city RETURN o.DOC.no, c.DOC.name",
            json!({"city": "São Paulo"}),
            &o,
        )
        .await
        .unwrap();
    assert_eq!(f.done["counts"]["matched"], json!(1), "{}", f.done);
    assert_eq!(f.rows[0]["DOC.no"], json!(1));
    assert_eq!(f.rows[0]["c"], json!([{"DOC.name": "Ana Souza"}]));
    let warned = f.done["warnings"].to_string();
    assert!(warned.contains("4QL-JOIN-NORMALIZED"), "{warned}");
    let e = c
        .query("FIND IN orders AS o JOIN customers AS d", json!({}), &o)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("4QL-JOIN-ALIAS-RESERVED"), "{e}");
}
