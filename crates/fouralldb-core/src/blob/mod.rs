// SPDX-License-Identifier: AGPL-3.0-only
//! Binary store: content-defined chunking, BLAKE3, deduplication, zstd and pack files (FR-23..FR-31).

mod external;
pub mod mime;
pub mod store;

pub use store::{BackendProvider, BinaryBackend, ExternalStore, Store, parse_hex};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};

const PACK_MAGIC: &[u8; 6] = b"4ALLPK";
const PACK_VERSION: u16 = 1;
const PACK_HEADER: u64 = 16;
const RECORD_HEADER: usize = 32 + 4 + 4 + 1;
const DEFAULT_PACK_LIMIT: u64 = 1 << 30;
const SYNC_EVERY: u64 = 64 << 20;

/// Chunk size parameters for FastCDC (FR-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkParams {
    /// Minimum chunk size in bytes.
    pub min: u32,
    /// Average chunk size in bytes.
    pub avg: u32,
    /// Maximum chunk size in bytes.
    pub max: u32,
}

impl Default for ChunkParams {
    fn default() -> Self {
        ChunkParams {
            min: 1 << 20,
            avg: 4 << 20,
            max: 16 << 20,
        }
    }
}

/// Compression level (FR-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// No compression.
    None,
    /// zstd level 3.
    Fast,
    /// zstd level 9 (default).
    Balanced,
    /// zstd level 19.
    High,
    /// zstd level 22 with long-distance matching.
    Ultra,
}

impl Level {
    /// Parses a level name, case-insensitive.
    pub fn parse(s: &str) -> Option<Level> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" => Level::None,
            "fast" => Level::Fast,
            "balanced" => Level::Balanced,
            "high" => Level::High,
            "ultra" => Level::Ultra,
            _ => return None,
        })
    }

    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Fast => "fast",
            Level::Balanced => "balanced",
            Level::High => "high",
            Level::Ultra => "ultra",
        }
    }

    fn zstd_level(self) -> Option<i32> {
        match self {
            Level::None => None,
            Level::Fast => Some(3),
            Level::Balanced => Some(9),
            Level::High => Some(19),
            Level::Ultra => Some(22),
        }
    }
}

/// Location of a stored chunk inside the pack files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkLoc {
    /// Pack file number.
    pub pack: u32,
    /// Byte offset of the chunk record in the pack.
    pub offset: u64,
    /// Uncompressed size.
    pub raw: u32,
    /// Stored size.
    pub stored: u32,
    /// Whether the stored bytes are zstd-compressed.
    pub compressed: bool,
    /// Backend holding the bytes (`pack`/`offset` only mean something for [`Store::Packs`]).
    pub store: Store,
}

/// One chunk of an ingested binary, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkEntry {
    /// BLAKE3 hash of the raw chunk.
    pub hash: [u8; 32],
    /// Where the chunk is stored.
    pub loc: ChunkLoc,
    /// True when this ingest wrote the chunk (not found by `lookup`, first occurrence).
    pub is_new: bool,
}

/// Result of an ingest.
#[derive(Debug, Clone)]
pub struct Ingested {
    /// BLAKE3 hash of the whole binary.
    pub hash: [u8; 32],
    /// Size in bytes.
    pub size: u64,
    /// Detected media type.
    pub media_type: String,
    /// Chunks in file order (may repeat).
    pub chunks: Vec<ChunkEntry>,
    /// Bytes written to pack files by this ingest.
    pub stored_new: u64,
}

impl Ingested {
    /// Total stored size of the distinct chunks of this binary.
    pub fn stored_size(&self) -> u64 {
        let mut seen = HashSet::new();
        self.chunks
            .iter()
            .filter(|c| seen.insert(c.hash))
            .map(|c| c.loc.stored as u64)
            .sum()
    }
}

/// Binary store errors.
#[derive(Debug)]
pub enum BlobError {
    /// Underlying I/O error.
    Io(std::io::Error),
    /// A chunk's bytes do not match its hash (`BIN-CORRUPT`).
    Corrupt {
        /// Expected hash.
        hash: [u8; 32],
    },
    /// Invalid byte range (`BIN-RANGE`).
    Range {
        /// Actual binary size.
        size: u64,
    },
}

impl From<std::io::Error> for BlobError {
    fn from(e: std::io::Error) -> Self {
        BlobError::Io(e)
    }
}

impl std::fmt::Display for BlobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlobError::Io(e) => write!(f, "i/o error: {e}"),
            BlobError::Corrupt { hash } => write!(f, "corrupt chunk {}", hex(hash)),
            BlobError::Range { size } => write!(f, "invalid range for binary of {size} bytes"),
        }
    }
}

impl std::error::Error for BlobError {}

/// Lowercase hex of a hash.
pub fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// Statistics of a range read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadStats {
    /// Chunks read from disk.
    pub chunks_read: usize,
    /// Bytes written to the output.
    pub bytes: u64,
}

/// Callback receiving the new location of a chunk moved by compaction.
pub type Relocate<'a> = dyn FnMut(&[u8; 32], &ChunkLoc) -> Result<(), String> + 'a;

/// Chunk store backed by append-only pack files.
#[derive(Debug)]
pub struct BlobStore {
    dir: PathBuf,
    params: ChunkParams,
    workers: usize,
    pack_limit: u64,
    writer: Mutex<PackWriter>,
    external: Option<Arc<dyn ExternalStore>>,
}

#[derive(Debug)]
struct PackWriter {
    number: u32,
    file: File,
    len: u64,
}

impl PackWriter {
    fn open(dir: &Path, number: u32) -> std::io::Result<PackWriter> {
        let path = pack_path(dir, number);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        let mut len = file.metadata()?.len();
        if len == 0 {
            let mut header = Vec::with_capacity(PACK_HEADER as usize);
            header.extend_from_slice(PACK_MAGIC);
            header.extend_from_slice(&PACK_VERSION.to_le_bytes());
            header.extend_from_slice(&[0u8; 8]);
            file.write_all(&header)?;
            file.sync_all()?;
            File::open(dir)?.sync_all()?;
            len = PACK_HEADER;
        }
        Ok(PackWriter { number, file, len })
    }

    fn append(
        &mut self,
        hash: &[u8; 32],
        raw: u32,
        bytes: &[u8],
        compressed: bool,
    ) -> std::io::Result<ChunkLoc> {
        let offset = self.len;
        self.file
            .write_all(&record_head(hash, raw, bytes.len(), u8::from(compressed)))?;
        self.file.write_all(bytes)?;
        self.len += (RECORD_HEADER + bytes.len()) as u64;
        Ok(ChunkLoc {
            pack: self.number,
            offset,
            raw,
            stored: bytes.len() as u32,
            compressed,
            store: Store::Packs,
        })
    }
}

/// Header of a chunk record (pack entry or external object): hash, raw size, stored size, flags.
fn record_head(hash: &[u8; 32], raw: u32, stored: usize, flags: u8) -> [u8; RECORD_HEADER] {
    let mut head = [0u8; RECORD_HEADER];
    head[..32].copy_from_slice(hash);
    head[32..36].copy_from_slice(&raw.to_le_bytes());
    head[36..40].copy_from_slice(&(stored as u32).to_le_bytes());
    head[40] = flags;
    head
}

fn pack_path(dir: &Path, number: u32) -> PathBuf {
    dir.join(format!("{number:06}.pack"))
}

struct Work {
    seq: usize,
    data: Arc<Vec<u8>>,
}

enum Outcome {
    /// New chunk, compressed by a worker, waiting to be appended.
    Pending {
        raw: u32,
        bytes: Vec<u8>,
        compressed: bool,
    },
    /// New chunk appended by this ingest.
    New(ChunkLoc),
    /// Already stored before this ingest.
    Known(ChunkLoc),
    /// Repeats a chunk claimed elsewhere in this ingest.
    Dup,
}

struct Done {
    seq: usize,
    hash: [u8; 32],
    outcome: Outcome,
}

fn process(
    level: Level,
    w: Work,
    lookup: &(dyn Fn(&[u8; 32]) -> Option<ChunkLoc> + Sync),
    claimed: &Mutex<HashSet<[u8; 32]>>,
) -> std::io::Result<Done> {
    let hash = *blake3::hash(&w.data).as_bytes();
    if let Some(loc) = lookup(&hash) {
        return Ok(Done {
            seq: w.seq,
            hash,
            outcome: Outcome::Known(loc),
        });
    }
    let first = claimed.lock().map_err(|_| poisoned())?.insert(hash);
    if !first {
        return Ok(Done {
            seq: w.seq,
            hash,
            outcome: Outcome::Dup,
        });
    }
    let raw = w.data.len() as u32;
    let outcome = match compress(level, &w.data)? {
        Some(bytes) => Outcome::Pending {
            raw,
            bytes,
            compressed: true,
        },
        None => {
            let bytes = Arc::try_unwrap(w.data).unwrap_or_else(|a| a.as_ref().clone());
            Outcome::Pending {
                raw,
                bytes,
                compressed: false,
            }
        }
    };
    Ok(Done {
        seq: w.seq,
        hash,
        outcome,
    })
}

fn compress(level: Level, data: &[u8]) -> std::io::Result<Option<Vec<u8>>> {
    let Some(lvl) = level.zstd_level() else {
        return Ok(None);
    };
    let mut c = zstd::bulk::Compressor::new(lvl)?;
    if level == Level::Ultra {
        c.set_parameter(zstd::zstd_safe::CParameter::EnableLongDistanceMatching(
            true,
        ))?;
        // Window limited to the maximum chunk size: bounded memory (FR-24), no loss within a chunk.
        c.set_parameter(zstd::zstd_safe::CParameter::WindowLog(24))?;
    }
    let out = c.compress(data)?;
    // FR-29: keep raw bytes unless compression saves at least 3 %.
    Ok(if (out.len() as u64) * 100 <= (data.len() as u64) * 97 {
        Some(out)
    } else {
        None
    })
}

impl BlobStore {
    /// Opens (or creates) the pack directory.
    pub fn open(dir: &Path, params: ChunkParams, workers: usize) -> Result<BlobStore, BlobError> {
        std::fs::create_dir_all(dir)?;
        let last = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                e.file_name()
                    .to_str()?
                    .strip_suffix(".pack")?
                    .parse::<u32>()
                    .ok()
            })
            .max()
            .unwrap_or(1);
        let writer = PackWriter::open(dir, last)?;
        Ok(BlobStore {
            dir: dir.to_owned(),
            params,
            workers: workers.max(1),
            pack_limit: DEFAULT_PACK_LIMIT,
            writer: Mutex::new(writer),
            external: None,
        })
    }

    /// Pack directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Sets the pack rollover size (tests and compaction).
    pub fn set_pack_limit(&mut self, bytes: u64) {
        self.pack_limit = bytes.max(PACK_HEADER + 1);
    }

    /// Flushes all pack files to disk.
    pub fn sync(&self) -> Result<(), BlobError> {
        let w = self.writer.lock().map_err(|_| poisoned())?;
        w.file.sync_all()?;
        Ok(())
    }

    fn append(
        &self,
        hash: &[u8; 32],
        raw: u32,
        bytes: &[u8],
        compressed: bool,
    ) -> std::io::Result<ChunkLoc> {
        if let Some(ext) = &self.external {
            let mut record = record_head(hash, raw, bytes.len(), u8::from(compressed)).to_vec();
            record.extend_from_slice(bytes);
            ext.put(hash, &record)?;
            return Ok(ChunkLoc {
                pack: 0,
                offset: 0,
                raw,
                stored: bytes.len() as u32,
                compressed,
                store: ext.kind(),
            });
        }
        let mut w = self.writer.lock().map_err(|_| poisoned())?;
        if w.len >= self.pack_limit {
            w.file.sync_all()?;
            let next = PackWriter::open(&self.dir, w.number + 1)?;
            *w = next;
        }
        w.append(hash, raw, bytes, compressed)
    }

    /// Streams `src` into the store. `lookup` returns the location of an already stored chunk
    /// (deduplication, FR-27); `progress` receives the number of bytes durably confirmed.
    pub fn ingest(
        &self,
        src: &mut dyn Read,
        level: Level,
        file_name: Option<&str>,
        lookup: &(dyn Fn(&[u8; 32]) -> Option<ChunkLoc> + Sync),
        progress: &mut dyn FnMut(u64),
    ) -> Result<Ingested, BlobError> {
        let params = self.params;
        let workers = self.workers;
        let mut size = 0u64;
        let mut prefix = Vec::new();
        let mut ends: Vec<u64> = Vec::new();
        let claimed: Mutex<HashSet<[u8; 32]>> = Mutex::new(HashSet::new());
        let (work_tx, work_rx) = sync_channel::<Work>(1);
        let (done_tx, done_rx) = sync_channel::<std::io::Result<Done>>(workers);
        let (hash_tx, hash_rx) = sync_channel::<Arc<Vec<u8>>>(2);
        let work_rx = Mutex::new(work_rx);
        let (work_rx, claimed) = (&work_rx, &claimed);

        let (results, file_hash) =
            std::thread::scope(|scope| -> Result<(Vec<Done>, [u8; 32]), BlobError> {
                let hasher = scope.spawn(move || {
                    let mut h = blake3::Hasher::new();
                    for data in hash_rx {
                        h.update(&data);
                    }
                    *h.finalize().as_bytes()
                });
                for _ in 0..workers {
                    let done_tx = done_tx.clone();
                    scope.spawn(move || {
                        loop {
                            let next = match work_rx.lock() {
                                Ok(rx) => rx.recv(),
                                Err(_) => return,
                            };
                            let Ok(w) = next else { return };
                            let res = process(level, w, lookup, claimed);
                            if done_tx.send(res).is_err() {
                                return;
                            }
                        }
                    });
                }
                drop(done_tx);
                let writer = scope.spawn(move || self.write_in_order(done_rx));

                let cdc = fastcdc::v2020::StreamCDC::new(
                    src,
                    params.min as usize,
                    params.avg as usize,
                    params.max as usize,
                );
                let mut read_error = None;
                for (seq, item) in cdc.enumerate() {
                    let chunk = match item {
                        Ok(c) => c,
                        Err(fastcdc::v2020::Error::IoError(e)) => {
                            read_error = Some(e);
                            break;
                        }
                        Err(e) => {
                            read_error = Some(std::io::Error::other(e.to_string()));
                            break;
                        }
                    };
                    if prefix.len() < 4096 {
                        let take = (4096 - prefix.len()).min(chunk.data.len());
                        prefix.extend_from_slice(&chunk.data[..take]);
                    }
                    size += chunk.data.len() as u64;
                    ends.push(size);
                    let data = Arc::new(chunk.data);
                    if hash_tx.send(Arc::clone(&data)).is_err()
                        || work_tx.send(Work { seq, data }).is_err()
                    {
                        break;
                    }
                }
                drop(work_tx);
                drop(hash_tx);
                let written = writer.join().map_err(|_| poisoned())?;
                let file_hash = hasher.join().map_err(|_| poisoned())?;
                if let Some(e) = read_error {
                    return Err(e.into());
                }
                Ok((written?, file_hash))
            })?;
        self.sync()?;

        let mut locs: HashMap<[u8; 32], ChunkLoc> = HashMap::new();
        let mut stored_new = 0u64;
        for d in &results {
            if let Outcome::New(loc) | Outcome::Known(loc) = d.outcome {
                if matches!(d.outcome, Outcome::New(_)) {
                    stored_new += loc.stored as u64;
                }
                locs.insert(d.hash, loc);
            }
        }
        let new_hashes: HashSet<[u8; 32]> = results
            .iter()
            .filter(|d| matches!(d.outcome, Outcome::New(_)))
            .map(|d| d.hash)
            .collect();
        let mut emitted: HashSet<[u8; 32]> = HashSet::new();
        let mut chunks = Vec::with_capacity(results.len());
        for (d, end) in results.iter().zip(&ends) {
            let loc = *locs.get(&d.hash).ok_or_else(poisoned)?;
            let is_new = new_hashes.contains(&d.hash) && emitted.insert(d.hash);
            chunks.push(ChunkEntry {
                hash: d.hash,
                loc,
                is_new,
            });
            progress(*end);
        }
        if chunks.is_empty() {
            progress(0);
        }
        Ok(Ingested {
            hash: file_hash,
            size,
            media_type: mime::detect(&prefix, file_name),
            chunks,
            stored_new,
        })
    }

    /// Appends new chunks in sequence order; syncs every `SYNC_EVERY` bytes.
    fn write_in_order(&self, rx: Receiver<std::io::Result<Done>>) -> std::io::Result<Vec<Done>> {
        let mut pending: BTreeMap<usize, Done> = BTreeMap::new();
        let mut next = 0usize;
        let mut out = Vec::new();
        let mut since_sync = 0u64;
        let mut first_error = None;
        for item in rx {
            match item {
                Ok(d) => {
                    pending.insert(d.seq, d);
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                    continue;
                }
            }
            while let Some(mut d) = pending.remove(&next) {
                if let Outcome::Pending {
                    raw,
                    bytes,
                    compressed,
                } = &d.outcome
                {
                    let loc = self.append(&d.hash, *raw, bytes, *compressed)?;
                    since_sync += loc.stored as u64;
                    if since_sync >= SYNC_EVERY {
                        self.sync()
                            .map_err(|e| std::io::Error::other(e.to_string()))?;
                        since_sync = 0;
                    }
                    d.outcome = Outcome::New(loc);
                }
                out.push(d);
                next += 1;
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// Pack files and their current sizes (consistent prefix for BACKUP).
    pub fn snapshot_sizes(&self) -> Result<Vec<(String, u64)>, BlobError> {
        let _w = self.writer.lock().map_err(|_| poisoned())?;
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".pack") {
                out.push((name, e.metadata()?.len()));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Copies the `live` chunks of every pack into new packs, reporting each new location through
    /// `relocate`; returns the old pack numbers to delete with [`BlobStore::finish_compact`] once the
    /// caller has committed the new locations.
    pub fn compact(
        &self,
        live: &HashSet<[u8; 32]>,
        relocate: &mut Relocate<'_>,
    ) -> Result<Vec<u32>, BlobError> {
        let mut w = self.writer.lock().map_err(|_| poisoned())?;
        w.file.sync_all()?;
        let mut old: Vec<u32> = std::fs::read_dir(&self.dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                e.file_name()
                    .to_str()?
                    .strip_suffix(".pack")?
                    .parse::<u32>()
                    .ok()
            })
            .collect();
        old.sort_unstable();
        let next = old.last().copied().unwrap_or(0) + 1;
        *w = PackWriter::open(&self.dir, next)?;
        let mut copied: HashSet<[u8; 32]> = HashSet::new();
        for &n in &old {
            let mut f = File::open(pack_path(&self.dir, n))?;
            let len = f.metadata()?.len();
            let mut pos = PACK_HEADER;
            f.seek(SeekFrom::Start(pos))?;
            while pos + RECORD_HEADER as u64 <= len {
                let mut head = [0u8; RECORD_HEADER];
                f.read_exact(&mut head)?;
                let stored = u32::from_le_bytes([head[36], head[37], head[38], head[39]]);
                let raw = u32::from_le_bytes([head[32], head[33], head[34], head[35]]);
                let mut bytes = vec![0u8; stored as usize];
                f.read_exact(&mut bytes)?;
                pos += (RECORD_HEADER + stored as usize) as u64;
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&head[..32]);
                if live.contains(&hash) && copied.insert(hash) {
                    if w.len >= self.pack_limit {
                        w.file.sync_all()?;
                        let n2 = w.number + 1;
                        *w = PackWriter::open(&self.dir, n2)?;
                    }
                    let loc = w.append(&hash, raw, &bytes, head[40] == 1)?;
                    relocate(&hash, &loc).map_err(std::io::Error::other)?;
                }
            }
        }
        w.file.sync_all()?;
        File::open(&self.dir)?.sync_all()?;
        Ok(old)
    }

    /// Deletes packs replaced by [`BlobStore::compact`].
    pub fn finish_compact(&self, old: &[u32]) -> Result<(), BlobError> {
        for n in old {
            std::fs::remove_file(pack_path(&self.dir, *n))?;
        }
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    /// Reads and verifies one chunk (FR-26).
    pub fn read_chunk(&self, hash: &[u8; 32], loc: &ChunkLoc) -> Result<Vec<u8>, BlobError> {
        let (head, bytes) = match loc.store {
            Store::Packs => {
                let mut f = File::open(pack_path(&self.dir, loc.pack))?;
                f.seek(SeekFrom::Start(loc.offset))?;
                let mut head = [0u8; RECORD_HEADER];
                f.read_exact(&mut head)?;
                let stored = u32::from_le_bytes([head[36], head[37], head[38], head[39]]);
                if head[..32] != hash[..] || stored != loc.stored {
                    return Err(BlobError::Corrupt { hash: *hash });
                }
                let mut bytes = vec![0u8; stored as usize];
                f.read_exact(&mut bytes)?;
                (head, bytes)
            }
            kind => {
                let mut rec = self.external_for(kind)?.get(hash)?;
                if rec.len() < RECORD_HEADER {
                    return Err(BlobError::Corrupt { hash: *hash });
                }
                let bytes = rec.split_off(RECORD_HEADER);
                let mut head = [0u8; RECORD_HEADER];
                head.copy_from_slice(&rec);
                (head, bytes)
            }
        };
        let stored = u32::from_le_bytes([head[36], head[37], head[38], head[39]]);
        if head[..32] != hash[..] || stored != loc.stored || bytes.len() != stored as usize {
            return Err(BlobError::Corrupt { hash: *hash });
        }
        let raw = if head[40] == 1 {
            zstd::bulk::decompress(&bytes, loc.raw as usize)
                .map_err(|_| BlobError::Corrupt { hash: *hash })?
        } else {
            bytes
        };
        if raw.len() != loc.raw as usize || blake3::hash(&raw).as_bytes() != hash {
            return Err(BlobError::Corrupt { hash: *hash });
        }
        Ok(raw)
    }

    /// Writes bytes `[start, end)` of a binary made of `chunks` to `out`, reading only the chunks
    /// that cover the range (FR-31), verified and decompressed in parallel (FR-30).
    pub fn read_range(
        &self,
        chunks: &[([u8; 32], ChunkLoc)],
        start: u64,
        end: u64,
        out: &mut dyn Write,
    ) -> Result<ReadStats, BlobError> {
        let size: u64 = chunks.iter().map(|(_, l)| l.raw as u64).sum();
        if start > end || (start >= size && !(start == 0 && end == 0)) {
            return Err(BlobError::Range { size });
        }
        let end = end.min(size);
        let mut wanted = Vec::new();
        let mut pos = 0u64;
        for (h, l) in chunks {
            let next = pos + l.raw as u64;
            if pos < end && next > start {
                wanted.push((pos, *h, *l));
            }
            pos = next;
        }
        let mut stats = ReadStats {
            chunks_read: 0,
            bytes: 0,
        };
        for batch in wanted.chunks(self.workers) {
            let results: Vec<Result<Vec<u8>, BlobError>> = std::thread::scope(|s| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|(_, h, l)| s.spawn(move || self.read_chunk(h, l)))
                    .collect();
                handles
                    .into_iter()
                    .map(|j| j.join().unwrap_or_else(|_| Err(poisoned().into())))
                    .collect()
            });
            for ((chunk_start, _, _), data) in batch.iter().zip(results) {
                let data = data?;
                stats.chunks_read += 1;
                let from = start.saturating_sub(*chunk_start) as usize;
                let to = ((end - chunk_start) as usize).min(data.len());
                out.write_all(&data[from..to])?;
                stats.bytes += (to - from) as u64;
            }
        }
        Ok(stats)
    }
}

fn poisoned() -> std::io::Error {
    std::io::Error::other("internal worker failure")
}

#[cfg(test)]
mod tests;
