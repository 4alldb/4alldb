// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldb verify <bundle.json|-> --key <file|base64>`: checks an evidence bundle offline
//! (ADR-0034). It never connects: the key is one the reader already trusts.

use fouralldb_core::i18n::{Lang, t};
use fouralldb_evidence::b64;
use fouralldb_evidence::bundle::{self, BundleError};
use fouralldb_evidence::checkpoint::VerifyError;
use serde_json::json;
use std::io::Read;
use std::process::ExitCode;

/// Stable name of why a bundle failed, for scripts and agents.
fn error_code(e: &BundleError) -> &'static str {
    match e {
        BundleError::Format => "format",
        BundleError::Checkpoint(VerifyError::Unsupported) => "checkpoint-unsupported",
        BundleError::Checkpoint(VerifyError::Key) => "checkpoint-key",
        BundleError::Checkpoint(VerifyError::Malformed) => "checkpoint-malformed",
        BundleError::Checkpoint(VerifyError::Signature) => "checkpoint-signature",
        BundleError::Snapshot => "snapshot",
        BundleError::Proof(_) => "proof",
        BundleError::Witness(_) => "witness",
    }
}

/// The key: a file holding it in base64, or the base64 text itself.
fn read_key(arg: &str) -> Result<Vec<u8>, String> {
    let text = match std::fs::read_to_string(arg) {
        Ok(t) => t,
        Err(_) => arg.to_owned(),
    };
    b64::decode(text.trim()).ok_or_else(|| "--key is not base64".to_owned())
}

fn read_bundle(path: &str) -> Result<String, String> {
    let mut text = String::new();
    let read = if path == "-" {
        std::io::stdin().read_to_string(&mut text)
    } else {
        std::fs::File::open(path).and_then(|mut f| f.read_to_string(&mut text))
    };
    read.map(|_| text).map_err(|e| format!("{path}: {e}"))
}

/// Runs the command. Exit codes: 0 verified, 1 refused, 2 usage.
pub fn run(args: &[String], lang: Lang) -> ExitCode {
    let (mut path, mut key, mut json_out, mut it) = (None, None, false, args.iter());
    while let Some(a) = it.next() {
        match a.as_str() {
            "--key" => key = it.next().cloned(),
            "--json" => json_out = true,
            "--lang" => {
                it.next();
            }
            p if path.is_none() => path = Some(p.to_owned()),
            other => return usage(lang, format!("unexpected {other}")),
        }
    }
    let (Some(path), Some(key)) = (path, key) else {
        return usage(lang, "a bundle file (or -) and --key are needed".into());
    };
    let key = match read_key(&key) {
        Ok(k) => k,
        Err(e) => return usage(lang, e),
    };
    let text = match read_bundle(&path) {
        Ok(t) => t,
        Err(e) => return usage(lang, e),
    };
    let outcome = bundle::parse(&text, bundle::MAX_BUNDLE_BYTES)
        .and_then(|b| bundle::verify(&b, &key).map(|r| (b.snapshot.tree_size, r)));
    match outcome {
        Ok((size, r)) => {
            if json_out {
                println!(
                    "{}",
                    json!({"verified": true, "records": r.records, "payloads": r.payloads, "level": r.level, "scope": r.scope, "tree_size": size})
                );
            } else {
                println!(
                    "{}",
                    t(
                        lang,
                        "cli.verify_ok",
                        &[
                            ("records", r.records.to_string()),
                            ("payloads", r.payloads.to_string()),
                            ("level", r.level),
                            ("scope", r.scope),
                            ("size", size.to_string()),
                        ]
                    )
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            let code = error_code(&e);
            if json_out {
                println!("{}", json!({"verified": false, "error": code}));
            } else {
                println!(
                    "{}",
                    t(lang, "cli.verify_failed", &[("code", code.to_owned())])
                );
            }
            ExitCode::from(1)
        }
    }
}

fn usage(lang: Lang, detail: String) -> ExitCode {
    eprintln!(
        "{}\n{}",
        t(lang, "cli.bad_option", &[("detail", detail)]),
        t(lang, "cli.verify_usage", &[])
    );
    ExitCode::from(2)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // @id TEST-UNIT-evd-050 @fr FR-113 @type UNIT
    #[test]
    fn every_failure_has_its_own_stable_code() {
        let all = [
            error_code(&BundleError::Format),
            error_code(&BundleError::Checkpoint(VerifyError::Unsupported)),
            error_code(&BundleError::Checkpoint(VerifyError::Key)),
            error_code(&BundleError::Checkpoint(VerifyError::Malformed)),
            error_code(&BundleError::Checkpoint(VerifyError::Signature)),
            error_code(&BundleError::Snapshot),
            error_code(&BundleError::Proof(3)),
            error_code(&BundleError::Witness(3)),
        ];
        let mut sorted = all.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len());
    }

    // @id TEST-UNIT-evd-051 @fr FR-113 @type UNIT
    #[test]
    fn a_key_is_read_from_a_file_or_from_the_argument_and_refused_if_not_base64() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("k");
        std::fs::write(&f, "Zm9v\n").unwrap();
        assert_eq!(read_key(f.to_str().unwrap()).unwrap(), b"foo");
        assert_eq!(read_key("Zm9v").unwrap(), b"foo");
        assert!(read_key("not base64!").is_err());
    }
}
