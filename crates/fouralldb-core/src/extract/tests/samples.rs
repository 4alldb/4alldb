// SPDX-License-Identifier: AGPL-3.0-only
//! Synthetic sample files for tests (no real personal data, LGPD).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    missing_docs,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

/// A small baseline JPEG (`width` × `height`) with EXIF Model and DateTimeOriginal.
pub fn jpeg_with_exif(width: u16, height: u16, model: &str, taken: &str) -> Vec<u8> {
    // TIFF (big-endian): IFD0 {Model, ExifIFDPointer} -> ExifIFD {DateTimeOriginal}.
    let model_z = format!("{model}\0");
    let date_z = format!("{taken}\0");
    let mut t = Vec::new();
    t.extend_from_slice(b"MM\0\x2a\0\0\0\x08");
    let ifd0_entries = 2u16;
    let ifd0_size = 2 + 12 * ifd0_entries as u32 + 4;
    let model_off = 8 + ifd0_size;
    let exif_ifd_off = model_off + model_z.len() as u32;
    let exif_size = 2 + 12 + 4;
    let date_off = exif_ifd_off + exif_size;
    t.extend_from_slice(&ifd0_entries.to_be_bytes());
    t.extend_from_slice(&[0x01, 0x10, 0, 2]);
    t.extend_from_slice(&(model_z.len() as u32).to_be_bytes());
    t.extend_from_slice(&model_off.to_be_bytes());
    t.extend_from_slice(&[0x87, 0x69, 0, 4, 0, 0, 0, 1]);
    t.extend_from_slice(&exif_ifd_off.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    t.extend_from_slice(model_z.as_bytes());
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&[0x90, 0x03, 0, 2]);
    t.extend_from_slice(&(date_z.len() as u32).to_be_bytes());
    t.extend_from_slice(&date_off.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    t.extend_from_slice(date_z.as_bytes());
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&t);
    let mut j = vec![0xff, 0xd8, 0xff, 0xe1];
    j.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    j.extend_from_slice(&app1);
    // SOF0: precision 8, height, width, 1 component.
    j.extend_from_slice(&[0xff, 0xc0, 0, 11, 8]);
    j.extend_from_slice(&height.to_be_bytes());
    j.extend_from_slice(&width.to_be_bytes());
    j.extend_from_slice(&[1, 1, 0x11, 0]);
    j.extend_from_slice(&[0xff, 0xd9]);
    j
}

/// A PDF with `pages` empty pages and an Info dictionary.
pub fn pdf(pages: usize, title: &str, author: &str) -> Vec<u8> {
    use lopdf::{Document, Object, dictionary};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for _ in 0..pages {
        let p = doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()]});
        kids.push(Object::Reference(p));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! {"Type" => "Pages", "Kids" => kids, "Count" => pages as i64},
        ),
    );
    let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    let info = doc.add_object(dictionary! {"Title" => Object::string_literal(title), "Author" => Object::string_literal(author)});
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("pdf");
    out
}

/// A mono 16-bit PCM WAV of `seconds` at 8 kHz with RIFF INFO title and artist.
pub fn wav(seconds: u32, title: &str, artist: &str) -> Vec<u8> {
    let rate = 8000u32;
    let data_len = rate * 2 * seconds;
    let pad = |s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        if b.len() % 2 == 1 {
            b.push(0);
        }
        b
    };
    let (t, a) = (pad(title), pad(artist));
    let mut info = b"INFO".to_vec();
    for (id, v) in [(b"INAM", &t), (b"IART", &a)] {
        info.extend_from_slice(id);
        info.extend_from_slice(&(v.len() as u32).to_le_bytes());
        info.extend_from_slice(v);
    }
    let mut w = b"RIFF".to_vec();
    w.extend_from_slice(&(4 + 24 + 8 + data_len + 8 + info.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    w.extend(std::iter::repeat_n(0u8, data_len as usize));
    w.extend_from_slice(b"LIST");
    w.extend_from_slice(&(info.len() as u32).to_le_bytes());
    w.extend_from_slice(&info);
    w
}

/// A ZIP with `n` small stored files.
pub fn zip(n: usize) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..n {
        w.start_file(format!("dir/file{i:04}.txt"), opts).unwrap();
        w.write_all(b"x").unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// A TAR with `n` small files.
pub fn tar(n: usize) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for i in 0..n {
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, format!("dir/file{i:04}.txt"), &b"x"[..])
            .unwrap();
    }
    b.into_inner().unwrap()
}
