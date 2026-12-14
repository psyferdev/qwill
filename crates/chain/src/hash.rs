//! The one hash the chain layer uses: SHAKE256, with a domain label.
//!
//! Dev notes:
//! - Every use passes its own `domain` string (see `settings.rs`), so a hash
//!   made for one job can never be mistaken for another.
//! - Each part is length-prefixed before hashing, so `["ab", "c"]` and
//!   `["a", "bc"]` hash differently. Same idea as storage keys in the contracts.
//! - SHAKE256 is already used by the vote keys, so this adds no new hash.

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::Shake256;

/// A 32-byte hash: block ids, code ids.
pub type Hash = [u8; 32];

/// Hashes `parts` under `domain` into `N` bytes.
pub fn shake<const N: usize>(domain: &str, parts: &[&[u8]]) -> [u8; N] {
    assert!(domain.len() <= 255, "a domain label is at most 255 bytes");
    let mut hasher = Shake256::default();
    hasher.update(&[domain.len() as u8]);
    hasher.update(domain.as_bytes());
    for part in parts {
        hasher.update(&(part.len() as u32).to_le_bytes());
        hasher.update(part);
    }
    let mut out = [0u8; N];
    hasher.finalize_xof().read(&mut out);
    out
}

/// Short, readable form of a hash for logs: the first three bytes in hex.
pub fn short(hash: &Hash) -> String {
    hash[..3].iter().map(|b| format!("{b:02x}")).collect()
}
