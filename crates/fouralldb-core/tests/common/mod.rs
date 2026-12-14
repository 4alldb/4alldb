// SPDX-License-Identifier: AGPL-3.0-only
//! Shared helpers for engine integration tests.
#![allow(
    dead_code,
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helpers shared by several test crates; each crate uses a subset"
)]

use fouralldb_core::engine::{
    BinaryIo, DbError, DownloadMeta, Engine, EngineConfig, Outcome, Params, Session,
};
use fouralldb_core::fql;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

pub struct TestDb {
    pub dir: tempfile::TempDir,
    pub engine: Engine,
    pub session: Session,
}

/// In-memory binary channel: uploads come from named byte vectors; downloads are captured.
#[derive(Default, Clone)]
pub struct MemIo {
    pub files: HashMap<String, Vec<u8>>,
    pub downloaded: Arc<Mutex<Vec<u8>>>,
    pub meta: Arc<Mutex<Option<DownloadMeta>>>,
    /// Fail the upload after this many bytes (interrupted upload).
    pub cut_after: Option<usize>,
}

struct Cut<R> {
    inner: R,
    left: usize,
}

impl<R: Read> Read for Cut<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "client went away",
            ));
        }
        let n = buf.len().min(self.left);
        let k = self.inner.read(&mut buf[..n])?;
        self.left -= k;
        Ok(k)
    }
}

struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl BinaryIo for MemIo {
    fn upload(
        &mut self,
        _index: usize,
        source: &str,
    ) -> Result<Box<dyn Read + Send + '_>, DbError> {
        let data = self
            .files
            .get(source)
            .cloned()
            .ok_or_else(|| DbError::new("BIN-SOURCE", &[("name", source.into())]))?;
        let cur = std::io::Cursor::new(data);
        Ok(match self.cut_after {
            Some(n) => Box::new(Cut {
                inner: cur,
                left: n,
            }),
            None => Box::new(cur),
        })
    }
    fn download(&mut self, meta: &DownloadMeta) -> Result<Box<dyn Write + '_>, DbError> {
        *self.meta.lock().unwrap() = Some(meta.clone());
        self.downloaded.lock().unwrap().clear();
        Ok(Box::new(Capture(Arc::clone(&self.downloaded))))
    }
}

impl TestDb {
    pub fn new() -> TestDb {
        Self::with_config(EngineConfig {
            workers: 2,
            ..EngineConfig::default()
        })
    }

    pub fn with_config(cfg: EngineConfig) -> TestDb {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path(), cfg).unwrap();
        TestDb {
            dir,
            engine,
            session: Session::admin(),
        }
    }

    pub fn reopen(self) -> TestDb {
        let TestDb {
            dir,
            engine,
            session,
        } = self;
        drop(engine);
        let engine = Engine::open(
            dir.path(),
            EngineConfig {
                workers: 2,
                ..EngineConfig::default()
            },
        )
        .unwrap();
        TestDb {
            dir,
            engine,
            session,
        }
    }

    pub fn try_run(&mut self, q: &str) -> Result<Outcome, DbError> {
        self.try_run_with(q, json!({}), None)
    }

    pub fn try_run_with(
        &mut self,
        q: &str,
        params: Value,
        io: Option<&mut dyn BinaryIo>,
    ) -> Result<Outcome, DbError> {
        let stmt = fql::parse(q).map_err(|e| DbError {
            code: e.code,
            args: e.args,
            span: Some((e.offset, e.len)),
            detail: e.detail,
        })?;
        let params: Params = params
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.engine.execute(&stmt, &mut self.session, &params, io)
    }

    pub fn run(&mut self, q: &str) -> Outcome {
        self.try_run(q).unwrap_or_else(|e| panic!("{q}\n{e:?}"))
    }

    pub fn run_with(&mut self, q: &str, params: Value, io: Option<&mut dyn BinaryIo>) -> Outcome {
        self.try_run_with(q, params, io)
            .unwrap_or_else(|e| panic!("{q}\n{e:?}"))
    }

    pub fn code(&mut self, q: &str) -> String {
        match self.try_run(q) {
            Ok(o) => panic!("expected an error for {q}, got {o:?}"),
            Err(e) => e.code,
        }
    }

    /// STATS counter.
    pub fn stat(&mut self, key: &str) -> u64 {
        let o = self.run("STATS");
        *o.counts
            .get(key)
            .unwrap_or_else(|| panic!("no counter {key} in {:?}", o.counts))
    }

    pub fn books(&mut self) {
        self.run("CREATE COLLECTION books");
    }

    pub fn insert_book(&mut self, title: &str, year: i64, note: &str, graph: &str) -> String {
        let o = self.run_with(
            "INSERT INTO books DOC $d NOTE $n GRAPH $g",
            json!({"d": {"title": title, "year": year}, "n": note, "g": graph}),
            None,
        );
        o.ids[0].clone()
    }
}

/// Every stored part counted at once, for atomicity checks.
pub fn footprint(db: &mut TestDb) -> [u64; 6] {
    [
        "records",
        "vectors",
        "nodes",
        "relationships",
        "chunk_refs",
        "binaries",
    ]
    .map(|k| db.stat(k))
}
