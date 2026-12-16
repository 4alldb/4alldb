// SPDX-License-Identifier: AGPL-3.0-only
//! FR-15: stored vectors are only comparable while the model gives the same bytes, so a faster
//! embedding must not move a single bit.
#![allow(missing_docs, clippy::unwrap_used)]

use fouralldb_core::embed::EmbeddingModel;

const TEXTS: [&str; 7] = [
    "palavra palavra palavra",
    "The quick brown fox jumps over the lazy dog, twice: HTTPServer v2!",
    "Ação rápida em São Paulo — não é só isso, é também coração.",
    "Ｆｕｌｌｗｉｄｔｈ ﬁ ligature and e\u{301} decomposed",
    "Привет мир, 東京 and Ελλάδα mixed with English",
    "\t\u{1} ... !!! ???",
    "",
];

fn digest(m: &EmbeddingModel) -> String {
    let mut h = blake3::Hasher::new();
    for t in TEXTS {
        for x in m.embed(t) {
            h.update(&x.to_le_bytes());
        }
    }
    h.finalize().to_hex()[..16].to_owned()
}

// @id TEST-UNIT-emb-090 @fr FR-15 @type UNIT
#[test]
fn embeddings_are_bit_for_bit_the_ones_already_stored() {
    let got = (
        digest(&EmbeddingModel::builtin()),
        digest(&EmbeddingModel::hashing()),
    );
    assert_eq!(
        (got.0.as_str(), got.1.as_str()),
        ("7e07a7f077006bda", "e628f7049949d181")
    );
}
