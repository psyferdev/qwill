//! SLH-DSA (FIPS 205, hash-based): security rests on hash functions alone.
//! Tiny public key, large and slow signatures.
//!
//! To switch parameter set, change the `params` import and `NAME`
//! (`slh_dsa_shake_128s` = small sigs / slow, `slh_dsa_shake_128f` = fast / big sigs).

use crate::error::{Error, Result};
use crate::scheme::{as_array, PreparedKey, Scheme, Signer};
use crate::schemes::ids;
use crate::CTX;
use fips205::slh_dsa_shake_128s as params;
use fips205::traits::{SerDes as _, Signer as _, Verifier as _};

// ── Parameters ──────────────────────────────────────────────────────────
const NAME: &str = "SLH-DSA-SHAKE-128s";

/// Hedged signing mixes fresh randomness into the signature (recommended).
const HEDGED: bool = true;

// ── Scheme ──────────────────────────────────────────────────────────────
pub struct SlhDsa;

impl Scheme for SlhDsa {
    fn id(&self) -> u8 {
        ids::SLH_DSA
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
        Ok(Box::new(Key(sk)))
    }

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
struct Key(params::PrivateKey);

impl Signer for Key {
    fn public_key(&self) -> Vec<u8> {
        self.0.get_public_key().into_bytes().to_vec()
    }

    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        let sig = self.0.try_sign(msg, CTX, HEDGED).map_err(Error::Backend)?;
        Ok(sig.to_vec())
    }
}
