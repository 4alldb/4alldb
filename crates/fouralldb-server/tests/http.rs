// SPDX-License-Identifier: AGPL-3.0-only
//! The HTTP API (ADR-0029, docs/spec/http-api.yaml) through a real port.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_client::{Client, ConnectOptions, QueryOptions};
use fouralldb_server::config::Config;
use fouralldb_server::service::{self, Running};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const PW: &str = "correct horse battery";
/// `admin:correct horse battery`.
const BASIC: &str = "Basic YWRtaW46Y29ycmVjdCBob3JzZSBiYXR0ZXJ5";

async fn server_with(f: impl FnOnce(&mut Config)) -> (Running, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config {
        port: 0,
        http_port: Some(0),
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

fn port(r: &Running) -> u16 {
    r.http_addr.unwrap().port()
}

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

/// Writes a raw request and reads until the server closes.
async fn exchange(s: &mut (impl AsyncRead + AsyncWrite + Unpin), raw: &[u8]) -> Reply {
    // The server may answer and close before reading everything: the reply still matters.
    let _ = s.write_all(raw).await;
    let mut all = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(60), s.read_to_end(&mut all))
        .await
        .expect("no reply");
    let end = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no head: {}", String::from_utf8_lossy(&all)));
    let head = String::from_utf8_lossy(&all[..end]).into_owned();
    Reply {
        status: head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        body: all[end + 4..].to_vec(),
        head,
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    let mut raw = raw.into_bytes();
    raw.extend_from_slice(body);
    raw
}

async fn send(r: &Running, raw: &[u8]) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port(r))).await.unwrap();
    exchange(&mut s, raw).await
}

async fn get(r: &Running, path: &str, auth: &str) -> Reply {
    send(r, &request("GET", path, &[("Authorization", auth)], b"")).await
}

async fn post(r: &Running, body: Value) -> Reply {
    let headers = [
        ("Authorization", BASIC),
        ("Content-Type", "application/json"),
    ];
    send(
        r,
        &request("POST", "/v1/query", &headers, body.to_string().as_bytes()),
    )
    .await
}

/// One statement that must succeed.
async fn q(r: &Running, text: &str, params: Value) -> Value {
    let reply = post(r, json!({"text": text, "params": params})).await;
    assert_eq!(reply.status, 200, "{text}: {}", reply.json());
    reply.json()
}

async fn upload(r: &Running, name: &str, data: &[u8]) -> Reply {
    let headers = [
        ("Authorization", BASIC),
        ("Content-Type", "application/octet-stream"),
    ];
    send(
        r,
        &request("POST", &format!("/v1/uploads?name={name}"), &headers, data),
    )
    .await
}

fn bytes(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| (i.wrapping_mul(31) ^ (i >> 9)) as u8)
        .collect()
}

async fn tcp_client(r: &Running) -> Result<Client, fouralldb_client::ClientError> {
    Client::connect(&ConnectOptions {
        port: r.addr.port(),
        user: Some("admin".into()),
        password: Some(PW.into()),
        ..ConnectOptions::default()
    })
    .await
}

// @id TEST-E2E-T2-http-001 @fr FR-92 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_http_listener_is_off_unless_a_port_is_set() {
    let (r, _d) = server_with(|c| c.http_port = None).await;
    assert_eq!(r.http_addr, None);
    r.stop().await;
}

// @id TEST-E2E-T2-http-002 @fr FR-96 @fr FR-93 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_information_names_edition_user_capabilities_and_limits_for_password_and_token() {
    let (r, _d) = server_with(|c| c.max_statement_bytes = 4096).await;
    let v = get(&r, "/v1/server", BASIC).await;
    assert_eq!(v.status, 200);
    assert_eq!(v.header("cache-control"), Some("no-store"));
    let v = v.json();
    assert_eq!(
        (
            &v["product"],
            &v["api"],
            &v["edition"],
            &v["user"],
            &v["role"]
        ),
        (
            &json!("4alldb"),
            &json!(1),
            &json!("Community"),
            &json!("admin"),
            &json!("admin")
        )
    );
    assert_eq!(v["database"], json!("default"));
    assert_eq!(v["capabilities"], json!([]));
    assert_eq!(v["limits"]["max_statement_bytes"], json!(4096));
    assert_eq!(v["limits"]["max_upload_bytes"], json!(1u64 << 30));
    let token = q(&r, "CREATE TOKEN FOR admin", json!({})).await["rows"][0]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let v = get(&r, "/v1/server", &format!("Bearer {token}")).await;
    assert_eq!((v.status, &v.json()["user"]), (200, &json!("admin")));
    r.stop().await;
}

// @id TEST-SEC-http-003 @fr FR-93 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_route_needs_valid_credentials_and_a_failure_is_delayed() {
    let (r, _d) = server().await;
    let routes = [
        ("GET", "/v1/server"),
        ("POST", "/v1/query"),
        ("POST", "/v1/uploads?name=a"),
        ("DELETE", "/v1/uploads/x"),
        ("GET", "/nothing"),
    ];
    for (method, path) in routes {
        let v = send(&r, &request(method, path, &[], b"")).await;
        assert_eq!(
            (v.status, v.json()["code"].clone()),
            (401, json!("AUTH-REQUIRED")),
            "{path}"
        );
    }
    for bad in [
        "Basic YWRtaW46d3Jvbmc=",
        "Basic !!!",
        "Bearer 4adb_nope_nope",
        "Digest x",
    ] {
        let t = Instant::now();
        let v = get(&r, "/v1/server", bad).await;
        assert_eq!(
            (v.status, v.json()["code"].clone()),
            (401, json!("AUTH-FAILED")),
            "{bad}"
        );
        assert!(t.elapsed() >= Duration::from_millis(300), "{bad}");
    }
    r.stop().await;
}

// @id TEST-CONTRACT-http-004 @fr FR-94 @type CONTRACT
// Why: n8n and MCP clients must see the same rows, codes and messages as the TCP clients.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_statement_answers_the_same_over_http_and_over_tcp_in_both_languages() {
    let (r, _d) = server().await;
    q(&r, "CREATE COLLECTION books", json!({})).await;
    let ins = q(
        &r,
        "INSERT INTO books DOC $d NOTE $n GRAPH 'SET self:Book'",
        json!({"d": {"title": "Dune", "year": 1965}, "n": "desert planet"}),
    )
    .await;
    assert_eq!(ins["ids"].as_array().unwrap().len(), 1);
    let text = "FIND IN books WHERE DOC.year = $y RETURN DOC.title, DOC.year";
    let http = q(&r, text, json!({"y": 1965})).await;
    let mut c = tcp_client(&r).await.unwrap();
    let tcp = c
        .query(text, json!({"y": 1965}), &QueryOptions::default())
        .await
        .unwrap();
    assert_eq!(http["rows"], json!(tcp.rows));
    for k in ["status", "counts", "ids", "columns", "summary", "warnings"] {
        assert_eq!(http[k], tcp.done[k], "{k}");
    }
    let mut messages = Vec::new();
    for lang in ["en-US", "pt-BR"] {
        let v = post(
            &r,
            json!({"text": "FIND IN\n  nowhere WHERE", "language": lang}),
        )
        .await;
        assert_eq!(v.status, 400);
        let v = v.json();
        assert!(v["code"].as_str().unwrap().starts_with("4QL-SYNTAX"), "{v}");
        assert_eq!(v["line"], json!(2));
        messages.push(v["message"].as_str().unwrap().to_owned());
    }
    assert_ne!(messages[0], messages[1]);
    r.stop().await;
}

// @id TEST-CONTRACT-http-005 @fr FR-94 @type CONTRACT
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_http_status_follows_the_error_code() {
    let (r, _d) = server().await;
    q(&r, "CREATE COLLECTION a", json!({})).await;
    for (body, status, code) in [
        (
            json!({"text": "FIND IN nowhere"}),
            404,
            "4QL-COLL-NOT-FOUND",
        ),
        (
            json!({"text": "CREATE COLLECTION a"}),
            409,
            "4QL-COLL-EXISTS",
        ),
        (
            json!({"text": "SHOW COLLECTIONS", "database": "other"}),
            403,
            "4QL-EDITION",
        ),
        (json!({"text": "SET LANGUAGE 'pt-BR'"}), 400, "API-REQUEST"),
        (json!({"text": "USE default"}), 400, "API-REQUEST"),
        (json!({"params": {}}), 400, "API-REQUEST"),
        (json!([1]), 400, "API-REQUEST"),
    ] {
        let v = post(&r, body.clone()).await;
        assert_eq!(
            (v.status, v.json()["code"].clone()),
            (status, json!(code)),
            "{body}"
        );
    }
    r.stop().await;
}

// @id TEST-SEC-http-006 @fr FR-94 @fr NFR-03 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_mistyped_and_unknown_requests_are_refused() {
    let (r, _d) = server_with(|c| c.max_statement_bytes = 100).await;
    let v = post(
        &r,
        json!({"text": format!("SHOW COLLECTIONS {}", " ".repeat(200))}),
    )
    .await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (413, json!("SRV-STATEMENT-LIMIT"))
    );
    // A declared size over the cap is refused without waiting for the bytes.
    let raw = format!(
        "POST /v1/query HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\nContent-Type: application/json\r\nContent-Length: 9000000\r\nConnection: close\r\n\r\n"
    );
    let v = send(&r, raw.as_bytes()).await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (413, json!("API-REQUEST-LIMIT"))
    );
    let headers = [("Authorization", BASIC), ("Content-Type", "text/plain")];
    let v = send(&r, &request("POST", "/v1/query", &headers, b"{}")).await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (400, json!("API-REQUEST"))
    );
    let v = get(&r, "/v2/server", BASIC).await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (404, json!("API-NOT-FOUND"))
    );
    assert_eq!(v.header("access-control-allow-origin"), None);
    r.stop().await;
}

// @id TEST-E2E-T2-http-007 @fr FR-95 @type E2E-T2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binary_goes_up_and_comes_back_and_the_upload_is_used_once() {
    let (r, _d) = server().await;
    q(&r, "CREATE COLLECTION f", json!({})).await;
    let data = bytes(5 << 20);
    let up = upload(&r, "relat%C3%B3rio.bin", &data).await;
    assert_eq!(up.status, 201, "{}", up.json());
    let up = up.json();
    assert_eq!(up["size"], json!(data.len()));
    assert!(up["expires"].as_str().unwrap().ends_with('Z'));
    let file = format!("upload:{}/relatório.bin", up["upload_id"].as_str().unwrap());
    let insert = "INSERT INTO f DOC {} NOTE 'a file' GRAPH 'SET self:F' BINARY STREAM $file";
    // A statement that fails keeps the upload for the retry.
    let v = post(
        &r,
        json!({"text": insert.replace("INTO f", "INTO nowhere"), "params": {"file": file}}),
    )
    .await;
    assert_eq!(v.status, 404);
    let id = q(&r, insert, json!({"file": file})).await["ids"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let v = post(&r, json!({"text": insert, "params": {"file": file}})).await;
    assert_eq!(v.json()["code"], json!("BIN-UPLOAD-NOT-FOUND"));

    let fetch = "FETCH BINARY FROM f ID $id";
    let got = post(&r, json!({"text": fetch, "params": {"id": id}})).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.header("content-type"), Some("application/octet-stream"));
    assert_eq!(
        got.header("content-length"),
        Some(data.len().to_string().as_str())
    );
    assert_eq!(got.header("x-4alldb-name"), Some("relat%C3%B3rio.bin"));
    assert_eq!(got.header("x-4alldb-hash").map(str::len), Some(64));
    assert_eq!(got.header("x-4alldb-warnings"), None);
    assert!(got.body == data);
    let got = post(
        &r,
        json!({"text": format!("{fetch} RANGE 10..99999999"), "params": {"id": id}}),
    )
    .await;
    assert_eq!(got.header("x-4alldb-warnings"), Some("BIN-RANGE-TRUNCATED"));
    assert!(got.body == data[10..]);
    let v = post(
        &r,
        json!({"text": "FETCH BINARY FROM f ID $id TO '/tmp/x'", "params": {"id": id}}),
    )
    .await;
    assert_eq!(v.json()["code"], json!("API-REQUEST"));
    r.stop().await;
}

// @id TEST-SEC-http-008 @fr FR-95 @fr NFR-03 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_refuse_paths_and_excess_bytes_and_can_be_discarded() {
    let (r, _d) = server_with(|c| c.http_max_upload_bytes = 1000).await;
    for name in ["", "..", "a%2Fb", "..%2Fx", "a%5Cb", "%00", "%zz", "%FF"] {
        let v = upload(&r, name, b"x").await;
        assert_eq!(
            (v.status, v.json()["code"].clone()),
            (400, json!("API-REQUEST")),
            "{name}"
        );
    }
    let v = upload(&r, "big", &bytes(1001)).await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (413, json!("API-REQUEST-LIMIT"))
    );
    // Without Content-Length the limit is enforced while the body is read.
    let mut raw = format!(
        "POST /v1/uploads?name=big HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for _ in 0..3 {
        raw.extend_from_slice(b"190\r\n");
        raw.extend_from_slice(&[b'a'; 400]);
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(b"0\r\n\r\n");
    let v = send(&r, &raw).await;
    assert_eq!(v.json()["code"], json!("API-REQUEST-LIMIT"));
    let id = upload(&r, "ok", &bytes(1000)).await.json()["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = _d.path().join("data/http-uploads");
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "partial files are removed"
    );
    let del = |id: String| {
        request(
            "DELETE",
            &format!("/v1/uploads/{id}"),
            &[("Authorization", BASIC)],
            b"",
        )
    };
    assert_eq!(send(&r, &del(id.clone())).await.status, 204);
    assert_eq!(send(&r, &del(id)).await.status, 404);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    r.stop().await;
}

// @id TEST-INT-http-009 @fr FR-95 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_upload_cannot_be_used() {
    let (r, _d) = server_with(|c| c.http_upload_ttl_secs = 0).await;
    q(&r, "CREATE COLLECTION f", json!({})).await;
    let id = upload(&r, "a", b"abc").await.json()["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let v = post(
        &r,
        json!({"text": "INSERT INTO f DOC {} NOTE 'n' GRAPH 'SET self:F' BINARY STREAM $f", "params": {"f": format!("upload:{id}/a")}}),
    )
    .await;
    assert_eq!(v.json()["code"], json!("BIN-UPLOAD-NOT-FOUND"));
    r.stop().await;
}

// @id TEST-SEC-http-010 @fr FR-92 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_certificate_the_api_speaks_https_only() {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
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
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(ck.cert.pem().as_bytes()).unwrap())
        .unwrap();
    #[allow(deprecated, reason = "same ring provider as the server (ADR-0011)")]
    let client = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = TcpStream::connect(("127.0.0.1", port(&r))).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(client))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let raw = request("GET", "/v1/server", &[("Authorization", BASIC)], b"");
    assert_eq!(exchange(&mut tls, &raw).await.status, 200);
    let mut plain = TcpStream::connect(("127.0.0.1", port(&r))).await.unwrap();
    let _ = plain.write_all(&raw).await;
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), plain.read_to_end(&mut got)).await;
    assert!(!got.starts_with(b"HTTP/"));
    r.stop().await;
}

// @id TEST-SEC-http-011 @fr FR-92 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_bind_needs_tls_and_a_busy_http_port_names_its_setting() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        port: 0,
        http_port: Some(0),
        bind: "0.0.0.0".into(),
        data_dir: dir.path().join("a"),
        ..Config::default()
    };
    let e = service::start(cfg.clone(), None).await.unwrap_err();
    assert_eq!(e.code, "SRV-TLS-REQUIRED");
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cfg = Config {
        bind: "127.0.0.1".into(),
        http_port: Some(busy.local_addr().unwrap().port()),
        ..cfg
    };
    let e = service::start(cfg, None).await.unwrap_err();
    assert_eq!(e.code, "SRV-PORT-IN-USE");
    assert!(e.args.contains(&("key".into(), "http_port".into())), "{e}");
}

// @id TEST-STRESS-http-012 @fr FR-92 @fr NFR-03 @type STRESS
// Why: HTTP and TCP share max_connections; an idle HTTP peer must not keep a slot for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connection_limit_is_shared_and_idle_http_connections_are_dropped() {
    let (r, _d) = server_with(|c| c.max_connections = 1).await;
    let held = tcp_client(&r).await.unwrap();
    let v = get(&r, "/v1/server", BASIC).await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (503, json!("SRV-CONN-LIMIT"))
    );
    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // One connection that never sends, then one kept alive after its answer.
    for keep_alive in [false, true] {
        let mut idle = TcpStream::connect(("127.0.0.1", port(&r))).await.unwrap();
        if keep_alive {
            let raw =
                format!("GET /v1/server HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\n\r\n");
            idle.write_all(raw.as_bytes()).await.unwrap();
        }
        let mut all = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), idle.read_to_end(&mut all))
            .await
            .expect("the idle connection was never closed")
            .unwrap();
        assert_eq!(all.starts_with(b"HTTP/1.1 200"), keep_alive);
        tcp_client(&r).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    r.stop().await;
}

// @id TEST-STRESS-http-013 @fr FR-97 @type STRESS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_the_connection_cancels_the_running_statement() {
    let (r, _d) = server_with(|c| c.slow_query_ms = 100).await;
    q(&r, "CREATE COLLECTION k", json!({})).await;
    for i in 0..12 {
        q(
            &r,
            &format!("INSERT INTO k DOC {{}} NOTE 'n{i}' GRAPH 'SET self:K MATCH (o:K) CREATE (self)-[:E]->(o)'"),
            json!({}),
        )
        .await;
    }
    let body = json!({"text": "CYPHER 'MATCH (a)-[*1..10]-(b) RETURN count(b)'"}).to_string();
    let raw = request(
        "POST",
        "/v1/query",
        &[
            ("Authorization", BASIC),
            ("Content-Type", "application/json"),
        ],
        body.as_bytes(),
    );
    let mut s = TcpStream::connect(("127.0.0.1", port(&r))).await.unwrap();
    s.write_all(&raw).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(s);
    let started = Instant::now();
    loop {
        let slow = q(&r, "SHOW SLOW", json!({})).await;
        if slow["rows"].to_string().contains("*1..10") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the statement kept running"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.stop().await;
}

// @id TEST-STRESS-http-019 @fr FR-94 @fr FR-97 @type STRESS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_statement_over_the_time_limit_answers_504_and_stops() {
    let (r, _d) = server_with(|c| {
        c.query_timeout_secs = 5;
        c.slow_query_ms = 100;
    })
    .await;
    q(&r, "CREATE COLLECTION k", json!({})).await;
    for i in 0..12 {
        q(
            &r,
            &format!("INSERT INTO k DOC {{}} NOTE 'n{i}' GRAPH 'SET self:K MATCH (o:K) CREATE (self)-[:E]->(o)'"),
            json!({}),
        )
        .await;
    }
    let v = post(
        &r,
        json!({"text": "CYPHER 'MATCH (a)-[*1..10]-(b) RETURN count(b)'"}),
    )
    .await;
    assert_eq!(
        (v.status, v.json()["code"].clone()),
        (504, json!("SRV-TIMEOUT"))
    );
    let started = Instant::now();
    while !q(&r, "SHOW SLOW", json!({})).await["rows"]
        .to_string()
        .contains("*1..10")
    {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the statement kept running"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.stop().await;
}

// @id TEST-INT-http-014 @fr FR-92 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_does_not_wait_for_an_idle_http_connection() {
    let (r, _d) = server().await;
    let _idle = TcpStream::connect(("127.0.0.1", port(&r))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let t = Instant::now();
    r.stop().await;
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// The real executable, so it can be killed and its memory measured.
struct Daemon {
    child: std::process::Child,
    http: u16,
}

impl Daemon {
    async fn start(dir: &std::path::Path) -> Daemon {
        let free = || {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let (port, http) = (free(), free());
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_4alldbd"))
            .env("FOURALLDB_CONFIG", "")
            .env("FOURALLDB_ADMIN_PASSWORD", PW)
            .env("FOURALLDB_PORT", port.to_string())
            .env("FOURALLDB_HTTP_PORT", http.to_string())
            .env("FOURALLDB_DATA_DIR", dir)
            .env("FOURALLDB_DB_CACHE_MIB", "16")
            // The engine decompresses one chunk per worker: fixed so the bound means the same everywhere.
            .env("FOURALLDB_WORKERS", "4")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let d = Daemon { child, http };
        let t = Instant::now();
        while TcpStream::connect(("127.0.0.1", http)).await.is_err() {
            assert!(t.elapsed() < Duration::from_secs(30), "not listening");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        d
    }

    async fn send(&self, raw: &[u8]) -> Reply {
        let mut s = TcpStream::connect(("127.0.0.1", self.http)).await.unwrap();
        exchange(&mut s, raw).await
    }

    async fn query(&self, text: &str, params: Value) -> Reply {
        let headers = [
            ("Authorization", BASIC),
            ("Content-Type", "application/json"),
        ];
        let body = json!({"text": text, "params": params}).to_string();
        self.send(&request("POST", "/v1/query", &headers, body.as_bytes()))
            .await
    }

    /// Streams `mib` MiB of generated data without holding it.
    async fn upload(&self, mib: usize, finish: bool) -> Option<Reply> {
        let mut s = TcpStream::connect(("127.0.0.1", self.http)).await.unwrap();
        let head = format!(
            "POST /v1/uploads?name=big HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            mib << 20
        );
        s.write_all(head.as_bytes()).await.unwrap();
        let block = bytes(1 << 20);
        for i in 0..if finish { mib } else { mib / 2 } {
            let mut b = block.clone();
            b[..8].copy_from_slice(&(i as u64).to_le_bytes());
            s.write_all(&b).await.unwrap();
        }
        if !finish {
            return None;
        }
        Some(exchange(&mut s, b"").await)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// @id TEST-PERF-http-015 @fr FR-95 @fr NFR-04 @type PERF
// @id TEST-CRASH-http-016 @fr FR-95 @fr NFR-04 @type CRASH
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_binary_needs_bounded_memory_and_a_killed_upload_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let d = Daemon::start(&data).await;
    assert_eq!(d.query("CREATE COLLECTION f", json!({})).await.status, 200);
    let up = d.upload(384, true).await.unwrap();
    assert_eq!(up.status, 201, "{}", up.json());
    let file = format!("upload:{}/big", up.json()["upload_id"].as_str().unwrap());
    let ins = d
        .query(
            "INSERT INTO f DOC {} NOTE 'n' GRAPH 'SET self:F' BINARY STREAM $f COMPRESSION fast",
            json!({"f": file}),
        )
        .await;
    assert_eq!(ins.status, 200, "{}", ins.json());
    let id = ins.json()["ids"][0].as_str().unwrap().to_owned();
    let got = d
        .query("FETCH BINARY FROM f ID $id", json!({"id": id}))
        .await;
    assert_eq!(got.body.len(), 384 << 20);
    let status = std::fs::read_to_string(format!("/proc/{}/status", d.child.id())).unwrap();
    let peak_kib: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next())
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        peak_kib < 256 * 1024,
        "peak RSS {peak_kib} KiB for a 384 MiB binary"
    );
    d.upload(64, false).await;
    drop(d);
    let d = Daemon::start(&data).await;
    // The port accepts before the server is up: the first answer marks the end of the startup.
    assert_eq!(d.query("SHOW COLLECTIONS", json!({})).await.status, 200);
    assert_eq!(
        std::fs::read_dir(data.join("http-uploads"))
            .unwrap()
            .count(),
        0
    );
    let n = d.query("FIND IN f RETURN ID", json!({})).await.json();
    assert_eq!(n["counts"]["returned"], json!(1));
}

// @id TEST-PERF-http-017 @fr FR-92 @type PERF
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_connections_do_not_accumulate_memory() {
    let dir = tempfile::tempdir().unwrap();
    let d = Daemon::start(&dir.path().join("data")).await;
    let rss = || {
        std::fs::read_to_string(format!("/proc/{}/status", d.child.id()))
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .and_then(|v| v.split_whitespace().next())
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let churn = async |n: usize| {
        for _ in 0..n {
            let mut s = TcpStream::connect(("127.0.0.1", d.http)).await.unwrap();
            s.shutdown().await.unwrap();
            let _ = s.read_to_end(&mut Vec::new()).await;
        }
    };
    churn(2000).await;
    let before = rss();
    churn(10_000).await;
    let grown = rss().saturating_sub(before);
    assert!(grown < 4 * 1024, "{grown} KiB kept after 10000 connections");
}

// @id TEST-INT-http-018 @fr OR-03 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_refuses_new_http_connections_while_waiting_for_running_ones() {
    let (r, _d) = server_with(|c| c.shutdown_grace_secs = 3).await;
    let port = port(&r);
    let mut busy = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!(
        "POST /v1/uploads?name=a HTTP/1.1\r\nHost: x\r\nAuthorization: {BASIC}\r\nContent-Length: 100\r\n\r\nx"
    );
    busy.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stopping = tokio::spawn(r.stop());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        TcpStream::connect(("127.0.0.1", port)).await.is_err(),
        "the HTTP port still accepts during shutdown"
    );
    stopping.await.unwrap();
}

// @id TEST-INT-http-019 @fr FR-95 @type INTEGRATION
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_time_to_live_over_one_year_is_refused_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        port: 0,
        http_port: Some(0),
        data_dir: dir.path().join("data"),
        http_upload_ttl_secs: u64::MAX,
        ..Config::default()
    };
    let err = cfg.validate().unwrap_err();
    assert_eq!(err.key, "http_upload_ttl_secs");
}

// @id TEST-SEC-http-020 @fr FR-95 @type SEC
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_is_consumed_only_under_the_name_it_was_sent_with() {
    let (r, _d) = server().await;
    q(&r, "CREATE COLLECTION f", json!({})).await;
    let id = upload(&r, "a.txt", b"abc").await.json()["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let insert = |name: &str| json!({"text": "INSERT INTO f DOC {} NOTE 'n' GRAPH 'SET self:F' BINARY STREAM $f", "params": {"f": format!("upload:{id}/{name}")}});
    let v = post(&r, insert("b.exe")).await;
    assert_eq!(v.json()["code"], json!("BIN-UPLOAD-NOT-FOUND"));
    assert_eq!(post(&r, insert("a.txt")).await.status, 200);
    r.stop().await;
}
