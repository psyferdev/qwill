//! Storage keys.

#[allow(unused_imports)]
use crate::prelude::*;
/// Builds a storage key from parts.
///
/// Each part gets a one-byte length in front, so no two different lists of
/// parts can produce the same key (`["a", "bc"]` and `["ab", "c"]` differ).
/// Parts must be at most 255 bytes; every part in this crate is a short
/// label, a role name or an address.
pub fn key(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len() + 1).sum());
    for part in parts {
        assert!(part.len() <= 255, "a key part is at most 255 bytes");
        out.push(part.len() as u8);
        out.extend_from_slice(part);
    }
    out
}
