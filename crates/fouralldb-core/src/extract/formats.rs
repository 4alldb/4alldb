// SPDX-License-Identifier: AGPL-3.0-only
//! Format extractors (FR-36): images, PDF, audio, ZIP and TAR.

use super::{Coverage, ExtractError, ExtractLimits, Extractor};
use serde_json::{Map, Value};

type Out = Result<(Map<String, Value>, Vec<ExtractError>), ExtractError>;

/// Images: width, height and EXIF camera model / date taken.
pub struct ImageExtractor;
/// PDF: page count, title, author.
pub struct PdfExtractor;
/// Audio: duration and tags.
pub struct AudioExtractor;
/// ZIP: contained file names.
pub struct ZipExtractor;
/// TAR: contained file names.
pub struct TarExtractor;

impl Extractor for ImageExtractor {
    fn media_types(&self) -> &'static [&'static str] {
        &[
            "image/jpeg",
            "image/png",
            "image/gif",
            "image/webp",
            "image/bmp",
        ]
    }
    fn extract(&self, data: &[u8], coverage: Coverage, lim: &ExtractLimits) -> Out {
        let mut m = Map::new();
        let size = imagesize::blob_size(data).map_err(|e| err("BIN-EXTRACT", e.to_string()))?;
        m.insert("width".into(), Value::from(size.width as u64));
        m.insert("height".into(), Value::from(size.height as u64));
        let mut warnings = Vec::new();
        if let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(data)) {
            let text = |tag: exif::Tag| -> Option<String> {
                let f = exif.get_field(tag, exif::In::PRIMARY)?;
                match &f.value {
                    exif::Value::Ascii(v) => v
                        .first()
                        .map(|b| String::from_utf8_lossy(b).trim().to_owned()),
                    _ => Some(f.display_value().to_string()),
                }
            };
            if let Some(model) = text(exif::Tag::Model) {
                m.insert("camera_model".into(), Value::from(model));
            }
            if let Some(make) = text(exif::Tag::Make) {
                m.insert("camera_make".into(), Value::from(make));
            }
            if let Some(d) = text(exif::Tag::DateTimeOriginal).or_else(|| text(exif::Tag::DateTime))
            {
                // EXIF "YYYY:MM:DD HH:MM:SS" -> "YYYY-MM-DDTHH:MM:SS".
                let iso = match d.split_once(' ') {
                    Some((day, time)) => format!("{}T{time}", day.replace(':', "-")),
                    None => d.replace(':', "-"),
                };
                m.insert("date_taken".into(), Value::from(iso));
            }
        } else if coverage == Coverage::Prefix {
            warnings.push(err("BIN-EXTRACT", "EXIF beyond the bytes read"));
        }
        let _ = lim;
        Ok((m, warnings))
    }
}

impl Extractor for PdfExtractor {
    fn media_types(&self) -> &'static [&'static str] {
        &["application/pdf"]
    }
    fn extract(&self, data: &[u8], coverage: Coverage, lim: &ExtractLimits) -> Out {
        if coverage == Coverage::Prefix {
            return Err(err(
                "BIN-EXTRACT",
                format!(
                    "PDF larger than the extractor limit of {} bytes",
                    lim.max_bytes
                ),
            ));
        }
        let doc = lopdf::Document::load_mem(data).map_err(|e| err("BIN-EXTRACT", e.to_string()))?;
        let mut m = Map::new();
        m.insert("pages".into(), Value::from(doc.get_pages().len() as u64));
        let info = doc.trailer.get(b"Info").ok().and_then(|o| match o {
            lopdf::Object::Reference(id) => doc.get_dictionary(*id).ok(),
            lopdf::Object::Dictionary(d) => Some(d),
            _ => None,
        });
        if let Some(info) = info {
            for (key, name) in [
                (&b"Title"[..], "title"),
                (&b"Author"[..], "author"),
                (&b"Subject"[..], "subject"),
            ] {
                if let Ok(lopdf::Object::String(bytes, _)) = info.get(key) {
                    let text = lopdf::decode_text_string(&lopdf::Object::String(
                        bytes.clone(),
                        lopdf::StringFormat::Literal,
                    ))
                    .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned());
                    if !text.trim().is_empty() {
                        m.insert(name.into(), Value::from(text));
                    }
                }
            }
        }
        Ok((m, Vec::new()))
    }
}

impl Extractor for AudioExtractor {
    fn media_types(&self) -> &'static [&'static str] {
        &[
            "audio/mpeg",
            "audio/flac",
            "audio/ogg",
            "audio/wav",
            "audio/mp4",
        ]
    }
    fn extract(&self, data: &[u8], coverage: Coverage, lim: &ExtractLimits) -> Out {
        use lofty::file::{AudioFile, TaggedFileExt};
        use lofty::tag::Accessor;
        let _ = (coverage, lim);
        let file = lofty::probe::Probe::new(std::io::Cursor::new(data))
            .guess_file_type()
            .map_err(|e| err("BIN-EXTRACT", e.to_string()))?
            .read()
            .map_err(|e| err("BIN-EXTRACT", e.to_string()))?;
        let mut m = Map::new();
        let d = file.properties().duration();
        m.insert(
            "duration_seconds".into(),
            serde_json::json!((d.as_secs_f64() * 100.0).round() / 100.0),
        );
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            if let Some(t) = tag.title() {
                m.insert("title".into(), Value::from(t.to_string()));
            }
            if let Some(a) = tag.artist() {
                m.insert("artist".into(), Value::from(a.to_string()));
            }
            if let Some(a) = tag.album() {
                m.insert("album".into(), Value::from(a.to_string()));
            }
        }
        Ok((m, Vec::new()))
    }
}

impl Extractor for ZipExtractor {
    fn media_types(&self) -> &'static [&'static str] {
        &["application/zip"]
    }
    fn extract(&self, data: &[u8], coverage: Coverage, lim: &ExtractLimits) -> Out {
        if coverage == Coverage::Prefix {
            return Err(err("BIN-EXTRACT", "ZIP directory is beyond the bytes read"));
        }
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(data))
            .map_err(|e| err("BIN-EXTRACT", e.to_string()))?;
        let total = z.len();
        let mut names = Vec::new();
        for i in 0..total.min(lim.max_entries) {
            let f = z
                .by_index_raw(i)
                .map_err(|e| err("BIN-EXTRACT", e.to_string()))?;
            names.push(Value::from(
                f.name().map(|n| n.into_owned()).unwrap_or_default(),
            ));
        }
        Ok(listing(names, total, lim))
    }
}

impl Extractor for TarExtractor {
    fn media_types(&self) -> &'static [&'static str] {
        &["application/x-tar"]
    }
    fn extract(&self, data: &[u8], coverage: Coverage, lim: &ExtractLimits) -> Out {
        let _ = coverage;
        let mut a = tar::Archive::new(std::io::Cursor::new(data));
        let mut names = Vec::new();
        let mut total = 0usize;
        for e in a.entries().map_err(|e| err("BIN-EXTRACT", e.to_string()))? {
            let Ok(e) = e else { break };
            total += 1;
            if names.len() < lim.max_entries {
                names.push(Value::from(
                    e.path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ));
            }
            // Bound work on archive bombs: stop counting far beyond the listing limit.
            if total >= lim.max_entries.saturating_mul(100) {
                break;
            }
        }
        if total == 0 {
            return Err(err("BIN-EXTRACT", "no TAR entries"));
        }
        Ok(listing(names, total, lim))
    }
}

fn err(code: &'static str, detail: impl Into<String>) -> ExtractError {
    ExtractError {
        code,
        detail: detail.into(),
    }
}

fn listing(
    names: Vec<Value>,
    total: usize,
    lim: &ExtractLimits,
) -> (Map<String, Value>, Vec<ExtractError>) {
    let mut m = Map::new();
    m.insert("entries".into(), Value::Array(names));
    m.insert("entry_count".into(), Value::from(total as u64));
    let warnings = if total > lim.max_entries {
        vec![err(
            "BIN-EXTRACT-TRUNCATED",
            format!("{total} entries, listed {}", lim.max_entries),
        )]
    } else {
        Vec::new()
    };
    (m, warnings)
}
