//! Ed25519: classical baseline for comparison. NOT quantum-safe.

use crate::error::{Error, Result};
use crate::scheme::{as_array, PreparedKey, Scheme, Signer};
use crate::schemes::ids;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use rand_core::{OsRng, RngCore};

const PK_LEN: usize = 32;
const SIG_LEN: usize = 64;

// ── Scheme ──────────────────────────────────────────────────────────────
pub struct Ed25519;

impl Scheme for Ed25519 {
    fn id(&self) -> u8 {
        ids::ED25519
    }

    fn name(&self) -> &'static str {
        "Ed25519 (baseline)"
    }

    fn quantum_safe(&self) -> bool {
        false
    }

    fn pk_len(&self) -> usize {
        PK_LEN
    }

    fn sig_len(&self) -> usize {
        SIG_LEN
    }

    fn generate(&self) -> Result<Box<dyn Signer>> {
        // The key from 32 random bytes, so this crate's random source is
        // used whatever rand_core version ed25519-dalek is built with.
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .map_err(|_| Error::Backend("OS random number generator failed"))?;
        Ok(Box::new(Key(SigningKey::from_bytes(&seed))))
    }

    fn prepare(&self, pk: &[u8]) -> Result<Box<dyn PreparedKey>> {
        let pk: &[u8; PK_LEN] = as_array(pk)?;
        let key = VerifyingKey::from_bytes(pk).map_err(|_| Error::BadKey)?;
        Ok(Box::new(Prepared(key)))
    }
}

// ── Public key ──────────────────────────────────────────────────────────
struct Prepared(VerifyingKey);

impl PreparedKey for Prepared {
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        let sig: &[u8; SIG_LEN] = as_array(sig)?;
        self.0
            .verify_strict(msg, &Signature::from_bytes(sig))
            .map_err(|_| Error::BadSignature)
    }
}

// ── Secret key ──────────────────────────────────────────────────────────
struct Key(SigningKey);

impl Signer for Key {
    fn public_key(&self) -> Vec<u8> {
        self.0.verifying_key().to_bytes().to_vec()
    }

    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        Ok(self.0.sign(msg).to_bytes().to_vec())
    }
}
