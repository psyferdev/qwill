//! ML-DSA-44 via `libcrux-ml-dsa`: formally verified, with AVX2 code paths
//! that are selected at runtime (no special compiler flags needed).
//!
//! To switch security level, change the `params` import and `NAME`
//! (`ml_dsa_44`, `ml_dsa_65` or `ml_dsa_87`) and the type aliases below.

use crate::error::{Error, Result};
use crate::scheme::{as_array, PreparedKey, Scheme, Signer};
use crate::schemes::ids;
use crate::CTX;
use libcrux_ml_dsa::ml_dsa_44 as params;
use rand_core::{OsRng, RngCore};

// ── Parameters ──────────────────────────────────────────────────────────
const NAME: &str = "ML-DSA-44 (libcrux)";

type KeyPair = params::MLDSA44KeyPair;
type VerificationKey = params::MLDSA44VerificationKey;
type Signature = params::MLDSA44Signature;

const PK_LEN: usize = VerificationKey::len();
const SIG_LEN: usize = Signature::len();

// ── Scheme ──────────────────────────────────────────────────────────────
pub struct MlDsaLibcrux;

impl Scheme for MlDsaLibcrux {
    fn id(&self) -> u8 {
        ids::ML_DSA
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn quantum_safe(&self) -> bool {
        true
    }

    fn pk_len(&self) -> usize {
        PK_LEN
    }

    fn sig_len(&self) -> usize {
        SIG_LEN
    }

    fn generate(&self) -> Result<Box<dyn Signer>> {
        self.generate_from_seed(&random()?)
    }

    /// FIPS 204's key generation takes a 32-byte seed; random keys are just
    /// random seeds.
    fn generate_from_seed(&self, seed: &[u8; 32]) -> Result<Box<dyn Signer>> {
        Ok(Box::new(Key(
            params::generate_key_pair(*seed),
            Signing::Hedged,
        )))
    }

    fn generate_deterministic_from_seed(&self, seed: &[u8; 32]) -> Result<Box<dyn Signer>> {
        Ok(Box::new(Key(
            params::generate_key_pair(*seed),
            Signing::Deterministic,
        )))
    }

    /// libcrux keeps the key as plain bytes, so "preparing" is just a copy.
    /// All the work happens inside `verify`.
    fn prepare(&self, pk: &[u8]) -> Result<Box<dyn PreparedKey>> {
        let pk: &[u8; PK_LEN] = as_array(pk)?;
        Ok(Box::new(Prepared(VerificationKey::new(*pk))))
    }
}

// ── Public key ──────────────────────────────────────────────────────────
struct Prepared(VerificationKey);

impl PreparedKey for Prepared {
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        let sig = Signature::new(*as_array::<SIG_LEN>(sig)?);
        params::verify(&self.0, msg, CTX, &sig).map_err(|_| Error::BadSignature)
    }
}

// ── Secret key ──────────────────────────────────────────────────────────
struct Key(KeyPair, Signing);

/// Where a signature's randomness comes from.
#[derive(Clone, Copy)]
enum Signing {
    /// Fresh from the OS each time (FIPS 204's hedged variant).
    Hedged,
    /// All zeros (FIPS 204's deterministic variant).
    Deterministic,
}

impl Signer for Key {
    fn public_key(&self) -> Vec<u8> {
        self.0.verification_key.as_slice().to_vec()
    }

    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        let randomness = match self.1 {
            Signing::Hedged => random()?,
            Signing::Deterministic => [0u8; 32],
        };
        let sig = params::sign(&self.0.signing_key, msg, CTX, randomness)
            .map_err(|_| Error::Backend("libcrux: signing failed"))?;
        Ok(sig.as_slice().to_vec())
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────
/// `N` random bytes from the OS.
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Error::Backend("OS random number generator failed"))?;
    Ok(bytes)
}
