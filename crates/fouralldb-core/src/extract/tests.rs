// SPDX-License-Identifier: AGPL-3.0-only
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]
use super::formats::*;
mod samples;
use super::*;
use serde_json::json;

fn lim() -> ExtractLimits {
    ExtractLimits {
        max_bytes: 64 << 20,
        timeout: Duration::from_secs(5),
        max_entries: 1000,
    }
}

// @id TEST-UNIT-ext-060 @fr FR-36 @type UNIT
#[test]
fn images_report_size_and_exif_fields() {
    let jpg = samples::jpeg_with_exif(1200, 1800, "Example Cam X1", "2021:03:04 10:20:30");
    let (m, w) = ImageExtractor
        .extract(&jpg, Coverage::Whole, &lim())
        .unwrap();
    assert!(w.is_empty());
    assert_eq!(m["width"], json!(1200));
    assert_eq!(m["height"], json!(1800));
    assert_eq!(m["camera_model"], json!("Example Cam X1"));
    assert_eq!(m["date_taken"], json!("2021-03-04T10:20:30"));
}

// @id TEST-UNIT-ext-061 @fr FR-36 @type UNIT
#[test]
fn pdfs_report_pages_title_and_author() {
    let pdf = samples::pdf(3, "A Desert Planet", "Sample Author");
    let (m, _) = PdfExtractor.extract(&pdf, Coverage::Whole, &lim()).unwrap();
    assert_eq!(m["pages"], json!(3));
    assert_eq!(m["title"], json!("A Desert Planet"));
    assert_eq!(m["author"], json!("Sample Author"));
}

// @id TEST-UNIT-ext-062 @fr FR-36 @type UNIT
#[test]
fn audio_reports_duration_and_tags() {
    let wav = samples::wav(3, "Sample Song", "Sample Band");
    let (m, _) = AudioExtractor
        .extract(&wav, Coverage::Whole, &lim())
        .unwrap();
    assert_eq!(m["duration_seconds"], json!(3.0));
    assert_eq!(m["title"], json!("Sample Song"));
    assert_eq!(m["artist"], json!("Sample Band"));
}

// @id TEST-UNIT-ext-063 @fr FR-36 @surface UC-05-EXCEPTION-3B @type UNIT
#[test]
fn archives_list_entries_up_to_the_limit() {
    for (name, data, ex) in [
        ("zip", samples::zip(1200), &ZipExtractor as &dyn Extractor),
        ("tar", samples::tar(1200), &TarExtractor as &dyn Extractor),
    ] {
        let (m, w) = ex.extract(&data, Coverage::Whole, &lim()).unwrap();
        assert_eq!(m["entries"].as_array().unwrap().len(), 1000, "{name}");
        assert_eq!(m["entries"][0], json!("dir/file0000.txt"), "{name}");
        assert_eq!(m["entry_count"], json!(1200), "{name}");
        assert_eq!(w[0].code, "BIN-EXTRACT-TRUNCATED", "{name}");
        let (small, w) = ex
            .extract(
                &match name {
                    "zip" => samples::zip(3),
                    _ => samples::tar(3),
                },
                Coverage::Whole,
                &lim(),
            )
            .unwrap();
        assert_eq!(small["entries"].as_array().unwrap().len(), 3);
        assert!(w.is_empty());
    }
}

// @id TEST-UNIT-ext-064 @fr FR-38 @surface UC-05-EXCEPTION-3A @type UNIT
#[test]
fn malformed_or_truncated_files_give_errors_not_panics() {
    let jpg = samples::jpeg_with_exif(10, 10, "M", "2021:01:01 00:00:00");
    let pdf = samples::pdf(2, "t", "a");
    let wav = samples::wav(1, "t", "a");
    let zip = samples::zip(5);
    let cases: Vec<(&dyn Extractor, Vec<u8>)> = vec![
        (&ImageExtractor, jpg[..12].to_vec()),
        (&PdfExtractor, pdf[..pdf.len() / 3].to_vec()),
        (&AudioExtractor, wav[..20].to_vec()),
        (&ZipExtractor, zip[..zip.len() - 30].to_vec()),
        (
            &TarExtractor,
            b"not a tar at all, definitely not".repeat(20),
        ),
        (
            &ImageExtractor,
            b"\xff\xd8\xff\xe1\xff\xff garbage".to_vec(),
        ),
    ];
    for (i, (ex, data)) in cases.into_iter().enumerate() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ex.extract(&data, Coverage::Whole, &lim())
        }));
        let r = r.unwrap_or_else(|_| panic!("case {i} panicked"));
        assert!(
            r.is_err() || r.as_ref().is_ok_and(|(_, w)| !w.is_empty()) || i == 5,
            "case {i}: {r:?}"
        );
    }
}

struct Sleepy;
impl Extractor for Sleepy {
    fn media_types(&self) -> &'static [&'static str] {
        &["application/x-sleepy"]
    }
    fn extract(
        &self,
        _: &[u8],
        _: Coverage,
        _: &ExtractLimits,
    ) -> Result<(Map<String, Value>, Vec<ExtractError>), ExtractError> {
        std::thread::sleep(Duration::from_secs(3));
        Ok((Map::new(), Vec::new()))
    }
}

// @id TEST-UNIT-ext-065 @fr FR-38 @type UNIT
#[test]
fn extractors_are_stopped_at_the_time_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store =
        crate::blob::BlobStore::open(dir.path(), crate::blob::ChunkParams::default(), 1).unwrap();
    let ing = store
        .ingest(&mut &b"zzz"[..], Level::None, None, &|_| None, &mut |_| {})
        .unwrap();
    let started = std::time::Instant::now();
    let r = run_bounded(
        &store,
        &ing,
        Box::new(Sleepy),
        &ExtractLimits {
            timeout: Duration::from_millis(200),
            ..lim()
        },
    );
    assert_eq!(r.unwrap_err().code, "BIN-EXTRACT-TIMEOUT");
    assert!(started.elapsed() < Duration::from_secs(2));
}

// @id TEST-UNIT-ext-066 @fr FR-37 @fr FR-64 @type UNIT
#[test]
fn sentences_exist_in_both_languages_as_in_the_vision() {
    let mut doc = Map::new();
    doc.insert("name".into(), json!("dune_cover.jpg"));
    doc.insert("media_type".into(), json!("image/jpeg"));
    doc.insert("width".into(), json!(1200));
    doc.insert("height".into(), json!(1800));
    doc.insert("size".into(), json!(384 * 1024));
    doc.insert("date_taken".into(), json!("2021-03-04T10:20:30"));
    assert_eq!(
        sentence(&doc, Lang::EnUs),
        "JPEG image named dune_cover.jpg, 1200 by 1800 pixels, 384 KB, taken on 2021-03-04."
    );
    assert_eq!(
        sentence(&doc, Lang::PtBr),
        "Imagem JPEG chamada dune_cover.jpg, 1200 por 1800 pixels, 384 KB, tirada em 2021-03-04."
    );
}

#[test]
fn the_registry_has_an_extractor_for_every_required_family() {
    let all = extractors();
    for mt in [
        "image/jpeg",
        "image/png",
        "application/pdf",
        "audio/mpeg",
        "audio/wav",
        "application/zip",
        "application/x-tar",
    ] {
        assert!(all.iter().any(|e| e.media_types().contains(&mt)), "{mt}");
    }
}
