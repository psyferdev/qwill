//! Forward-secure, one-signature-per-slot vote keys, built only from hashes.
//!
//! Meant for validator votes: each slot gets its own one-time key, and the key
//! is destroyed the moment it signs. That gives three properties at once:
//!
//! * **Quantum-safe.** Security rests on hash functions alone.
//! * **Forward-secure.** Stealing today's key cannot forge yesterday's votes,
//!   which defeats long-range attacks.
//! * **One signature per slot.** A key cannot sign two different messages for
//!   the same slot, even through a bug or a crash and restart. This holds as
//!   long as the state is never rolled back from outside: a restored backup
//!   or a copied key directory would sign used slots again (see `store.rs`
//!   for the guards, and call `VoteKey::advance_to` with the chain's slot).
//!
//! Forward security covers the slots the key has moved past, so a running
//! validator calls `advance_to` every slot, silent ones included.
//!
//! The design follows FIPS 205 (SLH-DSA): WOTS+ one-time signatures under a
//! Merkle tree, with tweakable hashes of the form `H(pk_seed || address || x)`.
//! It is *not* FIPS 205 itself: the secret seed evolves one way instead of
//! being derived from a fixed master seed, which is what buys forward security.
//!
//! ```text
//!   secret seed ──evolve──► S1 ──evolve──► S2 ──► ...      (one-way, old ones erased)
//!        │                  │               │
//!     leaf 0 key         leaf 1 key      leaf 2 key        (WOTS+, used exactly once)
//!        └──────────┬───────┴───────┬───────┘
//!                Merkle tree ──► root  (the public key, 33 bytes)
//! ```
//!
//! A signature is: slot number, a WOTS+ signature, and the Merkle path.
//!
//! # Not production-ready
//!
//! This is a custom instantiation, so there are no known-answer test vectors
//! to check against. Have a cryptographer review it before it guards value.

mod error;
mod hash;
mod key;
mod signature;
mod store;
mod tree;
mod wots;

pub use error::{Error, Result};
pub use hash::HASH_NAME;
pub use key::{SecretState, VoteKey, SECRET_STATE_LEN};
pub use signature::{PublicKey, Signature};
pub use store::{FileStore, MemoryStore, StateStore};
pub use tree::PublicMaterial;

// ── Parameters ──────────────────────────────────────────────────────────
/// Bytes per hash output. 16 matches SLH-DSA-128 (NIST category 1); use 24 or
/// 32 for more margin at the cost of larger signatures.
pub const N: usize = 16;

/// Bytes in the secret seed that evolves from slot to slot.
pub const SEED_LEN: usize = 32;

/// Largest supported tree: 2^20 slots. Key generation time and memory grow
/// with 2^height, so rotate to a fresh key rather than building huge ones.
pub const MAX_HEIGHT: u8 = 20;

// WOTS+ uses base-16 digits (4 bits each). Not a tunable: the digit
// extraction in `wots.rs` assumes it.
pub(crate) const LG_W: usize = 4;
pub(crate) const W: usize = 1 << LG_W;
/// Digits that encode the message digest.
pub(crate) const LEN1: usize = 8 * N / LG_W;
/// Digits that encode the checksum.
pub(crate) const LEN2: usize = 3;
/// Chains per WOTS+ key.
pub(crate) const LEN: usize = LEN1 + LEN2;

const _: () = assert!(
    LEN1 * (W - 1) < 1 << (LG_W * LEN2),
    "the checksum must fit in LEN2 base-16 digits"
);

// ── Encoded sizes ───────────────────────────────────────────────────────
/// Bytes in an encoded [`PublicKey`]: height + `pk_seed` + root.
pub const PUBLIC_KEY_LEN: usize = 1 + 2 * N;

/// Bytes in an encoded [`Signature`] for a tree of the given height.
pub const fn signature_len(height: u8) -> usize {
    4 + (LEN + height as usize) * N
}
