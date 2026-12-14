//! FN-DSA (Falcon): smallest PQ signatures, but signing is the delicate part.
//!
//! WARNING: FIPS 206 is not final. Keys and signatures made with this crate
//! may not interoperate with the finished standard.
//!
//! To switch security level, change `LOGN` (9 = Falcon-512, 10 = Falcon-1024)
//! and `NAME`.

use crate::error::{Error, Result};
use crate::scheme::{as_array, PreparedKey, Scheme, Signer};
use crate::schemes::ids;
use crate::CTX;
use fn_dsa::{
    sign_key_size, signature_size, vrfy_key_size, DomainContext, KeyPairGenerator,
    KeyPairGeneratorStandard, SigningKey, SigningKeyStandard, VerifyingKey, VerifyingKeyStandard,
    FN_DSA_LOGN_512, HASH_ID_RAW,
};
use rand_core::OsRng;
use zeroize::Zeroize;

// ── Parameters ──────────────────────────────────────────────────────────
const LOGN: u32 = FN_DSA_LOGN_512;
const NAME: &str = "FN-DSA-512 (Falcon)";

const SK_LEN: usize = sign_key_size(LOGN);
const PK_LEN: usize = vrfy_key_size(LOGN);
const SIG_LEN: usize = signature_size(LOGN);

// ── Scheme ──────────────────────────────────────────────────────────────
pub struct FnDsa;

impl Scheme for FnDsa {
    fn id(&self) -> u8 {
        ids::FN_DSA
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
        let mut sk_bytes = [0u8; SK_LEN];
        let mut pk = vec![0u8; PK_LEN];
        KeyPairGeneratorStandard::default().keygen(LOGN, &mut OsRng, &mut sk_bytes, &mut pk);

        let sk = SigningKeyStandard::decode(&sk_bytes);
        sk_bytes.zeroize(); // don't leave the encoded secret key on the stack

        let sk = sk.ok_or(Error::Backend("fn-dsa: generated key failed to decode"))?;
        Ok(Box::new(Key { sk, pk }))
    }

    fn prepare(&self, pk: &[u8]) -> Result<Box<dyn PreparedKey>> {
        let pk: &[u8; PK_LEN] = as_array(pk)?;
        let key = VerifyingKeyStandard::decode(pk).ok_or(Error::BadKey)?;
        Ok(Box::new(Prepared(key)))
    }
}

// ── Public key ──────────────────────────────────────────────────────────
struct Prepared(VerifyingKeyStandard);

impl PreparedKey for Prepared {
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        let sig: &[u8; SIG_LEN] = as_array(sig)?;
        if self.0.verify(sig, &DomainContext(CTX), &HASH_ID_RAW, msg) {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }
}

// ── Secret key ──────────────────────────────────────────────────────────
struct Key {
    sk: SigningKeyStandard,
    pk: Vec<u8>,
}

impl Signer for Key {
    fn public_key(&self) -> Vec<u8> {
        self.pk.clone()
    }

    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>> {
        let mut sig = vec![0u8; SIG_LEN];
        self.sk
            .sign(&mut OsRng, &DomainContext(CTX), &HASH_ID_RAW, msg, &mut sig)
            .ok_or(Error::Backend("fn-dsa: signing failed"))?;
        Ok(sig)
    }
}
