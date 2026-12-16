// SPDX-License-Identifier: AGPL-3.0-only
//! Proof bundles (ADR-0034) and their offline verification. A bundle proves what its `level` and
//! `scope` say and nothing more: that records existed in a signed log, and, with a witness, what
//! they contained.

use crate::canon::{RecordParts, canonical_json, record_hash};
use crate::checkpoint::{Checkpoint, VerifyError};
use crate::merkle::{leaf_hash, verify_inclusion};
use crate::{Hash, hex, unhex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Largest bundle text the parser reads, whatever the caller asks.
pub const MAX_BUNDLE_BYTES: usize = 16 << 20;
/// Most proofs one bundle carries.
pub const MAX_PROOFS: usize = 1000;

/// What a record's proof discloses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Witness {
    /// `_created`.
    pub created: String,
    /// `_updated`.
    pub updated: String,
    /// The user document.
    pub doc: Value,
    /// The note, NFC.
    pub note: String,
    /// The owned graph (see `canon::graph_value`).
    pub graph: Value,
    /// BLAKE3 of the binary, hexadecimal.
    pub binary_hash: Option<String>,
    /// The `_binary` object.
    pub binary_meta: Option<Value>,
}

/// One record's proof of inclusion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordProof {
    /// Collection name.
    pub collection: String,
    /// Record ID.
    pub id: String,
    /// `_version` at the leaf.
    pub version: u64,
    /// The record hash the leaf commits to.
    pub record_hash: String,
    /// Position of the leaf.
    pub leaf_index: u64,
    /// Audit path, hexadecimal, leaf to root.
    pub path: Vec<String>,
    /// The content, when the bundle was asked to disclose it.
    pub witness: Option<Witness>,
}

/// The log state a bundle is checked against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// Leaves covered.
    pub tree_size: u64,
    /// Root, hexadecimal.
    pub root: String,
    /// The signed checkpoint of this root.
    pub checkpoint: Checkpoint,
}

/// A proof bundle of kind `record`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    /// Bundle format version.
    pub version: u32,
    /// `record`, or `absence` for the tombstone of a deleted record.
    pub kind: String,
    /// `L1`: inclusion and integrity.
    pub level: String,
    /// `hash` or `payload` for `record`; `tombstone` for `absence`.
    pub scope: String,
    /// Database of the log.
    pub database: String,
    /// The signed state.
    pub snapshot: Snapshot,
    /// One proof per record.
    pub proofs: Vec<RecordProof>,
    /// The insight itself, for a bundle of kind `insight` (ADR-0043).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insight: Option<Value>,
}

/// Why a bundle was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    /// Not JSON, oversized, duplicate keys, unknown fields or an unsupported version or kind.
    Format,
    /// The checkpoint failed its checks.
    Checkpoint(VerifyError),
    /// The snapshot disagrees with its checkpoint.
    Snapshot,
    /// Proof `n` (from 0) does not lead to the root.
    Proof(usize),
    /// Witness of proof `n` does not hash to its record hash, or `scope` and witnesses disagree.
    Witness(usize),
}

/// What a verified bundle established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Records proved to be in the log.
    pub records: usize,
    /// Of those, records whose content was recomputed from a witness.
    pub payloads: usize,
    /// `L1`.
    pub level: String,
    /// `hash` or `payload`.
    pub scope: String,
}

/// The bytes of a record's leaf: the event, in canonical JSON.
#[must_use]
pub fn leaf_payload(collection: &str, id: &str, version: u64, record_hash: &str) -> Vec<u8> {
    canonical_json(&json!({
        "type": "record", "collection": collection, "id": id, "version": version, "record_hash": record_hash,
    }))
    .unwrap_or_default()
}

/// The bytes of a tombstone leaf: the record existed, at this version and hash, and was deleted.
#[must_use]
pub fn tombstone_payload(
    collection: &str,
    id: &str,
    last_version: u64,
    last_hash: &str,
) -> Vec<u8> {
    canonical_json(&json!({
        "type": "tombstone", "collection": collection, "id": id, "last_version": last_version, "last_hash": last_hash,
    }))
    .unwrap_or_default()
}

/// The hash of an insight: its canonical JSON.
#[must_use]
pub fn insight_hash(insight: &Value) -> Hash {
    crate::canon::domain_hash(
        "4alldb/evidence/insight/v1",
        &canonical_json(insight).unwrap_or_default(),
    )
}

/// The bytes of an insight leaf: the engine reported this hash.
#[must_use]
pub fn insight_payload(collection: &str, id: &str, method_version: u64, hash: &str) -> Vec<u8> {
    canonical_json(&json!({
        "type": "insight", "collection": collection, "id": id, "method_version": method_version, "hash": hash,
    }))
    .unwrap_or_default()
}

/// JSON text parsed without silently dropping a repeated key.
struct NoDup(Value);

impl<'de> Deserialize<'de> for NoDup {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
                Ok(Value::Bool(b))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
                Ok(n.into())
            }
            fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
                Ok(n.into())
            }
            fn visit_f64<E: serde::de::Error>(self, n: f64) -> Result<Value, E> {
                serde_json::Number::from_f64(n)
                    .map(Value::Number)
                    .ok_or_else(|| E::custom("number"))
            }
            fn visit_str<E>(self, s: &str) -> Result<Value, E> {
                Ok(Value::String(s.to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut v = Vec::new();
                while let Some(NoDup(x)) = a.next_element()? {
                    v.push(x);
                }
                Ok(Value::Array(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut m = Map::new();
                while let Some((k, NoDup(v))) = a.next_entry::<String, NoDup>()? {
                    if m.insert(k, v).is_some() {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                }
                Ok(Value::Object(m))
            }
        }
        d.deserialize_any(V).map(NoDup)
    }
}

/// Parses a bundle: size-limited, no duplicate keys, no unknown fields.
///
/// # Errors
/// [`BundleError::Format`].
pub fn parse(text: &str, max_bytes: usize) -> Result<Bundle, BundleError> {
    if text.len() > max_bytes.min(MAX_BUNDLE_BYTES) {
        return Err(BundleError::Format);
    }
    let NoDup(v) = serde_json::from_str(text).map_err(|_| BundleError::Format)?;
    serde_json::from_value(v).map_err(|_| BundleError::Format)
}

fn witness_hash(p: &RecordProof, w: &Witness) -> Option<Hash> {
    let binary_hash = match &w.binary_hash {
        Some(h) => Some(unhex(h)?),
        None => None,
    };
    record_hash(&RecordParts {
        collection: &p.collection,
        id: &p.id,
        version: p.version,
        created: &w.created,
        updated: &w.updated,
        doc: &w.doc,
        note_nfc: &w.note,
        graph: &w.graph,
        binary_hash,
        binary_meta: w.binary_meta.as_ref(),
    })
    .ok()
}

/// Verifies a bundle against a public key the caller trusts. Offline: no I/O.
///
/// # Errors
/// [`BundleError`] naming the first check that failed.
pub fn verify(b: &Bundle, trusted_key: &[u8]) -> Result<Report, BundleError> {
    let absence = b.kind == "absence";
    let insight = b.kind == "insight";
    let (level, scopes): (&str, &[&str]) = if absence {
        ("L1", &["tombstone"])
    } else if insight {
        ("L2d", &["derived-committed"])
    } else {
        ("L1", &["hash", "payload"])
    };
    if b.version != 1
        || !(absence || insight || b.kind == "record")
        || b.level != level
        || !scopes.contains(&b.scope.as_str())
    {
        return Err(BundleError::Format);
    }
    if b.proofs.is_empty()
        || b.proofs.len() > MAX_PROOFS
        || ((absence || insight) && b.proofs.len() != 1)
        || insight != b.insight.is_some()
    {
        return Err(BundleError::Format);
    }
    let cp = &b.snapshot.checkpoint;
    cp.verify(trusted_key).map_err(BundleError::Checkpoint)?;
    let root = unhex(&b.snapshot.root).ok_or(BundleError::Snapshot)?;
    if cp.root_hash() != Some(root)
        || cp.tree_size != b.snapshot.tree_size
        || cp.database != b.database
    {
        return Err(BundleError::Snapshot);
    }
    let mut payloads = 0;
    for (n, p) in b.proofs.iter().enumerate() {
        if let Some(i) = &b.insight
            && hex(&insight_hash(i)) != p.record_hash
        {
            return Err(BundleError::Witness(n));
        }
        let payload = if insight {
            insight_payload(&p.collection, &p.id, p.version, &p.record_hash)
        } else if absence {
            tombstone_payload(&p.collection, &p.id, p.version, &p.record_hash)
        } else {
            leaf_payload(&p.collection, &p.id, p.version, &p.record_hash)
        };
        let leaf = leaf_hash(&payload);
        let path: Option<Vec<Hash>> = p.path.iter().map(|h| unhex(h)).collect();
        let path = path.ok_or(BundleError::Proof(n))?;
        if !verify_inclusion(&leaf, p.leaf_index, b.snapshot.tree_size, &path, &root) {
            return Err(BundleError::Proof(n));
        }
        match (&p.witness, b.scope.as_str()) {
            (None, "tombstone" | "derived-committed") => {}
            (Some(w), "payload") => {
                if witness_hash(p, w).map(|h| hex(&h)).as_deref() != Some(p.record_hash.as_str()) {
                    return Err(BundleError::Witness(n));
                }
                payloads += 1;
            }
            (None, "hash") => {}
            _ => return Err(BundleError::Witness(n)),
        }
    }
    Ok(Report {
        records: b.proofs.len(),
        payloads,
        level: b.level.clone(),
        scope: b.scope.clone(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::canon::graph_value;
    use crate::checkpoint::Signer;
    use crate::merkle::{MemNodes, append, inclusion_path, root};

    struct Fixture {
        signer: Signer,
        bundle: Bundle,
    }

    fn witness(i: u64) -> (Witness, String) {
        let w = Witness {
            created: "2026-12-15T00:00:00Z".into(),
            updated: "2026-12-15T00:00:00Z".into(),
            doc: json!({"n": i, "title": format!("livro {i}")}),
            note: format!("nota {i}"),
            graph: graph_value(vec![], vec![]),
            binary_hash: None,
            binary_meta: None,
        };
        let p = RecordProof {
            collection: "books".into(),
            id: format!("018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a{i:02}"),
            version: 1,
            record_hash: String::new(),
            leaf_index: 0,
            path: vec![],
            witness: None,
        };
        let h = hex(&witness_hash(&p, &w).unwrap());
        (w, h)
    }

    fn fixture(n: u64, pick: &[u64], scope: &str) -> Fixture {
        let signer = Signer::from_seed(&[5; 32]);
        let mut nodes = MemNodes::default();
        let mut entries = Vec::new();
        for i in 0..n {
            let (w, h) = witness(i);
            let id = format!("018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a{i:02}");
            append(&mut nodes, i, leaf_hash(&leaf_payload("books", &id, 1, &h)));
            entries.push((id, h, w));
        }
        let r = root(&nodes, n).unwrap();
        let cp = signer.sign("default", n, &r, "2026-12-15T00:00:00Z");
        let proofs = pick
            .iter()
            .map(|&i| {
                let (id, h, w) = entries[i as usize].clone();
                RecordProof {
                    collection: "books".into(),
                    id,
                    version: 1,
                    record_hash: h,
                    leaf_index: i,
                    path: inclusion_path(&nodes, i, n)
                        .unwrap()
                        .iter()
                        .map(|x| hex(x))
                        .collect(),
                    witness: (scope == "payload").then_some(w),
                }
            })
            .collect();
        let bundle = Bundle {
            version: 1,
            kind: "record".into(),
            level: "L1".into(),
            scope: scope.into(),
            database: "default".into(),
            snapshot: Snapshot {
                tree_size: n,
                root: hex(&r),
                checkpoint: cp,
            },
            proofs,
            insight: None,
        };
        Fixture { signer, bundle }
    }

    // @id TEST-UNIT-evd-040 @fr FR-113 @type UNIT
    #[test]
    fn a_bundle_of_hashes_and_one_with_payloads_both_verify_offline() {
        for scope in ["hash", "payload"] {
            let f = fixture(11, &[0, 4, 10], scope);
            let r = verify(&f.bundle, &f.signer.public_key()).unwrap();
            assert_eq!((r.records, r.scope.as_str()), (3, scope));
            assert_eq!(r.payloads, if scope == "payload" { 3 } else { 0 });
            let text = serde_json::to_string(&f.bundle).unwrap();
            assert_eq!(
                verify(&parse(&text, 1 << 20).unwrap(), &f.signer.public_key()).unwrap(),
                r
            );
        }
    }

    // @id TEST-UNIT-evd-041 @fr FR-113 @type UNIT
    #[test]
    fn altering_any_part_of_a_bundle_makes_it_fail() {
        let f = fixture(11, &[3, 7], "payload");
        let pk = f.signer.public_key();
        let mutate = |f: &dyn Fn(&mut Bundle)| {
            let mut b = fixture(11, &[3, 7], "payload").bundle;
            f(&mut b);
            verify(&b, &pk)
        };
        assert!(mutate(&|_| {}).is_ok());
        assert_eq!(
            mutate(&|b| b.proofs[1].path[0] = hex(&[1; 32])),
            Err(BundleError::Proof(1))
        );
        assert_eq!(
            mutate(&|b| b.proofs[0].leaf_index = 4),
            Err(BundleError::Proof(0))
        );
        assert_eq!(
            mutate(&|b| b.proofs[0].version = 2),
            Err(BundleError::Proof(0))
        );
        assert_eq!(
            mutate(&|b| b.proofs[0].id.push('0')),
            Err(BundleError::Proof(0))
        );
        assert_eq!(
            mutate(&|b| b.proofs[0].witness.as_mut().unwrap().doc = json!({"n": 99})),
            Err(BundleError::Witness(0))
        );
        assert_eq!(
            mutate(&|b| b.proofs[0].witness.as_mut().unwrap().note.push('x')),
            Err(BundleError::Witness(0))
        );
        assert_eq!(
            mutate(&|b| b.proofs[1].witness = None),
            Err(BundleError::Witness(1))
        );
        assert_eq!(
            mutate(&|b| b.snapshot.root = hex(&[2; 32])),
            Err(BundleError::Snapshot)
        );
        assert_eq!(
            mutate(&|b| b.snapshot.tree_size = 12),
            Err(BundleError::Snapshot)
        );
        assert_eq!(
            mutate(&|b| b.database = "other".into()),
            Err(BundleError::Snapshot)
        );
        assert!(matches!(
            mutate(&|b| b.snapshot.checkpoint.tree_size = 12),
            Err(BundleError::Checkpoint(_))
        ));
        assert_eq!(
            mutate(&|b| b.scope = "hash".into()),
            Err(BundleError::Witness(0))
        );
        assert_eq!(mutate(&|b| b.level = "L2".into()), Err(BundleError::Format));
        assert_eq!(mutate(&|b| b.proofs.clear()), Err(BundleError::Format));
        let other = Signer::from_seed(&[6; 32]);
        assert_eq!(
            verify(&f.bundle, &other.public_key()),
            Err(BundleError::Checkpoint(VerifyError::Key))
        );
    }

    // @id TEST-UNIT-evd-042 @fr FR-113 @type UNIT
    #[test]
    fn the_parser_refuses_oversized_duplicate_unknown_and_truncated_json() {
        let f = fixture(5, &[2], "hash");
        let text = serde_json::to_string(&f.bundle).unwrap();
        assert!(parse(&text, 1 << 20).is_ok());
        assert_eq!(
            parse(&text, text.len() - 1),
            Err(BundleError::Format),
            "oversized"
        );
        assert_eq!(
            parse(&text[..text.len() - 3], 1 << 20),
            Err(BundleError::Format),
            "truncated"
        );
        let dup = text.replacen(
            "\"kind\":\"record\"",
            "\"kind\":\"record\",\"kind\":\"find\"",
            1,
        );
        assert_eq!(
            parse(&dup, 1 << 20),
            Err(BundleError::Format),
            "duplicate key"
        );
        let extra = text.replacen("\"kind\"", "\"extra\":1,\"kind\"", 1);
        assert_eq!(
            parse(&extra, 1 << 20),
            Err(BundleError::Format),
            "unknown field"
        );
        assert_eq!(parse("[]", 1 << 20), Err(BundleError::Format));
    }

    // @id TEST-UNIT-evd-044 @fr FR-113 @type UNIT
    #[test]
    fn an_absence_bundle_proves_a_tombstone_and_a_record_leaf_is_not_one() {
        let signer = Signer::from_seed(&[5; 32]);
        let mut nodes = MemNodes::default();
        let id = "018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a01";
        append(
            &mut nodes,
            0,
            leaf_hash(&leaf_payload("books", id, 1, &hex(&[4; 32]))),
        );
        append(
            &mut nodes,
            1,
            leaf_hash(&tombstone_payload("books", id, 1, &hex(&[4; 32]))),
        );
        let r = root(&nodes, 2).unwrap();
        let mk = |kind: &str, scope: &str, index: u64| Bundle {
            version: 1,
            kind: kind.into(),
            level: "L1".into(),
            scope: scope.into(),
            database: "default".into(),
            snapshot: Snapshot {
                tree_size: 2,
                root: hex(&r),
                checkpoint: signer.sign("default", 2, &r, "2026-12-15T00:00:00Z"),
            },
            proofs: vec![RecordProof {
                collection: "books".into(),
                id: id.into(),
                version: 1,
                record_hash: hex(&[4; 32]),
                leaf_index: index,
                path: inclusion_path(&nodes, index, 2)
                    .unwrap()
                    .iter()
                    .map(|x| hex(x))
                    .collect(),
                witness: None,
            }],
            insight: None,
        };
        let pk = signer.public_key();
        assert_eq!(
            verify(&mk("absence", "tombstone", 1), &pk).unwrap().scope,
            "tombstone"
        );
        assert_eq!(
            verify(&mk("absence", "tombstone", 0), &pk),
            Err(BundleError::Proof(0)),
            "a record leaf is not a tombstone"
        );
        assert_eq!(
            verify(&mk("absence", "hash", 1), &pk),
            Err(BundleError::Format)
        );
        assert_eq!(
            verify(&mk("record", "tombstone", 1), &pk),
            Err(BundleError::Format)
        );
    }

    // @id TEST-UNIT-evd-043 @fr FR-113 @type UNIT
    #[test]
    fn a_log_that_grew_still_proves_the_old_records_under_a_new_checkpoint() {
        let small = fixture(6, &[1], "hash");
        let big = fixture(14, &[1], "hash");
        let pk = small.signer.public_key();
        assert!(verify(&small.bundle, &pk).is_ok() && verify(&big.bundle, &pk).is_ok());
        assert_ne!(small.bundle.snapshot.root, big.bundle.snapshot.root);
        assert_eq!(
            small.bundle.proofs[0].record_hash,
            big.bundle.proofs[0].record_hash
        );
    }
}
