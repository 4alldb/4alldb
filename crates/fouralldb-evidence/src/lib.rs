// SPDX-License-Identifier: AGPL-3.0-only
//! Verifiable evidence (ADR-0034, ADR-0035): a deterministic commitment of a record, an
//! append-only Merkle log over BLAKE3, signed checkpoints and an offline verifier. It knows
//! nothing of the database, the server or the network, so the same code runs in the server, the
//! CLI and WebAssembly.

pub mod b64;
pub mod bundle;
pub mod canon;
pub mod checkpoint;
pub mod merkle;

/// Version of every format written by this crate.
pub const FORMAT_VERSION: u32 = 1;

/// A BLAKE3-256 hash.
pub type Hash = [u8; 32];

/// Lower-case hexadecimal of a hash.
#[must_use]
pub fn hex(h: &[u8]) -> String {
    h.iter()
        .fold(String::with_capacity(h.len() * 2), |mut s, b| {
            s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            s.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
            s
        })
}

/// Parses a 64-character hexadecimal hash.
#[must_use]
pub fn unhex(s: &str) -> Option<Hash> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, pair) in b.chunks(2).enumerate() {
        out[i] = nib(pair[0])? << 4 | nib(pair[1])?;
    }
    Some(out)
}
