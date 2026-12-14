use crate::error::{Error, Result};

/// A signature scheme: static metadata, key generation, and verification.
pub trait Scheme: Sync {
    /// One-byte id that tags this scheme on the wire (see `schemes::ids`).
    fn id(&self) -> u8;

    /// Human-readable name, e.g. "ML-DSA-44".
    fn name(&self) -> &'static str;

    /// `false` for schemes that Shor's algorithm breaks (baselines only).
    fn quantum_safe(&self) -> bool;

    /// Public key size in bytes.
    fn pk_len(&self) -> usize;

    /// Signature size in bytes.
    fn sig_len(&self) -> usize;

    /// Generates a fresh keypair.
    fn generate(&self) -> Result<Box<dyn Signer>>;

    /// Derives a keypair from a 32-byte seed: the same seed always gives the
    /// same key. This lets a key be stored as just its seed.
    ///
    /// Only schemes that define a seed-based key generation support it (so
    /// far, ML-DSA). The default says no.
    fn generate_from_seed(&self, _seed: &[u8; 32]) -> Result<Box<dyn Signer>> {
        Err(Error::Backend("this scheme cannot derive keys from a seed"))
    }

    /// Decodes `pk` once and precomputes whatever verification needs.
    /// Reuse the result for every later signature from the same key.
    fn prepare(&self, pk: &[u8]) -> Result<Box<dyn PreparedKey>>;

    /// One-shot verification: decode the key, then verify.
    fn verify(&self, pk: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
        self.prepare(pk)?.verify(msg, sig)
    }

    /// Extra bytes per transaction when the public key is revealed every time:
    /// 1 tag byte + public key + signature.
    fn reveal_overhead(&self) -> usize {
        1 + self.pk_len() + self.sig_len()
    }
}

/// A secret key that can sign.
pub trait Signer {
    /// The encoded public key matching this secret key.
    fn public_key(&self) -> Vec<u8>;

    /// Signs `msg`, returning the encoded signature.
    fn sign(&mut self, msg: &[u8]) -> Result<Vec<u8>>;
}

/// A public key that is already decoded. Safe to share across threads.
pub trait PreparedKey: Send + Sync {
    /// Checks `sig` over `msg`.
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()>;
}

/// Views `bytes` as a fixed-size array, or reports a length error.
pub(crate) fn as_array<const N: usize>(bytes: &[u8]) -> Result<&[u8; N]> {
    bytes.try_into().map_err(|_| Error::BadLength {
        expected: N,
        got: bytes.len(),
    })
}
