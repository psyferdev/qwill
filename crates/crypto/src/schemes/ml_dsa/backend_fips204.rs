//! ML-DSA-44 via the pure-Rust `fips204` crate.
//!
//! To switch security level, change the `params` import and `NAME`
//! (`ml_dsa_44`, `ml_dsa_65` or `ml_dsa_87`).

use crate::error::{Error, Result};
use crate::scheme::{as_array, PreparedKey, Scheme, Signer};
use crate::schemes::ids;
use crate::CTX;
use fips204::ml_dsa_44 as params;
use fips204::traits::{KeyGen as _, SerDes as _, Signer as _, Verifier as _};

// ── Parameters ──────────────────────────────────────────────────────────
const NAME: &str = "ML-DSA-44 (fips204)";

// ── Scheme ──────────────────────────────────────────────────────────────
pub struct MlDsaFips204;

impl Scheme for MlDsaFips204 {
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
        params::PK_LEN
    }

    fn sig_len(&self) -> usize {
        params::SIG_LEN
    }

    fn generate(&self) -> Result<Box<dyn Signer>> {
        let (_pk, sk) = params::try_keygen().map_err(Error::Backend)?;
        Ok(Box::new(Key(sk, false)))
    }

    fn generate_from_seed(&self, seed: &[u8; 32]) -> Result<Box<dyn Signer>> {
        let (_pk, sk) = params::KG::keygen_from_seed(seed);
        Ok(Box::new(Key(sk, false)))
    }

    fn generate_deterministic_from_seed(&self, seed: &[u8; 32]) -> Result<Box<dyn Signer>> {
        let (_pk, sk) = params::KG::keygen_from_seed(seed);
        Ok(Box::new(Key(sk, true)))
    }

    /// Decoding expands the public matrix, which is the costly part of
    /// verification. Worth caching for accounts that transact often.
    fn prepare(&self, pk: &[u8]) -> Result<Box<dyn PreparedKey>> {
        let pk: &[u8; params::PK_LEN] = as_array(pk)?;
        let key = params::PublicKey::try_from_bytes(*pk).map_err(|_| Error::BadKey)?;
        Ok(Box::new(Prepared(key)))
    }
}

// ── Public key ──────────────────────────────────────────────────────────
struct Prepared(params::PublicKey);

impl PreparedKey for Prepared {
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        let sig: &[u8; params::SIG_LEN] = as_array(sig)?;
        if self.0.verify(msg, sig, CTX) {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }
}

// ── Secret key ──────────────────────────────────────────────────────────
/// The key, and whether it signs deterministically (FIPS 204's variant with
/// all-zero signing randomness) rather than hedged.
struct Key(params::PrivateKey, bool);

impl Signer for Key {
    fn public_key(&self) -> Vec<u8> {
        self.0.get_public_key().into_bytes().to_vec()
    }

    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        let sig = if self.1 {
            self.0.try_sign_with_seed(&[0u8; 32], msg, CTX)
        } else {
            self.0.try_sign(msg, CTX)
        }
        .map_err(Error::Backend)?;
        Ok(sig.to_vec())
    }
}
