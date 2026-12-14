// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

fn small() -> ChunkParams {
    ChunkParams {
        min: 16 << 10,
        avg: 64 << 10,
        max: 256 << 10,
    }
}

fn random_bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// In-memory chunk index standing in for the KV `chunks` table.
#[derive(Default)]
struct Index(Mutex<HashMap<[u8; 32], ChunkLoc>>);
impl Index {
    fn lookup(&self, h: &[u8; 32]) -> Option<ChunkLoc> {
        self.0.lock().unwrap().get(h).copied()
    }
    fn record(&self, ing: &Ingested) {
        let mut m = self.0.lock().unwrap();
        for c in &ing.chunks {
            m.insert(c.hash, c.loc);
        }
    }
}

fn ingest(store: &BlobStore, idx: &Index, data: &[u8], level: Level) -> Ingested {
    let ing = store
        .ingest(
            &mut &data[..],
            level,
            Some("f.bin"),
            &|h| idx.lookup(h),
            &mut |_| {},
        )
        .unwrap();
    idx.record(&ing);
    ing
}

fn read_all(store: &BlobStore, ing: &Ingested) -> Vec<u8> {
    let list: Vec<_> = ing.chunks.iter().map(|c| (c.hash, c.loc)).collect();
    let mut out = Vec::new();
    store.read_range(&list, 0, ing.size, &mut out).unwrap();
    out
}

// @id TEST-UNIT-blob-050 @fr FR-25 @type UNIT
#[test]
fn chunks_respect_size_bounds_and_whole_file_hash() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 4).unwrap();
    let data = random_bytes(4 << 20, 7);
    let ing = ingest(&store, &Index::default(), &data, Level::None);
    assert_eq!(ing.size, data.len() as u64);
    assert_eq!(ing.hash, *blake3::hash(&data).as_bytes());
    let last = ing.chunks.len() - 1;
    for (i, c) in ing.chunks.iter().enumerate() {
        assert!(c.loc.raw <= small().max);
        if i != last {
            assert!(c.loc.raw >= small().min);
        }
    }
    let avg = data.len() / ing.chunks.len();
    assert!((32 << 10..=128 << 10).contains(&avg), "avg {avg}");
}

// @id TEST-UNIT-blob-051 @fr FR-25 @type UNIT
#[test]
fn inserting_bytes_in_the_middle_keeps_most_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let idx = Index::default();
    let a = random_bytes(3 << 20, 11);
    let mut b = a.clone();
    b.splice(1_500_000..1_500_000, b"0123456789".iter().copied());
    let ia = ingest(&store, &idx, &a, Level::None);
    let ib = ingest(&store, &idx, &b, Level::None);
    let reused = ib.chunks.iter().filter(|c| !c.is_new).count();
    assert!(
        reused * 10 >= ib.chunks.len() * 8,
        "reused {reused} of {}",
        ib.chunks.len()
    );
    assert_eq!(read_all(&store, &ia), a);
    assert_eq!(read_all(&store, &ib), b);
}

// @id TEST-UNIT-blob-052 @fr FR-29 @type UNIT
#[test]
fn incompressible_chunks_are_stored_raw_and_compressible_ones_are_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let idx = Index::default();
    let noise = ingest(&store, &idx, &random_bytes(300_000, 3), Level::Balanced);
    assert!(
        noise
            .chunks
            .iter()
            .all(|c| !c.loc.compressed && c.loc.stored == c.loc.raw)
    );
    let zeros = ingest(&store, &idx, &vec![b'a'; 300_000], Level::Balanced);
    assert!(
        zeros
            .chunks
            .iter()
            .any(|c| c.loc.compressed && c.loc.stored * 10 < c.loc.raw)
    );
}

// @id TEST-UNIT-blob-053 @fr FR-28 @type UNIT
#[test]
fn every_level_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let text: Vec<u8> = b"the quick brown fox jumps over the lazy dog. ".repeat(20_000);
    for name in ["none", "FAST", "balanced", "High", "ultra"] {
        let level = Level::parse(name).unwrap();
        assert_eq!(Level::parse(level.as_str()), Some(level));
        let ing = ingest(&store, &Index::default(), &text, level);
        assert_eq!(read_all(&store, &ing), text, "{name}");
        assert_eq!(
            ing.chunks.iter().any(|c| c.loc.compressed),
            level != Level::None,
            "{name}"
        );
    }
    assert_eq!(Level::parse("max"), None);
}

// @id TEST-UNIT-blob-054 @fr FR-30 @type UNIT
#[test]
fn parallel_compression_keeps_chunk_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 8).unwrap();
    let mut data = Vec::new();
    for i in 0..40u8 {
        data.extend(std::iter::repeat_n(i, 20_000));
        data.extend(random_bytes(60_000, i as u64 + 100));
    }
    let ing = ingest(&store, &Index::default(), &data, Level::Fast);
    assert!(ing.chunks.len() >= 16);
    assert_eq!(read_all(&store, &ing), data);
}

// @id TEST-UNIT-blob-055 @fr FR-31 @type UNIT
#[test]
fn range_reads_touch_only_covering_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 4).unwrap();
    let data = random_bytes(2 << 20, 21);
    let ing = ingest(&store, &Index::default(), &data, Level::Fast);
    let list: Vec<_> = ing.chunks.iter().map(|c| (c.hash, c.loc)).collect();
    let mut bounds = vec![0u64];
    for c in &ing.chunks {
        bounds.push(bounds.last().unwrap() + c.loc.raw as u64);
    }
    let b1 = bounds[1];
    for (s, e) in [
        (0, 10),
        (b1 - 5, b1 + 5),
        (1_000_000, 1_000_100),
        (data.len() as u64 - 7, data.len() as u64),
    ] {
        let mut out = Vec::new();
        let st = store.read_range(&list, s, e, &mut out).unwrap();
        assert_eq!(out, &data[s as usize..e as usize]);
        let expected = bounds.windows(2).filter(|w| w[0] < e && w[1] > s).count();
        assert_eq!(st.chunks_read, expected, "range {s}..{e}");
    }
    let mut out = Vec::new();
    assert!(matches!(
        store.read_range(&list, 10, 5, &mut out),
        Err(BlobError::Range { .. })
    ));
    assert!(
        matches!(store.read_range(&list, data.len() as u64, data.len() as u64 + 1, &mut out), Err(BlobError::Range { size }) if size == data.len() as u64)
    );
}

// @id TEST-INT-blob-021 @fr FR-27 @type INTEGRATION
#[test]
fn identical_binaries_store_their_chunks_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let idx = Index::default();
    let data = random_bytes(1 << 20, 5);
    let first = ingest(&store, &idx, &data, Level::Fast);
    let second = ingest(&store, &idx, &data, Level::Fast);
    assert!(first.stored_new > 0);
    assert_eq!(second.stored_new, 0);
    assert!(second.chunks.iter().all(|c| !c.is_new));
    assert_eq!(first.stored_size(), second.stored_size());
    let repeated: Vec<u8> = [data.clone(), data.clone()].concat();
    let third = ingest(&store, &Index::default(), &repeated, Level::None);
    let distinct: std::collections::HashSet<_> = third.chunks.iter().map(|c| c.hash).collect();
    assert!(
        distinct.len() < third.chunks.len(),
        "repeats inside one binary dedupe too"
    );
}

// @id TEST-INT-blob-022 @fr FR-26 @type INTEGRATION
#[test]
fn a_flipped_byte_in_a_pack_is_reported_as_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let data = random_bytes(200_000, 9);
    let ing = ingest(&store, &Index::default(), &data, Level::None);
    let c = &ing.chunks[0];
    let pack = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "pack"))
        .unwrap();
    let mut bytes = std::fs::read(&pack).unwrap();
    let pos = c.loc.offset as usize + 64;
    bytes[pos] ^= 0xff;
    std::fs::write(&pack, bytes).unwrap();
    assert!(
        matches!(store.read_chunk(&c.hash, &c.loc), Err(BlobError::Corrupt { hash }) if hash == c.hash)
    );
}

// @id TEST-INT-blob-090 @fr FR-23 @type INTEGRATION
#[test]
fn sizes_are_counted_in_u64_without_artificial_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), ChunkParams::default(), 4).unwrap();
    // 64 MiB of zeros via a lazy reader: exercises default 1/4/16 MiB chunking and u64 size counting.
    let mut src = std::io::repeat(0).take(64 << 20);
    let ing = store
        .ingest(&mut src, Level::Fast, None, &|_| None, &mut |_| {})
        .unwrap();
    assert_eq!(ing.size, 64 << 20);
    assert!(ing.chunks.iter().all(|c| c.loc.raw <= 16 << 20));
    let mut h = blake3::Hasher::new();
    h.update(&vec![0u8; 64 << 20]);
    assert_eq!(ing.hash, *h.finalize().as_bytes());
}

#[test]
fn progress_reports_monotonic_confirmed_bytes_up_to_size() {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::open(dir.path(), small(), 2).unwrap();
    let data = random_bytes(1 << 20, 13);
    let mut seen = Vec::new();
    let ing = store
        .ingest(&mut &data[..], Level::Fast, None, &|_| None, &mut |n| {
            seen.push(n)
        })
        .unwrap();
    assert!(!seen.is_empty());
    assert!(seen.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(*seen.last().unwrap(), ing.size);
}

fn pack_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "pack"))
        .map(|e| e.metadata().unwrap().len())
        .sum()
}

/// Chunk records held in memory: stands in for the store an edition provides.
#[derive(Debug, Default)]
struct MemStore(std::sync::Mutex<HashMap<[u8; 32], Vec<u8>>>);

impl store::ExternalStore for MemStore {
    fn kind(&self) -> Store {
        Store::Object
    }
    fn put(&self, hash: &[u8; 32], record: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(*hash, record.to_vec());
        Ok(())
    }
    fn get(&self, hash: &[u8; 32]) -> std::io::Result<Vec<u8>> {
        let found = self.0.lock().unwrap().get(hash).cloned();
        found.ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn delete(&self, hash: &[u8; 32]) -> std::io::Result<()> {
        self.0.lock().unwrap().remove(hash);
        Ok(())
    }
    fn list(&self) -> std::io::Result<Vec<[u8; 32]>> {
        Ok(self.0.lock().unwrap().keys().copied().collect())
    }
}

// @id TEST-UNIT-blob-110 @type UNIT
// Why: the extension point for external stores (ADR-0026): new chunks go there instead of the
// packs, read back intact, and a sweep removes only the dead ones.
#[test]
fn an_attached_external_store_receives_new_chunks_and_is_swept() {
    let dir = tempfile::tempdir().unwrap();
    let mem = Arc::new(MemStore::default());
    let store = BlobStore::open(dir.path(), small(), 2)
        .unwrap()
        .with_external(mem.clone());
    let data = random_bytes(300_000, 3);
    let keep = ingest(&store, &Index::default(), &data, Level::None);
    ingest(
        &store,
        &Index::default(),
        &random_bytes(100_000, 4),
        Level::None,
    );
    assert!(keep.chunks.iter().all(|c| c.loc.store == Store::Object));
    assert_eq!(pack_bytes(dir.path()), PACK_HEADER);
    assert_eq!(read_all(&store, &keep), data);
    let live: HashSet<[u8; 32]> = keep.chunks.iter().map(|c| c.hash).collect();
    assert!(store.sweep_external(&live).unwrap() > 0);
    assert_eq!(mem.0.lock().unwrap().len(), live.len());
}
