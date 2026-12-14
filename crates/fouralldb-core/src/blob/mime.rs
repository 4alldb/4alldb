// SPDX-License-Identifier: AGPL-3.0-only
//! Media type detection: magic bytes first, file name extension second (FR-35).

/// Detects the media type of a binary from its first bytes and optional file name.
pub fn detect(prefix: &[u8], file_name: Option<&str>) -> String {
    magic(prefix)
        .or_else(|| file_name.and_then(by_extension))
        .unwrap_or("application/octet-stream")
        .to_owned()
}

fn magic(b: &[u8]) -> Option<&'static str> {
    const TABLE: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"%PDF-", "application/pdf"),
        (b"PK\x03\x04", "application/zip"),
        (b"PK\x05\x06", "application/zip"),
        (b"ID3", "audio/mpeg"),
        (b"fLaC", "audio/flac"),
        (b"OggS", "audio/ogg"),
        (b"\x1f\x8b", "application/gzip"),
        (b"\x28\xb5\x2f\xfd", "application/zstd"),
        (b"BM", "image/bmp"),
    ];
    if let Some((_, t)) = TABLE.iter().find(|(m, _)| b.starts_with(m)) {
        return Some(t);
    }
    if b.len() >= 12 && &b[0..4] == b"RIFF" {
        match &b[8..12] {
            b"WAVE" => return Some("audio/wav"),
            b"WEBP" => return Some("image/webp"),
            _ => {}
        }
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        return Some(if &b[8..11] == b"M4A" {
            "audio/mp4"
        } else {
            "video/mp4"
        });
    }
    if b.len() >= 2 && b[0] == 0xff && (b[1] & 0xe0) == 0xe0 {
        return Some("audio/mpeg");
    }
    if b.len() >= 262 && &b[257..262] == b"ustar" {
        return Some("application/x-tar");
    }
    None
}

fn by_extension(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "txt" | "md" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-blob-056 @fr FR-35 @type UNIT
    #[test]
    fn magic_bytes_win_over_extension_and_unknown_falls_back() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        let jpeg = b"\xff\xd8\xff\xe0\0\x10JFIF";
        let pdf = b"%PDF-1.7\n";
        let zip = b"PK\x03\x04\x14\0";
        let mp3 = b"ID3\x04\0\0\0\0\0\0";
        let gif = b"GIF89a";
        let wav = b"RIFF\x24\0\0\0WAVEfmt ";
        assert_eq!(detect(png, Some("photo.txt")), "image/png");
        assert_eq!(detect(jpeg, None), "image/jpeg");
        assert_eq!(detect(pdf, Some("x.bin")), "application/pdf");
        assert_eq!(detect(zip, None), "application/zip");
        assert_eq!(detect(mp3, None), "audio/mpeg");
        assert_eq!(detect(gif, None), "image/gif");
        assert_eq!(detect(wav, None), "audio/wav");
        let mut tar = vec![0u8; 512];
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(detect(&tar, None), "application/x-tar");
        assert_eq!(detect(b"plain words", Some("notes.TXT")), "text/plain");
        assert_eq!(detect(b"plain words", Some("data.csv")), "text/csv");
        assert_eq!(detect(b"\x00\x01\x02", None), "application/octet-stream");
        assert_eq!(
            detect(b"\x00\x01\x02", Some("noext")),
            "application/octet-stream"
        );
    }
}
