// SPDX-License-Identifier: AGPL-3.0-only
//! Append-only Merkle tree in the shape of RFC 6962 / RFC 9162 over BLAKE3 (ADR-0035).
//!
//! Nodes are addressed `(level, index)`: the root of the perfect subtree of `2^level` leaves
//! that starts at leaf `index << level`. A store that keeps those nodes answers every proof.

use crate::Hash;
use std::collections::HashMap;

/// `BLAKE3(0x00 || payload)`.
#[must_use]
pub fn leaf_hash(payload: &[u8]) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(&[0]);
    h.update(payload);
    *h.finalize().as_bytes()
}

/// `BLAKE3(0x01 || left || right)`.
#[must_use]
pub fn node_hash(l: &Hash, r: &Hash) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(&[1]);
    h.update(l);
    h.update(r);
    *h.finalize().as_bytes()
}

/// Read access to the perfect subtree roots of a tree.
pub trait Nodes {
    /// The node `(level, index)`, if the tree holds it.
    fn node(&self, level: u8, index: u64) -> Option<Hash>;
}

/// A store the log can write to.
pub trait NodesMut: Nodes {
    /// Stores a node.
    fn put(&mut self, level: u8, index: u64, h: Hash);
}

/// Nodes in memory (tests, verifiers, small logs).
#[derive(Default, Debug, Clone)]
pub struct MemNodes(HashMap<(u8, u64), Hash>);

impl Nodes for MemNodes {
    fn node(&self, level: u8, index: u64) -> Option<Hash> {
        self.0.get(&(level, index)).copied()
    }
}

impl NodesMut for MemNodes {
    fn put(&mut self, level: u8, index: u64, h: Hash) {
        self.0.insert((level, index), h);
    }
}

/// Appends the leaf `size` (the tree then has `size + 1` leaves): stores the leaf and every
/// perfect node it completes. O(log n) writes.
pub fn append(store: &mut impl NodesMut, size: u64, leaf: Hash) {
    store.put(0, size, leaf);
    let (mut level, mut index, mut h) = (0u8, size, leaf);
    while index & 1 == 1 {
        let Some(left) = store.node(level, index - 1) else {
            return;
        };
        h = node_hash(&left, &h);
        level += 1;
        index >>= 1;
        store.put(level, index, h);
    }
}

fn largest_pow2_below(n: u64) -> u64 {
    debug_assert!(n > 1);
    1 << (63 - (n - 1).leading_zeros())
}

/// Root of the leaves `[start, start + n)`, where `start` is a multiple of the largest power of
/// two the split uses (always true for the ranges of the RFC recursion). `None` if a node is
/// missing.
fn range_root(nodes: &dyn Nodes, start: u64, n: u64) -> Option<Hash> {
    if n.is_power_of_two() {
        let level = n.trailing_zeros() as u8;
        return nodes.node(level, start >> level);
    }
    let k = largest_pow2_below(n);
    Some(node_hash(
        &range_root(nodes, start, k)?,
        &range_root(nodes, start + k, n - k)?,
    ))
}

/// The root of the first `size` leaves (`None` for an empty tree or a missing node).
#[must_use]
pub fn root(nodes: &dyn Nodes, size: u64) -> Option<Hash> {
    (size > 0).then(|| range_root(nodes, 0, size)).flatten()
}

/// The audit path of leaf `m` in the tree of the first `n` leaves (RFC 9162 §2.1.3.1).
#[must_use]
pub fn inclusion_path(nodes: &dyn Nodes, m: u64, n: u64) -> Option<Vec<Hash>> {
    if m >= n {
        return None;
    }
    let mut path = Vec::new();
    let (mut start, mut m, mut n) = (0u64, m, n);
    // Top-down: record the sibling subtree at each split, deepest last, then reverse.
    while n > 1 {
        let k = largest_pow2_below(n);
        if m < k {
            path.push(range_root(nodes, start + k, n - k)?);
            n = k;
        } else {
            path.push(range_root(nodes, start, k)?);
            start += k;
            m -= k;
            n -= k;
        }
    }
    path.reverse();
    Some(path)
}

/// Checks an audit path (RFC 9162 §2.1.3.2).
#[must_use]
pub fn verify_inclusion(leaf: &Hash, m: u64, n: u64, path: &[Hash], root: &Hash) -> bool {
    if m >= n {
        return false;
    }
    let (mut f, mut s) = (m, n - 1);
    let mut r = *leaf;
    for p in path {
        if s == 0 {
            return false;
        }
        if f & 1 == 1 || f == s {
            r = node_hash(p, &r);
            while f & 1 == 0 && f != 0 {
                f >>= 1;
                s >>= 1;
            }
        } else {
            r = node_hash(&r, p);
        }
        f >>= 1;
        s >>= 1;
    }
    s == 0 && r == *root
}

/// The proof that the tree of `first` leaves is a prefix of the tree of `second` (RFC 9162
/// §2.1.4.1).
#[must_use]
pub fn consistency_proof(nodes: &dyn Nodes, first: u64, second: u64) -> Option<Vec<Hash>> {
    if first == 0 || first > second {
        return None;
    }
    if first == second {
        return Some(Vec::new());
    }
    let mut proof = Vec::new();
    let (mut m, mut n, mut start) = (first, second, 0u64);
    let mut complete = true;
    // SUBPROOF(m, D[start..start+n], b), iterated: the left subtree is reused while m <= k.
    loop {
        if m == n {
            if !complete {
                proof.push(range_root(nodes, start, n)?);
            }
            break;
        }
        let k = largest_pow2_below(n);
        if m <= k {
            proof.push(range_root(nodes, start + k, n - k)?);
            n = k;
        } else {
            proof.push(range_root(nodes, start, k)?);
            start += k;
            m -= k;
            n -= k;
            complete = false;
        }
    }
    proof.reverse();
    Some(proof)
}

/// Checks a consistency proof (RFC 9162 §2.1.4.2).
#[must_use]
pub fn verify_consistency(
    first: u64,
    second: u64,
    first_root: &Hash,
    second_root: &Hash,
    proof: &[Hash],
) -> bool {
    if first == 0 || first > second {
        return false;
    }
    if first == second {
        return proof.is_empty() && first_root == second_root;
    }
    let mut proof: Vec<Hash> = proof.to_vec();
    if first.is_power_of_two() {
        proof.insert(0, *first_root);
    }
    let Some(&seed) = proof.first() else {
        return false;
    };
    let (mut f, mut s) = (first - 1, second - 1);
    while f & 1 == 1 {
        f >>= 1;
        s >>= 1;
    }
    let (mut fr, mut sr) = (seed, seed);
    for c in &proof[1..] {
        if s == 0 {
            return false;
        }
        if f & 1 == 1 || f == s {
            fr = node_hash(c, &fr);
            sr = node_hash(c, &sr);
            while f & 1 == 0 && f != 0 {
                f >>= 1;
                s >>= 1;
            }
        } else {
            sr = node_hash(&sr, c);
        }
        f >>= 1;
        s >>= 1;
    }
    fr == *first_root && sr == *second_root && s == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn tree(n: u64) -> (MemNodes, Vec<Hash>) {
        let mut m = MemNodes::default();
        let leaves: Vec<Hash> = (0..n).map(|i| leaf_hash(&i.to_be_bytes())).collect();
        for (i, l) in leaves.iter().enumerate() {
            append(&mut m, i as u64, *l);
        }
        (m, leaves)
    }

    /// The RFC recursion over a plain slice: the oracle the stored nodes must agree with.
    fn mth(leaves: &[Hash]) -> Hash {
        match leaves.len() {
            1 => leaves[0],
            n => {
                let k = largest_pow2_below(n as u64) as usize;
                node_hash(&mth(&leaves[..k]), &mth(&leaves[k..]))
            }
        }
    }

    // @id TEST-UNIT-evd-010 @fr FR-113 @type UNIT
    #[test]
    fn the_stored_nodes_give_the_root_of_the_rfc_recursion_for_every_size() {
        let (m, leaves) = tree(70);
        for n in 1..=70u64 {
            assert_eq!(root(&m, n), Some(mth(&leaves[..n as usize])), "n={n}");
        }
        assert_eq!(root(&m, 0), None);
    }

    // @id TEST-UNIT-evd-011 @fr FR-113 @type UNIT
    #[test]
    fn every_leaf_of_every_tree_up_to_70_has_a_valid_inclusion_path() {
        let (m, leaves) = tree(70);
        for n in 1..=70u64 {
            let r = root(&m, n).unwrap();
            for i in 0..n {
                let p = inclusion_path(&m, i, n).unwrap();
                assert!(
                    verify_inclusion(&leaves[i as usize], i, n, &p, &r),
                    "i={i} n={n}"
                );
            }
        }
    }

    // @id TEST-UNIT-evd-012 @fr FR-113 @type UNIT
    #[test]
    fn an_inclusion_path_fails_for_a_wrong_leaf_index_size_root_or_path() {
        let (m, leaves) = tree(13);
        let r = root(&m, 13).unwrap();
        let p = inclusion_path(&m, 5, 13).unwrap();
        assert!(verify_inclusion(&leaves[5], 5, 13, &p, &r));
        assert!(!verify_inclusion(&leaves[6], 5, 13, &p, &r), "wrong leaf");
        assert!(!verify_inclusion(&leaves[5], 4, 13, &p, &r), "wrong index");
        // The size is bound by the signed checkpoint, not by the path: a root of 13 leaves
        // verifies the same path for any size with the same shape. A smaller size fails:
        assert!(
            !verify_inclusion(&leaves[5], 5, 6, &p, &r),
            "too small a tree"
        );
        assert!(
            !verify_inclusion(&leaves[5], 13, 13, &p, &r),
            "index out of range"
        );
        let mut bad = p.clone();
        bad[0][0] ^= 1;
        assert!(!verify_inclusion(&leaves[5], 5, 13, &bad, &r), "one bit");
        assert!(
            !verify_inclusion(&leaves[5], 5, 13, &p[1..], &r),
            "short path"
        );
        let mut long = p.clone();
        long.push([0; 32]);
        assert!(!verify_inclusion(&leaves[5], 5, 13, &long, &r), "long path");
        let mut other = r;
        other[31] ^= 1;
        assert!(
            !verify_inclusion(&leaves[5], 5, 13, &p, &other),
            "wrong root"
        );
    }

    // @id TEST-UNIT-evd-013 @fr FR-113 @type UNIT
    #[test]
    fn every_pair_of_sizes_up_to_40_has_a_valid_consistency_proof() {
        let (m, _) = tree(40);
        for second in 1..=40u64 {
            let sr = root(&m, second).unwrap();
            for first in 1..=second {
                let fr = root(&m, first).unwrap();
                let p = consistency_proof(&m, first, second).unwrap();
                assert!(
                    verify_consistency(first, second, &fr, &sr, &p),
                    "{first}->{second}"
                );
            }
        }
    }

    // @id TEST-UNIT-evd-014 @fr FR-113 @type UNIT
    #[test]
    fn a_rewritten_history_fails_the_consistency_check() {
        let (m, _) = tree(21);
        let mut forged = MemNodes::default();
        for i in 0..21u64 {
            // The same log, except leaf 3.
            let payload = if i == 3 { 99u64 } else { i };
            append(&mut forged, i, leaf_hash(&payload.to_be_bytes()));
        }
        let old_root = root(&m, 8).unwrap();
        let new_root = root(&forged, 21).unwrap();
        let p = consistency_proof(&forged, 8, 21).unwrap();
        assert!(!verify_consistency(8, 21, &old_root, &new_root, &p));
        let (honest_new, honest_p) = (root(&m, 21).unwrap(), consistency_proof(&m, 8, 21).unwrap());
        assert!(verify_consistency(8, 21, &old_root, &honest_new, &honest_p));
        let mut flipped = honest_p.clone();
        flipped[0][0] ^= 1;
        assert!(!verify_consistency(8, 21, &old_root, &honest_new, &flipped));
        assert!(
            !verify_consistency(9, 21, &old_root, &honest_new, &honest_p),
            "wrong first size"
        );
    }

    // @id TEST-UNIT-evd-015 @fr FR-113 @type UNIT
    #[test]
    fn leaf_and_node_hashes_use_separate_domains() {
        let a = leaf_hash(b"x");
        let b = leaf_hash(b"y");
        let mut joined = a.to_vec();
        joined.extend_from_slice(&b);
        assert_ne!(
            node_hash(&a, &b),
            leaf_hash(&joined),
            "no second preimage by relabelling"
        );
        assert_eq!(
            crate::hex(&leaf_hash(b"")),
            "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"
        );
    }
}
