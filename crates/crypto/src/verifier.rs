//! Transaction verification engine: three ways to avoid redundant work.
//!
//! ```text
//!   tx arrives
//!     │
//!     ├─ verified cache hit?  ──► accept immediately   (already checked, e.g. at mempool)
//!     │
//!     ├─ key cache hit?       ──► reuse decoded key    (hot accounts skip decoding)
//!     │        miss: decode the public key and remember it
//!     │
//!     └─ check the signature, then remember the tx as verified
//!
//!   verify_batch(): the same, spread across all CPU cores.
//! ```
//!
//! Only successes are cached. A cache hit means this exact
//! (scheme, public key, message, signature) was verified before, so skipping
//! it is safe as long as `CTX` does not change at runtime.

use crate::cache::{BoundedCache, Fingerprint};
use crate::error::Result;
use crate::scheme::{PreparedKey, Scheme};
use crate::wire;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

// ── Settings ────────────────────────────────────────────────────────────
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Decoded public keys to remember. 0 disables the key cache.
    pub key_cache_size: usize,
    /// Fingerprints of already-verified transactions. 0 disables it.
    pub verified_cache_size: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            key_cache_size: 10_000,
            verified_cache_size: 100_000,
        }
    }
}

// ── Inputs and counters ─────────────────────────────────────────────────
/// A message plus its wire-encoded signature (see `wire`).
pub struct SignedTx {
    pub msg: Vec<u8>,
    pub wire: Vec<u8>,
}

/// How much work the caches saved. Useful for tests and tuning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Transactions accepted straight from the verified cache.
    pub skipped_verifications: u64,
    /// Public keys found already decoded.
    pub key_cache_hits: u64,
    /// Public keys decoded from scratch.
    pub key_decodes: u64,
    /// Signature checks actually performed.
    pub signature_checks: u64,
}

#[derive(Default)]
struct Counters {
    skipped_verifications: AtomicU64,
    key_cache_hits: AtomicU64,
    key_decodes: AtomicU64,
    signature_checks: AtomicU64,
}

// ── Engine ──────────────────────────────────────────────────────────────
pub struct Verifier {
    keys: BoundedCache<Arc<dyn PreparedKey>>,
    verified: BoundedCache<()>,
    counters: Counters,
}

impl Verifier {
    pub fn new(config: Config) -> Self {
        Self {
            keys: BoundedCache::new(config.key_cache_size),
            verified: BoundedCache::new(config.verified_cache_size),
            counters: Counters::default(),
        }
    }

    pub fn stats(&self) -> Stats {
        let c = &self.counters;
        Stats {
            skipped_verifications: c.skipped_verifications.load(Relaxed),
            key_cache_hits: c.key_cache_hits.load(Relaxed),
            key_decodes: c.key_decodes.load(Relaxed),
            signature_checks: c.signature_checks.load(Relaxed),
        }
    }

    /// Verifies one wire-encoded signature over `msg`.
    pub fn verify(&self, msg: &[u8], wire: &[u8]) -> Result<()> {
        let (scheme, pk, sig) = wire::parse(wire)?;

        let tx_id = tx_fingerprint(scheme.id(), pk, msg, sig);
        if self.verified.get(&tx_id).is_some() {
            self.counters.skipped_verifications.fetch_add(1, Relaxed);
            return Ok(());
        }

        let key = self.prepared_key(scheme, pk)?;
        self.counters.signature_checks.fetch_add(1, Relaxed);
        key.verify(msg, sig)?;

        self.verified.insert(tx_id, ());
        Ok(())
    }

    /// Verifies many transactions in parallel. Results are in input order.
    pub fn verify_batch(&self, txs: &[SignedTx]) -> Vec<Result<()>> {
        txs.par_iter()
            .map(|tx| self.verify(&tx.msg, &tx.wire))
            .collect()
    }

    /// Returns the decoded form of `pk`, decoding it only on a cache miss.
    fn prepared_key(&self, scheme: &dyn Scheme, pk: &[u8]) -> Result<Arc<dyn PreparedKey>> {
        let key_id = key_fingerprint(scheme.id(), pk);

        if let Some(key) = self.keys.get(&key_id) {
            self.counters.key_cache_hits.fetch_add(1, Relaxed);
            return Ok(key);
        }

        let key: Arc<dyn PreparedKey> = scheme.prepare(pk)?.into();
        self.counters.key_decodes.fetch_add(1, Relaxed);
        self.keys.insert(key_id, key.clone());
        Ok(key)
    }
}

// ── Fingerprints ────────────────────────────────────────────────────────
// `pk` and `sig` have fixed lengths per scheme (enforced by `wire::parse`),
// and `msg` is length-prefixed, so these encodings are unambiguous.

fn key_fingerprint(scheme_id: u8, pk: &[u8]) -> Fingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"pqchain/key-cache/v0");
    hasher.update(&[scheme_id]);
    hasher.update(pk);
    *hasher.finalize().as_bytes()
}

fn tx_fingerprint(scheme_id: u8, pk: &[u8], msg: &[u8], sig: &[u8]) -> Fingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"pqchain/verified-cache/v0");
    hasher.update(&[scheme_id]);
    hasher.update(&(msg.len() as u64).to_le_bytes());
    hasher.update(msg);
    hasher.update(pk);
    hasher.update(sig);
    *hasher.finalize().as_bytes()
}
