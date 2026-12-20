// SPDX-License-Identifier: AGPL-3.0-only
//! Storage layout marker, tolerance probe and offline layout conversion (ADR-0047, FR-127).

use super::DbError;
use super::segmented::{self, SegmentedBackend};
use redb::StorageBackend;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Storage layout of one database directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageLayout {
    /// A single `db.redb` file (the historical layout).
    File,
    /// `db.redb.d/` with a MANIFEST and fixed-size segments.
    Segmented {
        /// Segment size in MiB.
        segment_mib: u64,
    },
}

impl StorageLayout {
    /// Default segment size in MiB.
    pub const DEFAULT_SEGMENT_MIB: u64 = 64;

    /// Text stored in the `STORAGE` marker file.
    pub fn marker(&self) -> String {
        match self {
            StorageLayout::File => "file\n".into(),
            StorageLayout::Segmented { segment_mib } => format!("segmented {segment_mib}\n"),
        }
    }

    /// Parses the `STORAGE` marker text.
    pub fn parse_marker(text: &str) -> Result<Self, DbError> {
        let t = text.trim();
        if t == "file" {
            return Ok(StorageLayout::File);
        }
        if let Some(rest) = t.strip_prefix("segmented") {
            let mib = rest
                .trim()
                .parse::<u64>()
                .map_err(|_| layout_error(format!("bad STORAGE marker {t:?}")))?;
            if mib == 0 {
                return Err(layout_error("segment_mib must be above 0"));
            }
            return Ok(StorageLayout::Segmented { segment_mib: mib });
        }
        Err(layout_error(format!("bad STORAGE marker {t:?}")))
    }

    /// Name of the store path inside a data directory.
    pub fn store_path(&self, data_dir: &Path) -> PathBuf {
        match self {
            StorageLayout::File => data_dir.join("db.redb"),
            StorageLayout::Segmented { .. } => data_dir.join("db.redb.d"),
        }
    }

    /// Short name (`file` / `segmented`).
    pub fn name(&self) -> &'static str {
        match self {
            StorageLayout::File => "file",
            StorageLayout::Segmented { .. } => "segmented",
        }
    }
}

fn layout_error(detail: impl Into<String>) -> DbError {
    let detail = detail.into();
    let mut e = DbError::new("SRV-STORAGE-LAYOUT", &[("detail", detail.clone())]);
    e.detail = detail;
    e
}

/// Reads the layout of an existing directory, inferring it from files if the marker is absent.
pub fn layout_of_dir(data_dir: &Path) -> Result<Option<StorageLayout>, DbError> {
    let marker = data_dir.join("STORAGE");
    if let Ok(text) = std::fs::read_to_string(&marker) {
        return Ok(Some(StorageLayout::parse_marker(&text)?));
    }
    if data_dir.join("db.redb.d").is_dir() {
        let mib = segmented::manifest_segment_mib(&data_dir.join("db.redb.d"))?
            .unwrap_or(StorageLayout::DEFAULT_SEGMENT_MIB);
        return Ok(Some(StorageLayout::Segmented { segment_mib: mib }));
    }
    if data_dir.join("db.redb").is_file() {
        return Ok(Some(StorageLayout::File));
    }
    Ok(None)
}

/// Writes the `STORAGE` marker atomically.
pub fn write_marker(data_dir: &Path, layout: &StorageLayout) -> Result<(), DbError> {
    let tmp = data_dir.join("STORAGE.tmp");
    std::fs::write(&tmp, layout.marker()).map_err(super::kv::storage)?;
    std::fs::rename(&tmp, data_dir.join("STORAGE")).map_err(super::kv::storage)
}

/// Checks the configured layout against the existing store and writes the marker on first use.
/// A mismatch is `SRV-STORAGE-LAYOUT` (no implicit conversion; use [`convert_layout`]).
pub fn prepare_layout(data_dir: &Path, wanted: &StorageLayout) -> Result<StorageLayout, DbError> {
    match layout_of_dir(data_dir)? {
        Some(existing) => {
            if &existing != wanted {
                return Err(layout_error(format!(
                    "store uses {} but configuration asks {}",
                    describe(&existing),
                    describe(wanted)
                )));
            }
            if !data_dir.join("STORAGE").is_file() {
                write_marker(data_dir, &existing)?;
            }
            Ok(existing)
        }
        None => {
            if data_dir.join("db.redb.d").exists() || data_dir.join("db.redb").exists() {
                return Err(layout_error("unrecognized storage files without marker"));
            }
            write_marker(data_dir, wanted)?;
            Ok(wanted.clone())
        }
    }
}

fn describe(l: &StorageLayout) -> String {
    match l {
        StorageLayout::File => "file".into(),
        StorageLayout::Segmented { segment_mib } => format!("segmented ({segment_mib} MiB)"),
    }
}

/// How storage performs for commit fsync and random reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageTolerance {
    /// Fast local disk.
    Local,
    /// Noticeably slower; warned.
    Degraded,
    /// Network/FUSE-like latency; warned.
    Remote,
}

impl StorageTolerance {
    /// Lower-case name used in JSON and logs (`local`, `degraded`, `remote`).
    pub fn as_str(&self) -> &'static str {
        match self {
            StorageTolerance::Local => "local",
            StorageTolerance::Degraded => "degraded",
            StorageTolerance::Remote => "remote",
        }
    }
}

/// Result of the startup storage probe.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageProbe {
    /// Classification.
    pub tolerance: StorageTolerance,
    /// Write + fsync latency in milliseconds.
    pub write_fsync_ms: f64,
    /// Random read latency in milliseconds.
    pub read_ms: f64,
    /// Human-readable warning code when not local (`STORAGE-DEGRADED`/`STORAGE-REMOTE`).
    pub warning: Option<&'static str>,
}

/// Measures write+fsync and random read in `dir` and classifies tolerance (FR-127).
pub fn probe_storage(dir: &Path) -> StorageProbe {
    let probe_path = dir.join(format!(".storage-probe-{}", std::process::id()));
    let size = 256 * 1024usize;
    let buf = vec![0xA5u8; size];
    let write_started = Instant::now();
    let mut write_ok = false;
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe_path)
        && f.write_all(&buf).is_ok()
        && f.sync_data().is_ok()
    {
        write_ok = true;
    }
    let write_ms = if write_ok {
        write_started.elapsed().as_secs_f64() * 1000.0
    } else {
        0.0
    };
    let read_started = Instant::now();
    let mut read_ms = 0.0;
    if write_ok && let Ok(mut f) = File::open(&probe_path) {
        let mut small = [0u8; 4096];
        let off = (size / 3) as u64;
        if f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut small).is_ok() {
            read_ms = read_started.elapsed().as_secs_f64() * 1000.0;
        }
    }
    let _ = std::fs::remove_file(&probe_path);
    let (tolerance, warning) = classify_probe(write_ms, read_ms);
    StorageProbe {
        tolerance,
        write_fsync_ms: write_ms,
        read_ms,
        warning,
    }
}

/// Classifies measured write+fsync and random-read latency (FR-127).
pub fn classify_probe(write_ms: f64, read_ms: f64) -> (StorageTolerance, Option<&'static str>) {
    if write_ms >= 250.0 || read_ms >= 25.0 {
        (StorageTolerance::Remote, Some("storage.remote"))
    } else if write_ms >= 50.0 || read_ms >= 5.0 {
        (StorageTolerance::Degraded, Some("storage.degraded"))
    } else {
        (StorageTolerance::Local, None)
    }
}

/// Result of an offline layout conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertReport {
    /// Layout before conversion.
    pub from: StorageLayout,
    /// Layout after conversion.
    pub to: StorageLayout,
    /// Logical bytes copied/verified.
    pub bytes: u64,
    /// Record count verified on both sides.
    pub records: u64,
    /// Whether a partial staging copy was resumed.
    pub resumed: bool,
    /// False when the store was already in the target layout.
    pub converted: bool,
}

/// JSON form of the storage probe for HELLO, SERVER INFO and STATS.
pub fn probe_json(p: Option<&StorageProbe>) -> serde_json::Value {
    match p {
        Some(p) => serde_json::json!({
            "tolerance": p.tolerance.as_str(),
            "write_fsync_ms": p.write_fsync_ms,
            "read_ms": p.read_ms,
        }),
        None => serde_json::json!({"tolerance": "local"}),
    }
}

const PROGRESS_NAME: &str = ".storage-convert.json";
/// Sum of the bytes of the store files of one layout in `data_dir`.
pub fn store_bytes(data_dir: &Path, layout: &StorageLayout) -> u64 {
    match layout {
        StorageLayout::File => std::fs::metadata(data_dir.join("db.redb")).map_or(0, |m| m.len()),
        StorageLayout::Segmented { .. } => {
            let dir = data_dir.join("db.redb.d");
            let mut total =
                std::fs::metadata(dir.join(segmented::MANIFEST_NAME)).map_or(0, |m| m.len());
            if let Ok(it) = std::fs::read_dir(&dir) {
                for e in it.filter_map(Result::ok) {
                    if e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("seg-"))
                    {
                        total += e.metadata().map_or(0, |m| m.len());
                    }
                }
            }
            total
        }
    }
}

fn convert_err(detail: impl Into<String>) -> DbError {
    let detail = detail.into();
    let mut e = DbError::new("SRV-STORAGE-CONVERT", &[("detail", detail.clone())]);
    e.detail = detail;
    e
}

enum Source {
    File(File, u64),
    Seg(SegmentedBackend, u64),
}

impl Source {
    fn open(data_dir: &Path, layout: &StorageLayout) -> Result<Source, DbError> {
        match layout {
            StorageLayout::File => {
                let path = data_dir.join("db.redb");
                let f = File::open(&path).map_err(|e| convert_err(format!("source: {e}")))?;
                let len = f.metadata().map_err(|e| convert_err(e.to_string()))?.len();
                Ok(Source::File(f, len))
            }
            StorageLayout::Segmented { segment_mib } => {
                let dir = data_dir.join("db.redb.d");
                let backend = SegmentedBackend::open(&dir, *segment_mib)
                    .map_err(|e| convert_err(e.detail))?;
                let len = backend.len().map_err(|e| convert_err(format!("{e:?}")))?;
                Ok(Source::Seg(backend, len))
            }
        }
    }
    fn len(&self) -> u64 {
        match self {
            Source::File(_, l) | Source::Seg(_, l) => *l,
        }
    }
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), DbError> {
        match self {
            Source::File(f, _) => {
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| convert_err(e.to_string()))?;
                f.read_exact(out).map_err(|e| convert_err(e.to_string()))
            }
            Source::Seg(b, _) => b
                .read_at(offset, out)
                .map_err(|e| convert_err(format!("{e:?}"))),
        }
    }
    fn close(self) {
        if let Source::Seg(b, _) = self {
            let _ = b.close();
        }
    }
}

// Helper extension so conversion code can read the backend through the trait method.
trait BackendRead {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<(), redb::BackendError>;
}

impl BackendRead for SegmentedBackend {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<(), redb::BackendError> {
        use redb::StorageBackend;
        self.read(offset, out)
    }
}

enum Target {
    File(File),
    Seg(SegmentedBackend, u64),
}

impl Target {
    fn open(staging: &Path, layout: &StorageLayout) -> Result<(Target, u64), DbError> {
        match layout {
            StorageLayout::File => {
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(staging)
                    .map_err(|e| convert_err(e.to_string()))?;
                let len = f.metadata().map_err(|e| convert_err(e.to_string()))?.len();
                Ok((Target::File(f), len))
            }
            StorageLayout::Segmented { segment_mib } => {
                let backend = SegmentedBackend::open(staging, *segment_mib)
                    .map_err(|e| convert_err(e.detail))?;
                let len = backend.len().map_err(|e| convert_err(format!("{e:?}")))?;
                Ok((Target::Seg(backend, len), 0))
            }
        }
    }
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), DbError> {
        match self {
            Target::File(f) => {
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| convert_err(e.to_string()))?;
                f.read_exact(out).map_err(|e| convert_err(e.to_string()))
            }
            Target::Seg(b, _) => b
                .read_at(offset, out)
                .map_err(|e| convert_err(format!("{e:?}"))),
        }
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<(), DbError> {
        match self {
            Target::File(f) => {
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| convert_err(e.to_string()))?;
                f.write_all(data).map_err(|e| convert_err(e.to_string()))
            }
            Target::Seg(b, written) => {
                use redb::StorageBackend;
                let end = offset + data.len() as u64;
                if end > *written {
                    b.set_len(end).map_err(|e| convert_err(format!("{e:?}")))?;
                }
                b.write(offset, data)
                    .map_err(|e| convert_err(format!("{e:?}")))?;
                *written = (*written).max(end);
                Ok(())
            }
        }
    }
    fn sync(&mut self) -> Result<(), DbError> {
        match self {
            Target::File(f) => f.sync_data().map_err(|e| convert_err(e.to_string())),
            Target::Seg(b, _) => {
                use redb::StorageBackend;
                b.sync_data().map_err(|e| convert_err(format!("{e:?}")))
            }
        }
    }
    fn close(self) {
        if let Target::Seg(b, _) = self {
            let _ = b.close();
        }
    }
}

fn stream_hash_reader(
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), DbError>,
    len: u64,
) -> Result<blake3::Hash, DbError> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut off = 0u64;
    while off < len {
        let n = usize::try_from((len - off).min(buf.len() as u64)).unwrap_or(buf.len());
        read(off, &mut buf[..n])?;
        hasher.update(&buf[..n]);
        off += n as u64;
    }
    Ok(hasher.finalize())
}

fn count_records_ro(db: &impl redb::ReadableDatabase) -> Result<u64, DbError> {
    use redb::ReadableTableMetadata;
    let tx = db.begin_read().map_err(|e| convert_err(format!("{e}")))?;
    let table = tx
        .open_table(super::kv::RECORDS)
        .map_err(|e| convert_err(format!("{e}")))?;
    table.len().map_err(|e| convert_err(format!("{e}")))
}

/// A read-only open needs the allocator state saved by the last commit; a store whose last
/// commit did not save it (a repair, or any commit before quick-repair) is refused with
/// `RepairAborted` even after a clean shutdown. One empty quick-repair commit on a read-write
/// open (which repairs first if needed) records it; the store is stopped, so nothing else writes.
fn record_allocator_state(db: &redb::Database) -> Result<(), DbError> {
    let mut tx = db
        .begin_write()
        .map_err(|e| convert_err(format!("count: {e}")))?;
    tx.set_quick_repair(true);
    tx.commit().map_err(|e| convert_err(format!("count: {e}")))
}

fn count_records_file(path: &Path) -> Result<u64, DbError> {
    let open = || redb::ReadOnlyDatabase::open(path);
    let db = match open() {
        Err(redb::DatabaseError::RepairAborted) => {
            let rw = redb::Database::open(path).map_err(|e| convert_err(format!("count: {e}")))?;
            record_allocator_state(&rw)?;
            drop(rw);
            open()
        }
        other => other,
    }
    .map_err(|e| convert_err(format!("count: {e}")))?;
    count_records_ro(&db)
}

fn count_records_segmented(dir: &Path, segment_mib: u64) -> Result<u64, DbError> {
    let open = || -> Result<(SegmentedBackend, Result<redb::ReadOnlyDatabase, redb::DatabaseError>), DbError> {
        let backend = SegmentedBackend::open(dir, segment_mib).map_err(|e| convert_err(e.detail))?;
        let db = redb::Builder::new().open_read_only_with_backend(backend.clone());
        Ok((backend, db))
    };
    let (mut backend, mut db) = open()?;
    if matches!(db, Err(redb::DatabaseError::RepairAborted)) {
        let _ = backend.close();
        let b = SegmentedBackend::open(dir, segment_mib).map_err(|e| convert_err(e.detail))?;
        let rw = redb::Builder::new()
            .create_with_backend(b.clone())
            .map_err(|e| convert_err(format!("count: {e}")))?;
        record_allocator_state(&rw)?;
        drop(rw);
        let _ = b.close();
        (backend, db) = open()?;
    }
    let db = db.map_err(|e| convert_err(format!("count: {e}")))?;
    let n = count_records_ro(&db);
    drop(db);
    let _ = backend.close();
    n
}

fn count_records(data_dir: &Path, layout: &StorageLayout) -> Result<u64, DbError> {
    match layout {
        StorageLayout::File => count_records_file(&data_dir.join("db.redb")),
        StorageLayout::Segmented { segment_mib } => {
            count_records_segmented(&data_dir.join("db.redb.d"), *segment_mib)
        }
    }
}

/// Converts a stopped store between `file` and `segmented` layouts (FR-127).
///
/// Streams the logical bytes into a staging store next to the original, resuming from the
/// staged length when a previous attempt was interrupted. Verifies BLAKE3 and record count
/// before swapping. A failure leaves the original store untouched.
pub fn convert_layout(data_dir: &Path, to: &StorageLayout) -> Result<ConvertReport, DbError> {
    std::fs::create_dir_all(data_dir).map_err(super::kv::storage)?;
    let from = layout_of_dir(data_dir)?.ok_or_else(|| convert_err("no store in data directory"))?;
    if &from == to {
        let records = count_records(data_dir, &from)?;
        let len = match &from {
            StorageLayout::File => std::fs::metadata(data_dir.join("db.redb"))
                .map_err(|e| convert_err(e.to_string()))?
                .len(),
            StorageLayout::Segmented { segment_mib } => {
                let b = SegmentedBackend::open(&data_dir.join("db.redb.d"), *segment_mib)
                    .map_err(|e| convert_err(e.detail))?;
                use redb::StorageBackend;
                let l = b.len().map_err(|e| convert_err(format!("{e:?}")))?;
                let _ = b.close();
                l
            }
        };
        return Ok(ConvertReport {
            from,
            to: to.clone(),
            bytes: len,
            records,
            resumed: false,
            converted: false,
        });
    }
    let progress = data_dir.join(PROGRESS_NAME);
    let to_text = to.marker();
    if let Ok(prev) = std::fs::read_to_string(&progress)
        && prev != to_text
    {
        remove_staging(data_dir, to);
        let _ = std::fs::remove_file(&progress);
    }
    std::fs::write(&progress, &to_text).map_err(|e| convert_err(e.to_string()))?;
    let staging = match to {
        StorageLayout::File => data_dir.join("db.redb.convert"),
        StorageLayout::Segmented { .. } => data_dir.join("db.redb.d.convert"),
    };
    let records_src = count_records(data_dir, &from)?;
    let mut source = Source::open(data_dir, &from)?;
    let total = source.len();

    // Existing staged progress (a partial or complete copy).
    let staged_len = match to {
        StorageLayout::File => std::fs::metadata(&staging).map(|m| m.len()).unwrap_or(0),
        StorageLayout::Segmented { segment_mib } => {
            if staging.is_dir() {
                let b = SegmentedBackend::open(&staging, *segment_mib)
                    .map_err(|e| convert_err(e.detail))?;
                use redb::StorageBackend;
                let l = b.len().map_err(|e| convert_err(format!("{e:?}")))?;
                let _ = b.close();
                l
            } else {
                0
            }
        }
    };
    if staged_len > total {
        source.close();
        remove_staging(data_dir, to);
        return Err(convert_err("staged copy is larger than the source"));
    }
    let resumed = staged_len > 0;
    let (mut target, _) = Target::open(&staging, to)?;
    // If staging was reset internally by Target::open (e.g. file created), trust metadata.
    let mut offset = staged_len;
    {
        // Verify the resumed prefix is identical to the source.
        let prefix_hash = stream_hash_reader(|off, buf| target.read_at(off, buf), offset)?;
        let src_hash = stream_hash_reader(|off, buf| source.read_at(off, buf), offset)?;
        if prefix_hash != src_hash {
            target.close();
            source.close();
            remove_staging(data_dir, to);
            let _ = std::fs::remove_file(&progress);
            return Err(convert_err(
                "staged prefix does not match the source; restarted",
            ));
        }
    }
    let mut buf = vec![0u8; 1 << 20];
    while offset < total {
        let n = usize::try_from((total - offset).min(buf.len() as u64)).unwrap_or(buf.len());
        source.read_at(offset, &mut buf[..n])?;
        target.write_at(offset, &buf[..n])?;
        offset += n as u64;
    }
    target.sync()?;
    // Full hash verification on both sides.
    let src_final = stream_hash_reader(|off, b| source.read_at(off, b), total)?;
    let dst_final = stream_hash_reader(|off, b| target.read_at(off, b), total)?;
    if src_final != dst_final {
        target.close();
        source.close();
        return Err(convert_err("hash verification failed"));
    }
    target.close();
    source.close();
    // Record count verification on the staged store.
    let records_dst = match to {
        StorageLayout::File => count_records_file(&staging)?,
        StorageLayout::Segmented { segment_mib } => {
            count_records_segmented(&staging, *segment_mib)?
        }
    };
    if records_dst != records_src {
        return Err(convert_err(format!(
            "record count differs (source {records_src}, staged {records_dst})"
        )));
    }
    // Swap atomically: move old aside, move staging into place, update marker, delete old.
    let old_path = from.store_path(data_dir);
    let final_path = to.store_path(data_dir);
    let aside = data_dir.join(format!(
        "{}.old-{}",
        old_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("store"),
        std::process::id()
    ));
    std::fs::rename(&old_path, &aside).map_err(|e| convert_err(format!("swap: {e}")))?;
    if let Err(e) = std::fs::rename(&staging, &final_path) {
        let _ = std::fs::rename(&aside, &old_path);
        return Err(convert_err(format!("swap: {e}")));
    }
    if let Err(e) = write_marker(data_dir, to) {
        let _ = std::fs::rename(&final_path, &staging);
        let _ = std::fs::rename(&aside, &old_path);
        return Err(e);
    }
    let _ = std::fs::remove_file(&progress);
    if aside.is_dir() {
        let _ = std::fs::remove_dir_all(&aside);
    } else {
        let _ = std::fs::remove_file(&aside);
    }
    Ok(ConvertReport {
        from,
        to: to.clone(),
        bytes: total,
        records: records_src,
        resumed,
        converted: true,
    })
}

fn remove_staging(data_dir: &Path, to: &StorageLayout) {
    let staging = match to {
        StorageLayout::File => data_dir.join("db.redb.convert"),
        StorageLayout::Segmented { .. } => data_dir.join("db.redb.d.convert"),
    };
    if staging.is_dir() {
        let _ = std::fs::remove_dir_all(&staging);
    } else {
        let _ = std::fs::remove_file(&staging);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    // @id TEST-UNIT-storage-001 @fr FR-127 @type UNIT
    #[test]
    fn marker_round_trips_and_layout_mismatch_is_refused() {
        let dir = std::env::temp_dir().join(format!("4alldb-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let seg = StorageLayout::Segmented { segment_mib: 4 };
        assert_eq!(
            prepare_layout(&dir, &StorageLayout::File).unwrap(),
            StorageLayout::File
        );
        let err = prepare_layout(&dir, &seg).unwrap_err();
        assert_eq!(err.code, "SRV-STORAGE-LAYOUT");
        assert_eq!(StorageLayout::parse_marker(&seg.marker()).unwrap(), seg);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-storage-002 @fr FR-127 @type UNIT
    #[test]
    fn probe_reports_latencies_and_consistent_tolerance_for_the_actual_disk() {
        let dir = std::env::temp_dir().join(format!("4alldb-probe-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = probe_storage(&dir);
        assert_eq!(
            (p.tolerance, p.warning),
            classify_probe(p.write_fsync_ms, p.read_ms)
        );
        assert_eq!(p.warning.is_some(), p.tolerance != StorageTolerance::Local);
        assert!(p.write_fsync_ms >= 0.0 && p.read_ms >= 0.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-storage-003 @fr FR-127 @type UNIT
    #[test]
    fn probe_classification_has_exact_local_degraded_and_remote_boundaries() {
        assert_eq!(classify_probe(0.0, 0.0), (StorageTolerance::Local, None));
        assert_eq!(
            classify_probe(49.999, 4.999),
            (StorageTolerance::Local, None)
        );
        assert_eq!(
            classify_probe(50.0, 0.0),
            (StorageTolerance::Degraded, Some("storage.degraded"))
        );
        assert_eq!(
            classify_probe(0.0, 5.0),
            (StorageTolerance::Degraded, Some("storage.degraded"))
        );
        assert_eq!(
            classify_probe(249.999, 24.999),
            (StorageTolerance::Degraded, Some("storage.degraded"))
        );
        assert_eq!(
            classify_probe(250.0, 0.0),
            (StorageTolerance::Remote, Some("storage.remote"))
        );
        assert_eq!(
            classify_probe(0.0, 25.0),
            (StorageTolerance::Remote, Some("storage.remote"))
        );
    }

    // @id TEST-UNIT-storage-convert-noqr @fr FR-127 @type UNIT
    #[test]
    fn a_store_last_committed_without_quick_repair_converts_and_back() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = redb::Database::create(dir.path().join("db.redb")).unwrap();
            let tx = db.begin_write().unwrap(); // quick-repair off: no allocator state saved
            {
                let mut t = tx.open_table(super::super::kv::RECORDS).unwrap();
                for i in 0u8..7 {
                    t.insert([i].as_slice(), b"{}".as_slice()).unwrap();
                }
            }
            tx.commit().unwrap();
        }
        std::fs::write(dir.path().join("STORAGE"), "file\n").unwrap();
        let seg = StorageLayout::Segmented { segment_mib: 1 };
        let r = convert_layout(dir.path(), &seg).unwrap();
        assert_eq!(r.records, 7);
        let back = convert_layout(dir.path(), &StorageLayout::File).unwrap();
        assert_eq!(back.records, 7);
    }
}
