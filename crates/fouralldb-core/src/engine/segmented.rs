// SPDX-License-Identifier: AGPL-3.0-only
//! Segmented redb storage backend (ADR-0047, FR-126).
//!
//! A database lives in a directory (`db.redb.d/`) with a versioned `MANIFEST` (length,
//! segment size and its own BLAKE3) and fixed-size segment files `seg-NNNNNN`. `read` and
//! `write` cross segment boundaries; `set_len` grows or shrinks segments; `sync_data`
//! fsyncs dirty segments before atomically replacing the MANIFEST. An exclusive `LOCK`
//! plus a renewed lease (host, pid, boot id) refuses a second writer with
//! `SRV-STORAGE-LOCKED`; a corrupt MANIFEST fails with `SRV-STORAGE-MANIFEST`.

use super::DbError;
use redb::{BackendError, StorageBackend};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Name of the manifest file inside the segmented directory.
pub const MANIFEST_NAME: &str = "MANIFEST";
/// Name of the lock file inside the segmented directory.
pub const LOCK_NAME: &str = "LOCK";
/// Name of the lease file inside the segmented directory.
pub const LEASE_NAME: &str = "LOCK.lease";
const MAGIC: &str = "4alldb-segments 1";
const SEGMENT_PREFIX: &str = "seg-";
const LEASE_TTL_MS: u64 = 10_000;
const LEASE_RENEW_MS: u64 = 2_000;

fn manifest_error(detail: impl Into<String>) -> DbError {
    let detail = detail.into();
    let mut e = DbError::new("SRV-STORAGE-MANIFEST", &[("detail", detail.clone())]);
    e.detail = detail;
    e
}

fn locked_error(dir: &Path) -> DbError {
    DbError::new("SRV-STORAGE-LOCKED", &[("dir", dir.display().to_string())])
}

fn err_io(e: std::io::Error) -> BackendError {
    BackendError::Io(e)
}

fn err_other(msg: String) -> BackendError {
    BackendError::Io(std::io::Error::other(msg))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown".into())
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    Path::new(&format!("/proc/{pid}")).exists() || (cfg!(not(target_os = "linux")) && true)
}

/// Parsed manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Segment size in MiB.
    pub segment_mib: u64,
    /// Logical length in bytes.
    pub len: u64,
}

/// Serializes a manifest with its own BLAKE3.
pub fn manifest_text(segment_mib: u64, len: u64) -> String {
    let body = format!("{MAGIC}\nsegment_mib {segment_mib}\nlen {len}\n");
    let hash = blake3::hash(body.as_bytes()).to_hex();
    format!("{body}checksum {hash}\n")
}

/// Parses and verifies a manifest; any mismatch or truncation is an error.
pub fn parse_manifest(text: &str) -> Result<Manifest, DbError> {
    let Some(pos) = text.find("checksum ") else {
        return Err(manifest_error("missing checksum"));
    };
    let body = &text[..pos];
    let rest = &text[pos + "checksum ".len()..];
    let given = rest.lines().next().unwrap_or_default().trim();
    let expected = blake3::hash(body.as_bytes()).to_hex().to_string();
    if given != expected {
        return Err(manifest_error("checksum mismatch"));
    }
    let mut lines = body.lines();
    if lines.next() != Some(MAGIC) {
        return Err(manifest_error("unsupported manifest version"));
    }
    let mib = lines
        .next()
        .and_then(|l| l.strip_prefix("segment_mib "))
        .and_then(|n| n.trim().parse::<u64>().ok())
        .ok_or_else(|| manifest_error("bad segment_mib"))?;
    let len = lines
        .next()
        .and_then(|l| l.strip_prefix("len "))
        .and_then(|n| n.trim().parse::<u64>().ok())
        .ok_or_else(|| manifest_error("bad len"))?;
    if mib == 0 {
        return Err(manifest_error("segment_mib must be above 0"));
    }
    Ok(Manifest {
        segment_mib: mib,
        len,
    })
}

/// Reads just the segment size of an existing segmented store, if its MANIFEST exists.
pub fn manifest_segment_mib(dir: &Path) -> Result<Option<u64>, DbError> {
    let path = dir.join(MANIFEST_NAME);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(parse_manifest(&text)?.segment_mib)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(manifest_error(e.to_string())),
    }
}

struct State {
    len: u64,
    files: HashMap<u64, File>,
    dirty: HashSet<u64>,
}

struct Inner {
    dir: PathBuf,
    seg_size: u64,
    segment_mib: u64,
    state: Mutex<State>,
    lock_file: Mutex<Option<File>>,
    lease_path: PathBuf,
    lease_token: String,
    stop: Arc<AtomicBool>,
}

impl std::fmt::Debug for SegmentedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SegmentedBackend")
            .field("dir", &self.inner.dir)
            .field("segment_mib", &self.inner.segment_mib)
            .finish()
    }
}

/// redb storage backend split into fixed-size segment files (ADR-0047).
#[derive(Clone)]
pub struct SegmentedBackend {
    inner: Arc<Inner>,
    renew: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl SegmentedBackend {
    /// Opens or creates a segmented store in `dir`. Refuses a second writer.
    pub fn open(dir: &Path, segment_mib: u64) -> Result<Self, DbError> {
        if segment_mib == 0 {
            return Err(DbError::new(
                "SRV-STORAGE-LAYOUT",
                &[("detail", "segment_mib must be above 0".into())],
            ));
        }
        std::fs::create_dir_all(dir).map_err(super::kv::storage)?;
        let lock_path = dir.join(LOCK_NAME);
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(super::kv::storage)?;
        let flock_ok = match lock_file.try_lock() {
            Ok(()) => true,
            Err(std::fs::TryLockError::WouldBlock) => return Err(locked_error(dir)),
            Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                false
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(super::kv::storage(e));
            }
        };
        let host = host_name();
        let boot = boot_id();
        let pid = std::process::id();
        let token = format!("{pid}-{}", now_ms());
        let lease_path = dir.join(LEASE_NAME);
        check_lease(&lease_path, &host, &boot, pid)?;
        write_lease(&lease_path, &host, &boot, pid, &token)?;
        let manifest_path = dir.join(MANIFEST_NAME);
        let manifest = match std::fs::read_to_string(&manifest_path) {
            Ok(text) => Some(parse_manifest(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(manifest_error(e.to_string())),
        };
        if let Some(m) = &manifest {
            if m.segment_mib != segment_mib {
                return Err(DbError::new(
                    "SRV-STORAGE-LAYOUT",
                    &[(
                        "detail",
                        format!(
                            "manifest segment_mib {} differs from configured {}",
                            m.segment_mib, segment_mib
                        ),
                    )],
                ));
            }
        } else if dir_has_segments(dir) {
            return Err(manifest_error(
                "MANIFEST missing with segment files present",
            ));
        }
        let len = manifest.as_ref().map_or(0, |m| m.len);
        if manifest.is_none() {
            write_manifest(dir, segment_mib, 0).map_err(|e| super::kv::storage(e.to_string()))?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(Inner {
            dir: dir.to_owned(),
            seg_size: segment_mib.checked_mul(1 << 20).ok_or_else(|| {
                DbError::new(
                    "SRV-STORAGE-LAYOUT",
                    &[("detail", "segment_mib overflows".into())],
                )
            })?,
            segment_mib,
            state: Mutex::new(State {
                len,
                files: HashMap::new(),
                dirty: HashSet::new(),
            }),
            lock_file: Mutex::new(Some(lock_file)),
            lease_path: lease_path.clone(),
            lease_token: token,
            stop: Arc::clone(&stop),
        });
        let renew = spawn_renewal(
            lease_path,
            host,
            boot,
            pid,
            inner.lease_token.clone(),
            Arc::clone(&stop),
        );
        let _ = flock_ok;
        Ok(Self {
            inner,
            renew: Arc::new(Mutex::new(Some(renew))),
        })
    }

    fn stop_renewal(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let handle = self.renew.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

fn dir_has_segments(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|it| {
        it.filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(SEGMENT_PREFIX))
        })
    })
}

fn write_manifest(dir: &Path, segment_mib: u64, len: u64) -> std::io::Result<()> {
    let text = manifest_text(segment_mib, len);
    let tmp = dir.join(format!("{MANIFEST_NAME}.tmp"));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join(MANIFEST_NAME))?;
    sync_dir(dir);
    Ok(())
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(f) = File::open(dir) {
            let _ = f.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

fn lease_text(host: &str, boot: &str, pid: u32, token: &str, expires: u64) -> String {
    format!("host={host}\nboot={boot}\npid={pid}\ntoken={token}\nexpires={expires}\n")
}

fn parse_lease(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn write_lease(path: &Path, host: &str, boot: &str, pid: u32, token: &str) -> Result<(), DbError> {
    let text = lease_text(host, boot, pid, token, now_ms() + LEASE_TTL_MS);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).map_err(super::kv::storage)?;
    std::fs::rename(&tmp, path).map_err(super::kv::storage)
}

fn check_lease(path: &Path, host: &str, boot: &str, pid: u32) -> Result<(), DbError> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let map = parse_lease(&text);
    let expires = map
        .get("expires")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if expires <= now_ms() {
        return Ok(());
    }
    let l_host = map.get("host").map(String::as_str).unwrap_or("");
    let l_boot = map.get("boot").map(String::as_str).unwrap_or("");
    let l_pid = map
        .get("pid")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    // A lease on the same host and boot whose process is gone is stale (crash recovery).
    if l_host == host && l_boot == boot && !pid_alive(l_pid) {
        return Ok(());
    }
    // A live lease held by ourselves is impossible after acquiring flock, except in-process
    // duplicate opens where flock already refused.
    let _ = (pid, l_pid);
    Err(locked_error(
        path.parent().unwrap_or_else(|| Path::new(".")),
    ))
}

fn spawn_renewal(
    path: PathBuf,
    host: String,
    boot: String,
    pid: u32,
    token: String,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("4alldb-lease".into())
        .spawn(move || {
            let mut last = now_ms();
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(200));
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let now = now_ms();
                if now.saturating_sub(last) >= LEASE_RENEW_MS {
                    let _ = write_lease(&path, &host, &boot, pid, &token);
                    last = now;
                }
            }
        })
        .ok()
        .unwrap_or_else(|| std::thread::spawn(|| {}))
}

fn seg_path(dir: &Path, index: u64) -> PathBuf {
    dir.join(format!("{SEGMENT_PREFIX}{index:06}"))
}

impl Inner {
    fn open_segment(&self, index: u64, create: bool) -> Result<File, BackendError> {
        let path = seg_path(&self.dir, index);
        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        if create {
            opts.create(true);
        }
        opts.open(path).map_err(err_io)
    }

    fn file_for<'a>(
        &self,
        state: &'a mut State,
        index: u64,
        create: bool,
    ) -> Result<&'a mut File, BackendError> {
        if let std::collections::hash_map::Entry::Vacant(e) = state.files.entry(index) {
            let f = self.open_segment(index, create)?;
            e.insert(f);
        }
        state
            .files
            .get_mut(&index)
            .ok_or_else(|| err_other("segment handle missing".into()))
    }

    fn set_len_locked(&self, state: &mut State, new_len: u64) -> Result<(), BackendError> {
        let seg = self.seg_size;
        let old_len = state.len;
        if new_len > old_len {
            let last = if new_len == 0 {
                None
            } else {
                Some((new_len - 1) / seg)
            };
            if let Some(last) = last {
                // Create all missing segments up to `last`.
                let first_new = if old_len == 0 { 0 } else { old_len / seg };
                for idx in first_new..=last {
                    let path = seg_path(&self.dir, idx);
                    let exists = path.exists();
                    let f = self.file_for(state, idx, true)?;
                    let target = seg;
                    if !exists {
                        f.set_len(target).map_err(err_io)?;
                    } else {
                        let cur = f.metadata().map_err(err_io)?.len();
                        if cur < target {
                            f.set_len(target).map_err(err_io)?;
                        }
                    }
                }
            }
        } else if new_len < old_len {
            let keep = if new_len == 0 { 0 } else { (new_len - 1) / seg };
            let first_drop = if new_len == 0 {
                0
            } else {
                new_len.div_ceil(seg)
            };
            let max_index = (old_len - 1) / seg;
            for idx in first_drop..=max_index {
                state.files.remove(&idx);
                state.dirty.remove(&idx);
                let path = seg_path(&self.dir, idx);
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(err_io(e)),
                }
            }
            let rem = new_len % seg;
            if rem != 0 {
                let f = self.file_for(state, keep, true)?;
                f.set_len(rem).map_err(err_io)?;
                state.dirty.insert(keep);
            }
        }
        state.len = new_len;
        Ok(())
    }
}

impl StorageBackend for SegmentedBackend {
    fn len(&self) -> Result<u64, BackendError> {
        Ok(self
            .inner
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        let end = offset
            .checked_add(out.len() as u64)
            .ok_or_else(|| err_other("read offset overflow".into()))?;
        if end > state.len {
            return Err(err_io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "read beyond storage length",
            )));
        }
        let seg = self.inner.seg_size;
        let mut done = 0usize;
        let mut pos = offset;
        while done < out.len() {
            let idx = pos / seg;
            let within = pos % seg;
            let take = usize::try_from((seg - within).min((out.len() - done) as u64))
                .unwrap_or(out.len() - done);
            let f = self.inner.file_for(&mut state, idx, false)?;
            f.seek(SeekFrom::Start(within)).map_err(err_io)?;
            f.read_exact(&mut out[done..done + take]).map_err(err_io)?;
            done += take;
            pos += take as u64;
        }
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| err_other("write offset overflow".into()))?;
        if end > state.len {
            self.inner.set_len_locked(&mut state, end)?;
        }
        let seg = self.inner.seg_size;
        let mut done = 0usize;
        let mut pos = offset;
        while done < data.len() {
            let idx = pos / seg;
            let within = pos % seg;
            let take = usize::try_from((seg - within).min((data.len() - done) as u64))
                .unwrap_or(data.len() - done);
            let dir = self.inner.dir.clone();
            let f = self.inner.file_for(&mut state, idx, true)?;
            let _ = dir;
            f.seek(SeekFrom::Start(within)).map_err(err_io)?;
            f.write_all(&data[done..done + take]).map_err(err_io)?;
            state.dirty.insert(idx);
            done += take;
            pos += take as u64;
        }
        Ok(())
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        self.inner.set_len_locked(&mut state, len)
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        let (dirty, len) = {
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            let dirty: Vec<u64> = state.dirty.drain().collect();
            (dirty, state.len)
        };
        for idx in dirty {
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(f) = state.files.get_mut(&idx) {
                f.sync_data().map_err(err_io)?;
            }
        }
        write_manifest(&self.inner.dir, self.inner.segment_mib, len).map_err(err_io)
    }

    fn close(&self) -> Result<(), BackendError> {
        self.stop_renewal();
        let _ = std::fs::remove_file(&self.inner.lease_path);
        let mut lock = self
            .inner
            .lock_file
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        drop(lock.take());
        Ok(())
    }
}

impl Drop for SegmentedBackend {
    fn drop(&mut self) {
        // redb calls close() exactly once; this is the safety net for the last
        // handle dropped without close() (e.g. early errors in tests). Other
        // clones keep the shared lease renewal alive until close() or the last drop.
        if Arc::strong_count(&self.inner) == 1 {
            self.stop_renewal();
            let _ = std::fs::remove_file(&self.inner.lease_path);
        }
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

    fn tmpdir() -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("4alldb-seg-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // @id TEST-UNIT-seg-001 @fr FR-126 @type UNIT
    #[test]
    fn read_and_write_cross_segment_boundaries_and_persist_after_reopen() {
        let dir = tmpdir();
        let backend = SegmentedBackend::open(&dir, 1).unwrap(); // 1 MiB segments
        let seg = 1u64 << 20;
        let data: Vec<u8> = (0..(seg + 4096)).map(|i| (i % 251) as u8).collect();
        backend.set_len(data.len() as u64).unwrap();
        backend.write(0, &data).unwrap();
        backend.sync_data().unwrap();
        backend.close().unwrap();
        drop(backend);
        assert!(std::fs::read_dir(&dir).unwrap().count() >= 3);
        assert!(dir.join("seg-000000").is_file());
        assert!(dir.join("seg-000001").is_file());
        let again = SegmentedBackend::open(&dir, 1).unwrap();
        assert_eq!(again.len().unwrap(), data.len() as u64);
        let mut out = vec![0u8; data.len()];
        again.read(0, &mut out).unwrap();
        assert_eq!(out, data);
        let mut tail = vec![0u8; 1024];
        again.read(seg - 512, &mut tail).unwrap();
        assert_eq!(
            &tail[..],
            &data[(seg - 512) as usize..(seg - 512) as usize + 1024]
        );
        again.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-seg-002 @fr FR-126 @type UNIT
    #[test]
    fn set_len_grows_zero_fills_and_shrinks_removing_segments() {
        let dir = tmpdir();
        let backend = SegmentedBackend::open(&dir, 1).unwrap();
        let seg = 1u64 << 20;
        backend.set_len(seg + 10).unwrap();
        let mut out = vec![0u8; 10];
        backend.read(seg, &mut out).unwrap();
        assert!(out.iter().all(|b| *b == 0));
        backend.write(seg + 4, b"hello").unwrap();
        backend.sync_data().unwrap();
        assert_eq!(
            std::fs::metadata(dir.join("seg-000001")).unwrap().len(),
            seg
        );
        backend.set_len(8).unwrap();
        assert!(!dir.join("seg-000001").exists());
        assert_eq!(backend.len().unwrap(), 8);
        backend.sync_data().unwrap();
        backend.close().unwrap();
        drop(backend);
        let again = SegmentedBackend::open(&dir, 1).unwrap();
        assert_eq!(again.len().unwrap(), 8);
        assert_eq!(std::fs::metadata(dir.join("seg-000000")).unwrap().len(), 8);
        again.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-seg-003 @fr FR-126 @type UNIT
    #[test]
    fn data_written_after_last_sync_is_lost_when_manifest_was_not_updated() {
        let dir = tmpdir();
        let backend = SegmentedBackend::open(&dir, 1).unwrap();
        backend.set_len(100).unwrap();
        backend.write(0, b"one").unwrap();
        backend.sync_data().unwrap();
        // Crash: grow and write without sync_data, then drop without close.
        backend.set_len(2000).unwrap();
        backend.write(100, b"two").unwrap();
        drop(backend);
        let again = SegmentedBackend::open(&dir, 1).unwrap();
        assert_eq!(again.len().unwrap(), 100);
        let mut buf = vec![0u8; 100];
        again.read(0, &mut buf).unwrap();
        assert_eq!(&buf[..3], b"one");
        again.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-seg-004 @fr FR-126 @type UNIT
    #[test]
    fn corrupt_manifest_gives_a_clear_error() {
        let dir = tmpdir();
        let backend = SegmentedBackend::open(&dir, 1).unwrap();
        backend.set_len(10).unwrap();
        backend.sync_data().unwrap();
        backend.close().unwrap();
        drop(backend);
        let mut text = std::fs::read_to_string(dir.join(MANIFEST_NAME)).unwrap();
        text = text.replace("len 10", "len 99");
        std::fs::write(dir.join(MANIFEST_NAME), text).unwrap();
        let err = SegmentedBackend::open(&dir, 1).unwrap_err();
        assert_eq!(err.code, "SRV-STORAGE-MANIFEST");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // @id TEST-UNIT-seg-005 @fr FR-126 @type UNIT
    #[test]
    fn second_writer_is_refused_and_stale_lease_is_reclaimed() {
        let dir = tmpdir();
        let first = SegmentedBackend::open(&dir, 1).unwrap();
        let err = SegmentedBackend::open(&dir, 1).unwrap_err();
        assert_eq!(err.code, "SRV-STORAGE-LOCKED");
        first.close().unwrap();
        drop(first);
        // A lease left by a dead pid on this host is reclaimed.
        let lease = lease_text(&host_name(), &boot_id(), 999_999, "gone", now_ms() + 60_000);
        std::fs::write(dir.join(LEASE_NAME), lease).unwrap();
        let again = SegmentedBackend::open(&dir, 1).unwrap();
        again.close().unwrap();
        drop(again);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
