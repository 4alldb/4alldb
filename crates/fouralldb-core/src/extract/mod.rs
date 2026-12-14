// SPDX-License-Identifier: AGPL-3.0-only
//! Automatic metadata from binaries (FR-33..FR-40, FR-64): generic fields, per-format extractors
//! (Strategy) run with time, memory and read limits, and one descriptive sentence per language.

use crate::blob::{BlobStore, Ingested, Level};
use crate::i18n::Lang;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Limits applied to every extractor (FR-38).
#[derive(Debug, Clone, Copy)]
pub struct ExtractLimits {
    /// Bytes of the binary an extractor may read.
    pub max_bytes: u64,
    /// Wall-clock limit per extractor.
    pub timeout: Duration,
    /// Maximum archive entries listed.
    pub max_entries: usize,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        ExtractLimits {
            max_bytes: 64 << 20,
            timeout: Duration::from_secs(5),
            max_entries: 1000,
        }
    }
}

/// Error of a format extractor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractError {
    /// Warning code (`BIN-EXTRACT`, `BIN-EXTRACT-TRUNCATED`, `BIN-EXTRACT-TIMEOUT`).
    pub code: &'static str,
    /// Detail.
    pub detail: String,
}

/// How much of the binary an extractor is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    /// Every byte of the file.
    Whole,
    /// Only a leading prefix: the file is larger than the extraction budget.
    Prefix,
}

/// A format-specific extractor (FR-36). Implementations read only `data` (a bounded prefix).
pub trait Extractor: Send + Sync {
    /// Media types handled.
    fn media_types(&self) -> &'static [&'static str];
    /// Extracts fields; may also return non-fatal warnings (e.g. truncated listing).
    fn extract(
        &self,
        data: &[u8],
        coverage: Coverage,
        lim: &ExtractLimits,
    ) -> Result<(Map<String, Value>, Vec<ExtractError>), ExtractError>;
}

/// The automatic parts produced for one binary.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoMeta {
    /// Value stored under `_binary` in D.
    pub doc: Map<String, Value>,
    /// One sentence per supported language (V, source `auto`).
    pub sentences: Vec<(Lang, String)>,
}

pub mod formats;
#[cfg(test)]
mod tests;

/// Registered extractors.
pub fn extractors() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(formats::ImageExtractor),
        Box::new(formats::PdfExtractor),
        Box::new(formats::AudioExtractor),
        Box::new(formats::ZipExtractor),
        Box::new(formats::TarExtractor),
    ]
}

/// Builds the automatic metadata of an ingested binary.
pub fn extract(
    store: &BlobStore,
    ing: &Ingested,
    file_name: Option<&str>,
    level: Level,
    uploaded: &str,
    lim: &ExtractLimits,
) -> AutoMeta {
    let mut doc = Map::new();
    if let Some(n) = file_name {
        doc.insert("name".into(), json!(n));
    }
    let stored = ing.stored_size();
    doc.insert("size".into(), json!(ing.size));
    doc.insert("hash".into(), json!(crate::blob::hex(&ing.hash)));
    doc.insert("media_type".into(), json!(ing.media_type));
    doc.insert("stored_size".into(), json!(stored));
    doc.insert("compression".into(), json!(level.as_str()));
    doc.insert(
        "ratio".into(),
        json!(if stored == 0 {
            1.0
        } else {
            (ing.size as f64 / stored as f64 * 100.0).round() / 100.0
        }),
    );
    doc.insert("chunks".into(), json!(ing.chunks.len()));
    doc.insert("uploaded".into(), json!(uploaded));
    let mut warnings: Vec<Value> = Vec::new();
    if let Some(ex) = extractors()
        .into_iter()
        .find(|e| e.media_types().contains(&ing.media_type.as_str()))
    {
        match run_bounded(store, ing, ex, lim) {
            Ok((fields, warns)) => {
                for (k, v) in fields {
                    doc.entry(k).or_insert(v);
                }
                warnings.extend(
                    warns
                        .into_iter()
                        .map(|w| json!({"code": w.code, "detail": w.detail})),
                );
            }
            Err(e) => warnings.push(json!({"code": e.code, "detail": e.detail})),
        }
    }
    if !warnings.is_empty() {
        doc.insert("warnings".into(), Value::Array(warnings));
    }
    let sentences = Lang::ALL.iter().map(|l| (*l, sentence(&doc, *l))).collect();
    AutoMeta { doc, sentences }
}

fn run_bounded(
    store: &BlobStore,
    ing: &Ingested,
    ex: Box<dyn Extractor>,
    lim: &ExtractLimits,
) -> Result<(Map<String, Value>, Vec<ExtractError>), ExtractError> {
    let want = ing.size.min(lim.max_bytes);
    let list: Vec<_> = ing.chunks.iter().map(|c| (c.hash, c.loc)).collect();
    let mut data = Vec::with_capacity(want as usize);
    store
        .read_range(&list, 0, want, &mut data)
        .map_err(|e| ExtractError {
            code: "BIN-EXTRACT",
            detail: e.to_string(),
        })?;
    let coverage = if want == ing.size {
        Coverage::Whole
    } else {
        Coverage::Prefix
    };
    let lim = *lim;
    // One result at most: a bounded channel of 1 never queues more.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // Runs on its own thread so a stuck parser cannot block the insert beyond the timeout.
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ex.extract(&data, coverage, &lim)
        }));
        let result = r.unwrap_or_else(|_| {
            Err(ExtractError {
                code: "BIN-EXTRACT",
                detail: "extractor panicked".into(),
            })
        });
        if tx.send(result).is_err() {
            tracing::debug!("extractor result dropped: the insert stopped waiting (timeout)");
        }
    });
    rx.recv_timeout(lim.timeout).unwrap_or_else(|_| {
        Err(ExtractError {
            code: "BIN-EXTRACT-TIMEOUT",
            detail: format!("extractor exceeded {:?}", lim.timeout),
        })
    })
}

fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{} KB", n / 1024),
        1_048_576..1_073_741_824 => format!("{} MB", n / 1_048_576),
        _ => format!("{} GB", n / 1_073_741_824),
    }
}

/// One-sentence description of a binary (FR-37), e.g.
/// "JPEG image named dune_cover.jpg, 1200 by 1800 pixels, 384 KB, taken on 2021-03-04."
pub fn sentence(doc: &Map<String, Value>, lang: Lang) -> String {
    let mt = doc
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    let (major, minor) = mt.split_once('/').unwrap_or((mt, ""));
    let fmt = minor.trim_start_matches("x-").to_uppercase();
    let kind = match (lang, major) {
        (Lang::EnUs, "image") => format!("{fmt} image"),
        (Lang::EnUs, "audio") => format!("{fmt} audio"),
        (Lang::EnUs, "video") => format!("{fmt} video"),
        (Lang::EnUs, "text") => format!("{fmt} text file"),
        (Lang::EnUs, _) => format!("{fmt} file"),
        (Lang::PtBr, "image") => format!("Imagem {fmt}"),
        (Lang::PtBr, "audio") => format!("Áudio {fmt}"),
        (Lang::PtBr, "video") => format!("Vídeo {fmt}"),
        (Lang::PtBr, "text") => format!("Arquivo de texto {fmt}"),
        (Lang::PtBr, _) => format!("Arquivo {fmt}"),
    };
    let mut parts = vec![match doc.get("name").and_then(Value::as_str) {
        Some(n) if lang == Lang::EnUs => format!("{kind} named {n}"),
        Some(n) if major == "image" => format!("{kind} chamada {n}"),
        Some(n) => format!("{kind} chamado {n}"),
        None => kind,
    }];
    if let (Some(w), Some(h)) = (
        doc.get("width").and_then(Value::as_u64),
        doc.get("height").and_then(Value::as_u64),
    ) {
        parts.push(if lang == Lang::EnUs {
            format!("{w} by {h} pixels")
        } else {
            format!("{w} por {h} pixels")
        });
    }
    if let Some(p) = doc.get("pages").and_then(Value::as_u64) {
        parts.push(if lang == Lang::EnUs {
            format!("{p} pages")
        } else {
            format!("{p} páginas")
        });
    }
    if let Some(t) = doc.get("title").and_then(Value::as_str) {
        parts.push(if lang == Lang::EnUs {
            format!("titled {t}")
        } else {
            format!("intitulado {t}")
        });
    }
    if let Some(a) = doc
        .get("author")
        .or_else(|| doc.get("artist"))
        .and_then(Value::as_str)
    {
        parts.push(if lang == Lang::EnUs {
            format!("by {a}")
        } else {
            format!("de {a}")
        });
    }
    if let Some(d) = doc.get("duration_seconds").and_then(Value::as_f64) {
        let s = d.round() as u64;
        parts.push(if lang == Lang::EnUs {
            format!("{}:{:02} long", s / 60, s % 60)
        } else {
            format!("com {}:{:02} de duração", s / 60, s % 60)
        });
    }
    if let Some(n) = doc.get("entries").and_then(Value::as_array).map(Vec::len) {
        parts.push(if lang == Lang::EnUs {
            format!("{n} files inside")
        } else {
            format!("{n} arquivos dentro")
        });
    }
    parts.push(human_size(
        doc.get("size").and_then(Value::as_u64).unwrap_or(0),
    ));
    if let Some(d) = doc.get("date_taken").and_then(Value::as_str) {
        let day = d.get(..10).unwrap_or(d).replace(':', "-");
        parts.push(if lang == Lang::EnUs {
            format!("taken on {day}")
        } else {
            format!("tirada em {day}")
        });
    }
    format!("{}.", parts.join(", "))
}
