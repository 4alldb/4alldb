// SPDX-License-Identifier: AGPL-3.0-only
//! Signed checkpoints (ADR-0035): the root of the log at a size, signed with ML-DSA-65
//! (FIPS 204), so that a bundle stays verifiable after quantum computers exist.

use crate::canon::canonical_json;
use crate::{Hash, b64, hex};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Generate, Keypair, MlDsa65, Signature, SigningKey,
    VerifyingKey,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The algorithm name written in every checkpoint.
pub const ALG: &str = "ml-dsa-65";
/// Format tag of the checkpoint object.
pub const FORMAT: &str = "4alldb/evidence/checkpoint/v1";
/// FIPS 204 context string: a signature made here is useless for anything else.
const CONTEXT: &[u8] = b"4alldb/evidence/checkpoint/v1";

/// Why a checkpoint was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    /// Unknown format tag or algorithm.
    Unsupported,
    /// The key is not the one the checkpoint names, or it does not decode.
    Key,
    /// A field is not in canonical form.
    Malformed,
    /// The signature does not match.
    Signature,
}

/// A signed checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// [`FORMAT`].
    pub format: String,
    /// Database the log belongs to.
    pub database: String,
    /// Leaves covered.
    pub tree_size: u64,
    /// Root hash, hexadecimal.
    pub root: String,
    /// Creation time, RFC 3339 UTC.
    pub created: String,
    /// [`ALG`].
    pub alg: String,
    /// First 8 bytes of the BLAKE3 of the public key, hexadecimal.
    pub key_id: String,
    /// Signature, base64.
    pub signature: String,
}

/// `key_id` of a public key.
#[must_use]
pub fn key_id(public_key: &[u8]) -> String {
    hex(&blake3::hash(public_key).as_bytes()[..8])
}

impl Checkpoint {
    /// The bytes that are signed: the canonical JSON of every field but the signature.
    fn message(&self) -> Option<Vec<u8>> {
        canonical_json(&json!({
            "format": self.format, "database": self.database, "tree_size": self.tree_size,
            "root": self.root, "created": self.created, "alg": self.alg, "key_id": self.key_id,
        }))
        .ok()
    }

    /// The root as a hash.
    #[must_use]
    pub fn root_hash(&self) -> Option<Hash> {
        crate::unhex(&self.root)
    }

    /// Checks the signature against `public_key`, which the caller trusts by other means (a file,
    /// a pinned value, a transparency log). A key inside the bundle proves nothing by itself.
    ///
    /// # Errors
    /// [`VerifyError`] naming the first check that failed.
    pub fn verify(&self, public_key: &[u8]) -> Result<(), VerifyError> {
        if self.format != FORMAT || self.alg != ALG {
            return Err(VerifyError::Unsupported);
        }
        if self.key_id != key_id(public_key) {
            return Err(VerifyError::Key);
        }
        if self.root_hash().is_none() {
            return Err(VerifyError::Malformed);
        }
        let vk_bytes =
            EncodedVerifyingKey::<MlDsa65>::try_from(public_key).map_err(|_| VerifyError::Key)?;
        let vk = VerifyingKey::<MlDsa65>::decode(&vk_bytes);
        let sig_raw = b64::decode(&self.signature).ok_or(VerifyError::Malformed)?;
        let sig_bytes = EncodedSignature::<MlDsa65>::try_from(sig_raw.as_slice())
            .map_err(|_| VerifyError::Malformed)?;
        let sig = Signature::<MlDsa65>::decode(&sig_bytes).ok_or(VerifyError::Malformed)?;
        let msg = self.message().ok_or(VerifyError::Malformed)?;
        if vk.verify_with_context(&msg, CONTEXT, &sig) {
            Ok(())
        } else {
            Err(VerifyError::Signature)
        }
    }
}

/// The signing key of a log. The 32-byte seed is the whole secret: keep it out of backups of
/// the data directory (ADR-0035).
pub struct Signer {
    sk: SigningKey<MlDsa65>,
}

impl Signer {
    /// A new key from the operating system's randomness.
    #[must_use]
    pub fn generate() -> Self {
        Signer {
            sk: SigningKey::<MlDsa65>::generate(),
        }
    }

    /// The key a seed names.
    #[must_use]
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Signer {
            sk: SigningKey::<MlDsa65>::from_seed(&(*seed).into()),
        }
    }

    /// The seed.
    #[must_use]
    pub fn seed(&self) -> [u8; 32] {
        self.sk.to_seed().into()
    }

    /// The encoded public key.
    #[must_use]
    pub fn public_key(&self) -> Vec<u8> {
        self.sk.verifying_key().encode().as_slice().to_vec()
    }

    /// The `key_id` of this key.
    #[must_use]
    pub fn key_id(&self) -> String {
        key_id(&self.public_key())
    }

    /// Signs the root of `database` at `tree_size`.
    ///
    /// # Panics
    /// Never in practice: ML-DSA signing fails only past 255 bytes of context, and the context
    /// is a constant.
    #[must_use]
    pub fn sign(&self, database: &str, tree_size: u64, root: &Hash, created: &str) -> Checkpoint {
        let mut cp = Checkpoint {
            format: FORMAT.into(),
            database: database.into(),
            tree_size,
            root: hex(root),
            created: created.into(),
            alg: ALG.into(),
            key_id: self.key_id(),
            signature: String::new(),
        };
        let msg = cp.message().unwrap_or_default();
        let sig = self
            .sk
            .expanded_key()
            .sign_deterministic(&msg, CONTEXT)
            .unwrap_or_else(|_| unreachable!("constant context"));
        cp.signature = b64::encode(sig.encode().as_slice());
        cp
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn signer() -> Signer {
        Signer::from_seed(&[7; 32])
    }

    // @id TEST-UNIT-evd-030 @fr FR-114 @type UNIT
    #[test]
    fn a_signed_checkpoint_verifies_with_the_public_key_and_with_nothing_else() {
        let s = signer();
        let cp = s.sign("default", 123, &[9; 32], "2026-12-15T00:00:00Z");
        assert_eq!(cp.alg, "ml-dsa-65");
        assert_eq!(cp.verify(&s.public_key()), Ok(()));
        assert_eq!(cp.root_hash(), Some([9; 32]));
        let other = Signer::from_seed(&[8; 32]);
        assert_eq!(
            cp.verify(&other.public_key()),
            Err(VerifyError::Key),
            "key_id names the key"
        );
    }

    // @id TEST-UNIT-evd-031 @fr FR-114 @type UNIT
    #[test]
    fn changing_any_signed_field_or_one_bit_of_the_signature_breaks_it() {
        let s = signer();
        let cp = s.sign("default", 123, &[9; 32], "2026-12-15T00:00:00Z");
        let pk = s.public_key();
        let mut t = cp.clone();
        t.tree_size = 124;
        assert_eq!(t.verify(&pk), Err(VerifyError::Signature));
        let mut t = cp.clone();
        t.root = hex(&[10; 32]);
        assert_eq!(t.verify(&pk), Err(VerifyError::Signature));
        let mut t = cp.clone();
        t.database = "other".into();
        assert_eq!(t.verify(&pk), Err(VerifyError::Signature));
        let mut t = cp.clone();
        t.created = "2026-12-16T00:00:00Z".into();
        assert_eq!(t.verify(&pk), Err(VerifyError::Signature));
        let mut raw = b64::decode(&cp.signature).unwrap();
        raw[100] ^= 1;
        let mut t = cp.clone();
        t.signature = b64::encode(&raw);
        assert!(t.verify(&pk).is_err());
        let mut t = cp.clone();
        t.alg = "ed25519".into();
        assert_eq!(t.verify(&pk), Err(VerifyError::Unsupported));
        let mut t = cp;
        t.signature = "AAAA".into();
        assert_eq!(t.verify(&pk), Err(VerifyError::Malformed));
    }

    // @id TEST-UNIT-evd-032 @fr FR-114 @type UNIT
    #[test]
    fn the_seed_names_the_key_and_a_generated_key_signs_and_verifies() {
        let a = Signer::from_seed(&[1; 32]);
        let b = Signer::from_seed(&a.seed());
        assert_eq!(a.public_key(), b.public_key());
        assert_eq!(a.public_key().len(), 1952, "ML-DSA-65 public key");
        let g = Signer::generate();
        let cp = g.sign("d", 1, &[0; 32], "2026-12-15T00:00:00Z");
        assert_eq!(cp.verify(&g.public_key()), Ok(()));
        assert_ne!(g.seed(), a.seed());
        assert_eq!(
            b64::decode(&cp.signature).unwrap().len(),
            3309,
            "ML-DSA-65 signature"
        );
    }

    // @id TEST-UNIT-evd-033 @fr FR-114 @type UNIT
    #[test]
    fn a_signature_made_for_another_context_does_not_verify() {
        let s = signer();
        let mut cp = s.sign("default", 5, &[3; 32], "2026-12-15T00:00:00Z");
        let msg = cp.message().unwrap();
        let wrong =
            s.sk.expanded_key()
                .sign_deterministic(&msg, b"something-else")
                .unwrap();
        cp.signature = b64::encode(wrong.encode().as_slice());
        assert_eq!(cp.verify(&s.public_key()), Err(VerifyError::Signature));
    }
}
