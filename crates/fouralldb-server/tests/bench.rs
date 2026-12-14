// SPDX-License-Identifier: AGPL-3.0-only
//! NFR-02 benchmarks through the real TCP port. Run explicitly (release):
//! `cargo test --release -p fouralldb-server --test bench -- --ignored --nocapture --test-threads=1`
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_client::{Client, ConnectOptions, QueryOptions};
use fouralldb_core::engine::hnsw::{Hnsw, HnswParams};
use fouralldb_server::config::Config;
use fouralldb_server::service;
use serde_json::json;
use std::time::{Duration, Instant};

const PW: &str = "correct horse battery";

fn percentile(v: &mut [Duration], p: f64) -> Duration {
    v.sort();
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

async fn connect(port: u16) -> Client {
    Client::connect(&ConnectOptions {
        port,
        user: Some("admin".into()),
        password: Some(PW.into()),
        ..ConnectOptions::default()
    })
    .await
    .unwrap()
}

// @id TEST-PERF-get-004 @fr NFR-02 @type PERF
// @id TEST-LOAD-insert-005 @fr NFR-02 @type LOAD
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark"]
async fn get_latency_and_insert_throughput() {
    // BENCH_DIR picks the disk under test (e.g. /dev/shm to remove fsync latency from the measure).
    let dir = match std::env::var("BENCH_DIR") {
        Ok(d) => tempfile::tempdir_in(d).unwrap(),
        Err(_) => tempfile::tempdir().unwrap(),
    };
    let r = service::start(
        Config {
            port: 0,
            data_dir: dir.path().join("d"),
            ..Config::default()
        },
        Some(("admin".into(), PW.into())),
    )
    .await
    .unwrap();
    let mut c = connect(r.addr.port()).await;
    c.query("CREATE COLLECTION b", json!({}), &QueryOptions::default())
        .await
        .unwrap();
    // Batch inserts: 100 000 records in statements of 1 000.
    let t = Instant::now();
    let mut ids = Vec::new();
    for batch in 0..100 {
        let recs: Vec<String> = (0..1000)
            .map(|i| {
                format!(
                    "DOC {{\"i\": {}}} NOTE 'record number {} about topic {}' GRAPH 'SET self:B'",
                    batch * 1000 + i,
                    batch * 1000 + i,
                    i % 37
                )
            })
            .collect();
        let o = c
            .query(
                &format!("INSERT INTO b {}", recs.join(", ")),
                json!({}),
                &QueryOptions {
                    verbosity: Some("quiet".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        ids.extend(
            o.done["ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned()),
        );
    }
    let batch_rate = 100_000.0 / t.elapsed().as_secs_f64();
    // Single inserts for 10 seconds.
    let t = Instant::now();
    let mut n = 0u32;
    while t.elapsed() < Duration::from_secs(10) {
        c.query(
            "INSERT INTO b DOC $d NOTE 'single insert benchmark' GRAPH 'SET self:B'",
            json!({"d": {"n": n}}),
            &QueryOptions {
                verbosity: Some("quiet".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        n += 1;
    }
    let single_rate = f64::from(n) / t.elapsed().as_secs_f64();
    // GET by ID, 10 000 times over 100 000+ records.
    let mut lat = Vec::with_capacity(10_000);
    for i in 0..10_000 {
        let id = &ids[(i * 7919) % ids.len()];
        let t = Instant::now();
        c.query(
            "GET FROM b ID $id",
            json!({"id": id}),
            &QueryOptions::default(),
        )
        .await
        .unwrap();
        lat.push(t.elapsed());
    }
    let (p50, p99) = (percentile(&mut lat, 0.5), percentile(&mut lat, 0.99));
    println!(
        "BENCH get_p50_us={} get_p99_us={} inserts_single_per_s={single_rate:.0} inserts_batch_per_s={batch_rate:.0}",
        p50.as_micros(),
        p99.as_micros()
    );
    r.stop().await;
    assert!(p99 < Duration::from_millis(1), "GET p99 {p99:?}");
    assert!(single_rate >= 1000.0, "single inserts/s {single_rate:.0}");
    assert!(batch_rate > single_rate);
}

fn unit(dims: usize, seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut v: Vec<f32> = (0..dims)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        })
        .collect();
    let n = v.iter().map(|a| a * a).sum::<f32>().sqrt();
    v.iter_mut().for_each(|a| *a /= n);
    v
}

// @id TEST-PERF-near-007 @fr NFR-02 @type PERF
#[test]
#[ignore = "benchmark"]
fn note_near_top10_latency_on_a_large_hnsw() {
    let n: u64 = std::env::var("BENCH_VECTORS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let dims = 256;
    let t = Instant::now();
    let mut h = Hnsw::new(dims, HnswParams::default());
    for i in 0..n {
        h.insert(&unit(dims, i));
    }
    let build = t.elapsed();
    let mut lat = Vec::new();
    for q in 0..1000 {
        let v = unit(dims, 10_000_000 + q);
        let t = Instant::now();
        std::hint::black_box(h.search(&v, 40));
        lat.push(t.elapsed());
    }
    let p95 = percentile(&mut lat, 0.95);
    println!(
        "BENCH near_vectors={n} build_s={:.0} near_p95_us={}",
        build.as_secs_f64(),
        p95.as_micros()
    );
    assert!(p95 < Duration::from_millis(20), "NOTE NEAR p95 {p95:?}");
}
