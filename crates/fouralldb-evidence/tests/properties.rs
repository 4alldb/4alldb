// SPDX-License-Identifier: AGPL-3.0-only
//! Properties of the Merkle log for sizes and positions nobody listed by hand (ADR-0035).
#![allow(missing_docs, clippy::unwrap_used)]

use fouralldb_evidence::merkle::{
    MemNodes, append, consistency_proof, inclusion_path, leaf_hash, root, verify_consistency,
    verify_inclusion,
};
use proptest::prelude::*;

fn build(n: u64, salt: u64) -> MemNodes {
    let mut m = MemNodes::default();
    for i in 0..n {
        append(&mut m, i, leaf_hash(&(i ^ salt).to_le_bytes()));
    }
    m
}

proptest! {
    // @id TEST-PROP-evd-001 @fr FR-113 @type PROPERTY
    #[test]
    fn every_inclusion_path_verifies_and_no_flipped_bit_does(n in 1u64..400, salt in any::<u64>(), at in any::<u64>(), bit in 0usize..256) {
        let m = build(n, salt);
        let i = at % n;
        let r = root(&m, n).unwrap();
        let leaf = leaf_hash(&(i ^ salt).to_le_bytes());
        let path = inclusion_path(&m, i, n).unwrap();
        prop_assert!(verify_inclusion(&leaf, i, n, &path, &r));
        if !path.is_empty() {
            let mut bad = path.clone();
            let k = bit % bad.len();
            bad[k][bit / 8 % 32] ^= 1 << (bit % 8);
            prop_assert!(!verify_inclusion(&leaf, i, n, &bad, &r));
        }
        let mut other = r;
        other[bit / 8 % 32] ^= 1 << (bit % 8);
        prop_assert!(!verify_inclusion(&leaf, i, n, &path, &other));
    }

    // @id TEST-PROP-evd-002 @fr FR-113 @type PROPERTY
    #[test]
    fn a_log_that_only_grew_is_consistent_and_one_that_was_rewritten_is_not(a in 1u64..200, extra in 0u64..200, salt in any::<u64>()) {
        let b = a + extra;
        let m = build(b, salt);
        let (ra, rb) = (root(&m, a).unwrap(), root(&m, b).unwrap());
        let p = consistency_proof(&m, a, b).unwrap();
        prop_assert!(verify_consistency(a, b, &ra, &rb, &p));
        if extra > 0 {
            let forged = build(b, salt ^ 1);
            let rf = root(&forged, b).unwrap();
            prop_assert!(!verify_consistency(a, b, &ra, &rf, &p));
        }
    }
}
