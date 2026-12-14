// SPDX-License-Identifier: AGPL-3.0-only
//! Elaboration prototype: bounded-memory streaming of a large binary (FR-24, NFR-02 upload).
//! `cargo test -p fouralldb-core --release --test blob_stream_eval -- --ignored --nocapture`
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

use fouralldb_core::blob::{BlobStore, ChunkParams, Level};
use std::io::Read;
use std::time::Instant;

/// Cheap source: a shared 16 MiB semi-compressible base buffer copied with memcpy, with a block
/// counter stamped every 4 KiB so no two chunks are identical (no accidental deduplication).
struct Stamped {
    base: &'static [u8],
    pos: u64,
    left: u64,
}

fn base() -> &'static [u8] {
    static BASE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let mut v = vec![0u8; 16 << 20];
        let mut g = SemiCompressible {
            left: 16 << 20,
            x: 0x9e3779b97f4a7c15,
        };
        g.read_exact(&mut v).unwrap();
        v
    })
}

impl Stamped {
    fn new(total: u64) -> Self {
        Stamped {
            base: base(),
            pos: 0,
            left: total,
        }
    }
}

impl Read for Stamped {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Copy at most up to the next 4 KiB block boundary, stamping the block counter at its start.
        let in_block = (self.pos % 4096) as usize;
        let n = (buf.len() as u64)
            .min(self.left)
            .min((4096 - in_block) as u64) as usize;
        let off = (self.pos % self.base.len() as u64) as usize;
        let n = n.min(self.base.len() - off);
        buf[..n].copy_from_slice(&self.base[off..off + n]);
        if in_block == 0 && n >= 8 {
            buf[..8].copy_from_slice(&(self.pos / 4096).to_le_bytes());
        }
        self.pos += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Semi-compressible data: random words drawn from a small dictionary plus noise.
struct SemiCompressible {
    left: u64,
    x: u64,
}

impl Read for SemiCompressible {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        const WORDS: [&[u8]; 8] = [
            b"record ", b"vector ", b"graph ", b"binary ", b"4alldb ", b"chunk ", b"note ",
            b"zstd ",
        ];
        let mut i = 0;
        while i < n {
            self.x ^= self.x << 13;
            self.x ^= self.x >> 7;
            self.x ^= self.x << 17;
            if self.x.is_multiple_of(4) {
                buf[i] = (self.x >> 32) as u8;
                i += 1;
            } else {
                let w = WORDS[(self.x >> 40) as usize % WORDS.len()];
                let k = w.len().min(n - i);
                buf[i..i + k].copy_from_slice(&w[..k]);
                i += k;
            }
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn vm_rss_kib() -> u64 {
    status_kib("VmRSS:")
}

fn vm_hwm_kib() -> u64 {
    status_kib("VmHWM:")
}

fn status_kib(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.trim().trim_end_matches(" kB").trim().parse().ok())
        .unwrap_or(0)
}

// @id TEST-STRESS-mem-009 @fr FR-24 @type STRESS
// @id TEST-PERF-upload-008 @fr NFR-02 @type PERF
#[test]
#[ignore = "prototype measurement; run explicitly"]
fn four_gib_upload_and_download_with_bounded_memory() {
    let gib: u64 = std::env::var("BLOB_EVAL_GIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let dir = tempfile::tempdir().unwrap();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let store = BlobStore::open(dir.path(), ChunkParams::default(), workers).unwrap();
    let baseline = vm_rss_kib() / 1024;
    let mut probe = Stamped::new(1 << 30);
    let t = Instant::now();
    std::io::copy(&mut probe, &mut std::io::sink()).unwrap();
    let gen_mbs = 1073.741824 / t.elapsed().as_secs_f64();
    let mut cdc_only = Stamped::new(1 << 30);
    let t = Instant::now();
    let mut h = blake3::Hasher::new();
    for c in fastcdc::v2020::StreamCDC::new(&mut cdc_only, 1 << 20, 4 << 20, 16 << 20) {
        let c = c.unwrap();
        h.update(&c.data);
        std::hint::black_box(blake3::hash(&c.data));
    }
    let cdc_mbs = 1073.741824 / t.elapsed().as_secs_f64();
    println!("source_only={gen_mbs:.0}MB/s source+cdc+2xblake3={cdc_mbs:.0}MB/s");
    let mut src = Stamped::new(gib << 30);
    let t = Instant::now();
    let level = std::env::var("BLOB_EVAL_LEVEL")
        .ok()
        .and_then(|l| Level::parse(&l))
        .unwrap_or(Level::Fast);
    let ing = store
        .ingest(&mut src, level, Some("big.bin"), &|_| None, &mut |_| {})
        .unwrap();
    let up = t.elapsed().as_secs_f64();
    let list: Vec<_> = ing.chunks.iter().map(|c| (c.hash, c.loc)).collect();
    let t = Instant::now();
    let mut sink = std::io::sink();
    let st = store.read_range(&list, 0, ing.size, &mut sink).unwrap();
    let down = t.elapsed().as_secs_f64();
    let hwm = vm_hwm_kib() / 1024;
    let mb = ing.size as f64 / 1e6;
    println!(
        "size={}GiB chunks={} stored={}MB ratio={:.2} upload={:.0}MB/s download={:.0}MB/s peak_rss={}MiB baseline_rss={}MiB workers={}",
        gib,
        ing.chunks.len(),
        ing.stored_size() / 1_000_000,
        ing.size as f64 / ing.stored_size() as f64,
        mb / up,
        mb / down,
        hwm,
        baseline,
        workers
    );
    assert_eq!(st.bytes, ing.size);
    assert!(
        hwm < 256,
        "peak RSS {hwm} MiB must stay below 256 MiB for a {gib} GiB binary"
    );
}
