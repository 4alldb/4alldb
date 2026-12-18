// SPDX-License-Identifier: AGPL-3.0-only
//! Codebase findings: markers, unsafe/unwrap/env/ignored tests and secret positions (FR-131).
//!
//! Secrets are reported only by position and kind; the value is never copied anywhere.

/// One finding in a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    /// Kind: todo, fixme, hack, unsafe, unwrap, env, ignored_test, secret.
    pub kind: &'static str,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
}

fn has_word(line: &str, word: &str) -> bool {
    let bytes = line.as_bytes();
    let w = word.as_bytes();
    if w.is_empty() || bytes.len() < w.len() {
        return false;
    }
    for i in 0..=bytes.len() - w.len() {
        if &bytes[i..i + w.len()] == w {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after = i + w.len();
            let after_ok = after == bytes.len()
                || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

fn looks_secret(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("begin") && lower.contains("private key") {
        return true;
    }
    if line.contains("AKIA") && line.len() >= 20 {
        return true;
    }
    let credential_word = [
        "password",
        "passwd",
        "senha",
        "secret",
        "token",
        "api_key",
        "apikey",
        "credential",
    ]
    .iter()
    .any(|w| lower.contains(w));
    if !credential_word {
        return false;
    }
    let has_assign = line.contains('=') || line.contains(':');
    let quoted = line.contains('"') || line.contains('\'');
    let long_value = line.split(['"', '\'']).nth(1).is_some_and(|v| v.len() >= 8);
    has_assign && quoted && long_value
}

/// Scans a source file and returns findings; values are never returned.
pub(crate) fn scan(text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let lower = line.to_ascii_lowercase();
        if lower.contains("todo") && (has_word(line, "TODO") || has_word(line, "todo")) {
            out.push(Finding {
                kind: "todo",
                line: line_no,
                column: line.find("TODO").or_else(|| line.find("todo")).unwrap_or(0) + 1,
            });
        }
        if has_word(line, "FIXME") || has_word(line, "fixme") {
            out.push(Finding {
                kind: "fixme",
                line: line_no,
                column: line
                    .find("FIXME")
                    .or_else(|| line.find("fixme"))
                    .unwrap_or(0)
                    + 1,
            });
        }
        if has_word(line, "HACK") || has_word(line, "hack") {
            out.push(Finding {
                kind: "hack",
                line: line_no,
                column: line.find("HACK").or_else(|| line.find("hack")).unwrap_or(0) + 1,
            });
        }
        if has_word(line, "unsafe") {
            out.push(Finding {
                kind: "unsafe",
                line: line_no,
                column: line.find("unsafe").unwrap_or(0) + 1,
            });
        }
        if let Some(at) = line.find(".unwrap(") {
            out.push(Finding {
                kind: "unwrap",
                line: line_no,
                column: at + 1,
            });
        }
        let env = [
            "std::env::var",
            "os.environ",
            "os.getenv",
            "process.env",
            "System.getenv",
        ]
        .iter()
        .find_map(|p| line.find(p));
        if let Some(at) = env {
            out.push(Finding {
                kind: "env",
                line: line_no,
                column: at + 1,
            });
        }
        let ignored = [
            "#[ignore]",
            "@pytest.mark.skip",
            "it.skip(",
            "test.skip(",
            "t.Skip(",
        ]
        .iter()
        .find_map(|p| line.find(p));
        if let Some(at) = ignored {
            out.push(Finding {
                kind: "ignored_test",
                line: line_no,
                column: at + 1,
            });
        }
        if looks_secret(line) {
            out.push(Finding {
                kind: "secret",
                line: line_no,
                column: 1,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        missing_docs,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    // @id TEST-UNIT-codebase-thinking-001 @fr FR-131 @type UNIT
    #[test]
    fn findings_report_markers_and_secret_positions_without_values() {
        let src = "// TODO: fix\nconst PASSWORD: &str = \"super-secret-value-123\";\nfn x() { y.unwrap(); }\n#[ignore]\nfn slow() {}\n";
        let f = scan(src);
        let kinds: Vec<&str> = f.iter().map(|x| x.kind).collect();
        assert!(kinds.contains(&"todo"));
        assert!(kinds.contains(&"secret"));
        assert!(kinds.contains(&"unwrap"));
        assert!(kinds.contains(&"ignored_test"));
        for finding in &f {
            assert!(!format!("{finding:?}").contains("super-secret-value-123"));
        }
        let secret = f.iter().find(|x| x.kind == "secret").unwrap();
        assert_eq!((secret.line, secret.column), (2, 1));
    }
}
