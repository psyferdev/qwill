//! Every hash in the scheme, in one place.
//!
//! Each call hashes `pk_seed || address || input`. The address says where in
//! the scheme the call happens, so no two uses can ever collide (FIPS 205 uses
//! the same idea). Swap the hash function by editing `xof` only.

use crate::{N, SEED_LEN};

pub type Node = [u8; N];
pub type Seed = [u8; SEED_LEN];

// ── Addresses ───────────────────────────────────────────────────────────
/// Where a hash call happens. Serialized as 13 bytes.
#[derive(Clone, Copy)]
pub struct Adrs {
    kind: Kind,
    leaf: u32,
    a: u32,
    b: u32,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Kind {
    /// One step along a WOTS+ chain.
    Chain = 0,
    /// Compressing a WOTS+ public key into a leaf.
    WotsPk = 1,
    /// An inner Merkle tree node.
    TreeNode = 2,
    /// Deriving one WOTS+ secret value from the seed.
    WotsSecret = 3,
    /// Evolving the seed to the next slot.
    Evolve = 4,
    /// Digesting a message.
    Message = 5,
}

impl Adrs {
    pub fn chain(leaf: u32, chain: u32, step: u32) -> Self {
        Self::new(Kind::Chain, leaf, chain, step)
    }

    pub fn wots_pk(leaf: u32) -> Self {
        Self::new(Kind::WotsPk, leaf, 0, 0)
    }

    pub fn tree_node(level: u32, index: u32) -> Self {
        Self::new(Kind::TreeNode, 0, level, index)
    }

    pub fn wots_secret(leaf: u32, chain: u32) -> Self {
        Self::new(Kind::WotsSecret, leaf, chain, 0)
    }

    pub fn evolve(leaf: u32) -> Self {
        Self::new(Kind::Evolve, leaf, 0, 0)
    }

    pub fn message(slot: u32) -> Self {
        Self::new(Kind::Message, slot, 0, 0)
    }

    fn new(kind: Kind, leaf: u32, a: u32, b: u32) -> Self {
        Self { kind, leaf, a, b }
    }

    fn to_bytes(self) -> [u8; 13] {
        let mut out = [0u8; 13];
        out[0] = self.kind as u8;
        out[1..5].copy_from_slice(&self.leaf.to_be_bytes());
        out[5..9].copy_from_slice(&self.a.to_be_bytes());
        out[9..13].copy_from_slice(&self.b.to_be_bytes());
        out
    }
}

// ── The scheme's hash functions ─────────────────────────────────────────
/// General tweakable hash: used for chain steps, leaf compression, tree nodes.
pub fn thash(pk_seed: &Node, adrs: &Adrs, input: &[u8]) -> Node {
    xof(&[pk_seed, &adrs.to_bytes(), input])
}

/// Inner Merkle tree node from its two children.
pub fn tree_node(pk_seed: &Node, level: u32, index: u32, left: &Node, right: &Node) -> Node {
    xof(&[
        pk_seed,
        &Adrs::tree_node(level, index).to_bytes(),
        left,
        right,
    ])
}

/// Derives one WOTS+ secret value from the slot's seed.
pub fn prf(pk_seed: &Node, adrs: &Adrs, seed: &Seed) -> Node {
    xof(&[pk_seed, &adrs.to_bytes(), seed])
}

/// One-way step from the seed of slot `leaf` to the seed of slot `leaf + 1`.
/// This is what makes the key forward-secure.
pub fn evolve(pk_seed: &Node, leaf: u32, seed: &Seed) -> Seed {
    xof(&[pk_seed, &Adrs::evolve(leaf).to_bytes(), seed])
}

/// Digest of a message, bound to the public key and slot.
pub fn message_digest(pk_seed: &Node, root: &Node, slot: u32, msg: &[u8]) -> Node {
    xof(&[pk_seed, root, &Adrs::message(slot).to_bytes(), msg])
}

// ── Hash function ───────────────────────────────────────────────────────
#[cfg(not(feature = "blake3"))]
fn xof<const OUT: usize>(parts: &[&[u8]]) -> [u8; OUT] {
    use sha3::digest::{ExtendableOutput, Update, XofReader};

    let mut hasher = sha3::Shake256::default();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0u8; OUT];
    hasher.finalize_xof().read(&mut out);
    out
}

#[cfg(feature = "blake3")]
fn xof<const OUT: usize>(parts: &[&[u8]]) -> [u8; OUT] {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0u8; OUT];
    hasher.finalize_xof().fill(&mut out);
    out
}

/// Which hash function this build uses.
pub const HASH_NAME: &str = if cfg!(feature = "blake3") {
    "BLAKE3"
} else {
    "SHAKE256"
};
