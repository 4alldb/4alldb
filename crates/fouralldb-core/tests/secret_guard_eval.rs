// SPDX-License-Identifier: AGPL-3.0-only
//! Gate G-F1a of the secret guard (ADR-0042, FR-106): recall on synthetic credentials, false
//! positives on ordinary text from this repository, and cost per value.
#![allow(clippy::unwrap_used, missing_docs)]

use fouralldb_core::secrets::{Signal, value_signal};
use std::time::Instant;

/// Deterministic xorshift, so a failure names the same value on every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick(&mut self, set: &[u8], n: usize) -> String {
        (0..n)
            .map(|_| set[(self.next() % set.len() as u64) as usize] as char)
            .collect()
    }
}

const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const UPNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const HEX: &[u8] = b"0123456789abcdef";
const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn luhn_card(r: &mut Rng) -> String {
    let mut d: Vec<u32> = std::iter::once(4)
        .chain((0..14).map(|_| (r.next() % 10) as u32))
        .collect();
    let sum: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &x)| {
            if i % 2 == 0 {
                if x * 2 > 9 { x * 2 - 9 } else { x * 2 }
            } else {
                x
            }
        })
        .sum();
    d.push((10 - sum % 10) % 10);
    d.iter()
        .map(|x| char::from_digit(*x, 10).unwrap())
        .collect()
}

/// Synthetic credentials by format, each assembled from a prefix and random text.
fn credentials(r: &mut Rng) -> Vec<(&'static str, String, Signal)> {
    let mut v = Vec::new();
    for _ in 0..200 {
        let f = Signal::Format;
        v.push(("aws", format!("{}{}", "AKIA", r.pick(UPNUM, 16)), f));
        v.push(("github", format!("{}{}", "ghp_", r.pick(ALNUM, 36)), f));
        v.push((
            "github-pat",
            format!("{}{}", "github_pat_", r.pick(ALNUM, 40)),
            f,
        ));
        v.push((
            "slack",
            format!(
                "{}-{}-{}",
                "xoxb",
                r.pick(b"0123456789", 12),
                r.pick(ALNUM, 24)
            ),
            f,
        ));
        v.push(("stripe", format!("{}{}", "sk_live_", r.pick(ALNUM, 24)), f));
        v.push(("google", format!("{}{}", "AIza", r.pick(B64URL, 35)), f));
        v.push(("gitlab", format!("{}{}", "glpat-", r.pick(ALNUM, 20)), f));
        v.push((
            "jwt",
            format!(
                "eyJ{}.{}.{}",
                r.pick(B64URL, 30),
                r.pick(B64URL, 40),
                r.pick(B64URL, 43)
            ),
            f,
        ));
        v.push((
            "pem",
            format!(
                "-----BEGIN {}PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
                "",
                r.pick(B64, 64)
            ),
            f,
        ));
        v.push((
            "bearer",
            format!("Authorization: Bearer {}", r.pick(B64URL, 32)),
            f,
        ));
        v.push((
            "url",
            format!(
                "https://u{}:{}@host.example/x",
                r.pick(HEX, 4),
                r.pick(ALNUM, 10)
            ),
            f,
        ));
        v.push((
            "conn",
            format!("Host=db;Username=app;Password={};", r.pick(ALNUM, 12)),
            f,
        ));
        v.push((
            "4adb",
            format!("4adb_{}_{}", r.pick(HEX, 32), r.pick(ALNUM, 32)),
            f,
        ));
        v.push((
            "argon2",
            format!(
                "$argon2id$v=19$m=19456,t=2,p=1${}${}",
                r.pick(B64, 22),
                r.pick(B64, 43)
            ),
            f,
        ));
        v.push(("bcrypt", format!("$2b$12${}", r.pick(B64, 53)), f));
        v.push(("card", luhn_card(r), Signal::Card));
        let n = 20 + (r.next() % 21) as usize;
        v.push(("random", r.pick(ALNUM, n), Signal::Entropy));
        v.push(("hex", r.pick(HEX, 64), Signal::Entropy));
    }
    v
}

/// Ordinary text: every non-empty line of the guides and every note and query of the search sets.
fn ordinary() -> Vec<String> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let mut out = Vec::new();
    for g in ["4ql-reference.md", "operations.md", "agents.md"] {
        let t = std::fs::read_to_string(format!("{root}/docs/guide/{g}")).unwrap();
        out.extend(
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_owned),
        );
    }
    for d in ["search_eval_pt.json", "hybrid_eval.json", "embed_eval.json"] {
        let v: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(format!("{}/tests/data/{d}", env!("CARGO_MANIFEST_DIR")))
                .unwrap(),
        )
        .unwrap();
        fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::String(s) => out.push(s.clone()),
                serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
                serde_json::Value::Object(m) => m.values().for_each(|x| strings(x, out)),
                _ => {}
            }
        }
        strings(&v, &mut out);
    }
    out
}

// @id TEST-EVAL-sec-001 @fr FR-106 @type EVAL
#[test]
fn every_synthetic_credential_is_caught_by_the_expected_signal() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut missed = Vec::new();
    let all = credentials(&mut r);
    for (kind, v, want) in &all {
        if value_signal(v) != Some(*want) {
            missed.push(format!("{kind}: {v} -> {:?}", value_signal(v)));
        }
    }
    let entropy_total = all.iter().filter(|c| c.2 == Signal::Entropy).count();
    let entropy_missed = missed
        .iter()
        .filter(|m| m.starts_with("random") || m.starts_with("hex"))
        .count();
    let other_missed: Vec<_> = missed
        .iter()
        .filter(|m| !(m.starts_with("random") || m.starts_with("hex")))
        .collect();
    assert!(
        other_missed.is_empty(),
        "S2/S4 must be 100%: {other_missed:#?}"
    );
    assert!(
        entropy_missed * 100 <= entropy_total,
        "S3 below 99%: {entropy_missed}/{entropy_total}: {missed:#?}"
    );
}

// @id TEST-EVAL-sec-002 @fr FR-106 @type EVAL
#[test]
fn ordinary_text_and_record_ids_are_almost_never_flagged() {
    let text = ordinary();
    let flagged: Vec<_> = text.iter().filter(|l| value_signal(l).is_some()).collect();
    eprintln!(
        "{} of {} ordinary lines flagged: {flagged:?}",
        flagged.len(),
        text.len()
    );
    assert!(text.len() > 500, "corpus too small: {}", text.len());
    assert!(
        flagged.len() * 200 <= text.len(),
        "{} of {} lines flagged: {flagged:#?}",
        flagged.len(),
        text.len()
    );
    let mut r = Rng(42);
    for _ in 0..2000 {
        let id =
            uuid::Uuid::from_u128(u128::from(r.next()) << 64 | u128::from(r.next())).to_string();
        assert_eq!(value_signal(&id), None, "{id}");
    }
}

// @id TEST-PERF-sec-003 @fr FR-106 @type PERF
#[test]
fn a_short_value_costs_under_a_microsecond_in_release() {
    let text = ordinary();
    let short: Vec<&String> = text.iter().filter(|l| l.len() <= 64).collect();
    let rounds = 20;
    let t = Instant::now();
    let mut hits = 0;
    for _ in 0..rounds {
        for v in &short {
            hits += usize::from(value_signal(v).is_some());
        }
    }
    let per = t.elapsed().as_nanos() / (rounds * short.len()) as u128;
    eprintln!(
        "{per} ns per short value ({} values, {hits} hits)",
        short.len()
    );
    if !cfg!(debug_assertions) {
        assert!(per < 1000, "{per} ns per value");
    }
}
