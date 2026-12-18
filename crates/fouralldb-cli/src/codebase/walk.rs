// SPDX-License-Identifier: AGPL-3.0-only
//! File classification, encoding and hashes for the codebase ingest.

/// A classified versioned file.
#[derive(Debug, Clone)]
pub(crate) struct SourceFile {
    pub path: String,
    pub oid: String,
    pub data: Vec<u8>,
    pub language: String,
    pub encoding: String,
    pub size: usize,
    pub hash: String,
    pub lines: usize,
}

/// Maps a path to a language identifier.
pub(crate) fn language_of(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or(path);
    match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "go" => "go",
        "java" => "java",
        "md" | "markdown" => "markdown",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" => "shell",
        "lock" => "lockfile",
        _ if name == "Cargo.lock" => "lockfile",
        _ => "other",
    }
}

/// Builds a classified file with BLAKE3 hash and UTF-8 check.
pub(crate) fn classify(path: &str, oid: &str, data: Vec<u8>) -> SourceFile {
    let utf8 = std::str::from_utf8(&data).ok().map(str::to_owned);
    let is_binary = utf8.is_none() || data.contains(&0);
    let (encoding, lines) = match &utf8 {
        Some(text) if !is_binary => ("utf-8".to_owned(), text.lines().count().max(1)),
        _ => ("binary".to_owned(), 0),
    };
    SourceFile {
        path: path.to_owned(),
        oid: oid.to_owned(),
        size: data.len(),
        hash: blake3::hash(&data).to_hex().to_string(),
        language: language_of(path).to_owned(),
        encoding,
        lines,
        data,
    }
}

impl SourceFile {
    /// UTF-8 text, only for text files.
    pub(crate) fn text(&self) -> Option<String> {
        if self.encoding == "binary" {
            None
        } else {
            std::str::from_utf8(&self.data).ok().map(str::to_owned)
        }
    }

    /// True when the file is text/plain and therefore never uploaded as a binary part.
    pub(crate) fn is_text(&self) -> bool {
        self.encoding != "binary"
    }
}
