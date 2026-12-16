//! The secret half: key generation, signing, and the one-way seed.

use crate::error::{Error, Result};
use crate::hash::{evolve, message_digest, Node, Seed};
use crate::signature::{PublicKey, Signature};
use crate::store::StateStore;
use crate::tree::{PublicMaterial, Tree};
use crate::{wots, MAX_HEIGHT, N, SEED_LEN};
use rand_core::{OsRng, RngCore};
use rayon::prelude::*;
use zeroize::Zeroize;

// ── Secret state ────────────────────────────────────────────────────────
/// The only secret a vote key holds: the seed for the next unused slot.
///
/// Seeds evolve one way, so this value cannot be run backwards to recover the
/// seeds of slots already used. That is the whole forward-security story.
#[derive(Clone)]
pub struct SecretState {
    next_slot: u32,
    seed: Seed,
}

/// Bytes in an encoded `SecretState`.
pub const SECRET_STATE_LEN: usize = 1 + 4 + SEED_LEN;
const STATE_VERSION: u8 = 1;

impl SecretState {
    pub fn from_parts(next_slot: u32, seed: Seed) -> Self {
        Self { next_slot, seed }
    }

    /// The first slot that can still be signed.
    pub fn next_slot(&self) -> u32 {
        self.next_slot
    }

    /// The raw seed. Handle with care.
    pub fn seed(&self) -> &Seed {
        &self.seed
    }

    /// Format: `[version: 1][next_slot: 4, little endian][seed]`
    pub fn to_bytes(&self) -> [u8; SECRET_STATE_LEN] {
        let mut out = [0u8; SECRET_STATE_LEN];
        out[0] = STATE_VERSION;
        out[1..5].copy_from_slice(&self.next_slot.to_le_bytes());
        out[5..].copy_from_slice(&self.seed);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != SECRET_STATE_LEN || bytes[0] != STATE_VERSION {
            return Err(Error::Malformed);
        }
        Ok(Self {
            next_slot: u32::from_le_bytes(bytes[1..5].try_into().map_err(|_| Error::Malformed)?),
            seed: bytes[5..].try_into().map_err(|_| Error::Malformed)?,
        })
    }
}

impl Drop for SecretState {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

// ── Vote key ────────────────────────────────────────────────────────────
pub struct VoteKey<S: StateStore> {
    pk_seed: Node,
    tree: Tree,
    secret: SecretState,
    store: S,
}

impl<S: StateStore> VoteKey<S> {
    /// Creates a key with `2^height` slots and saves it to `store`.
    ///
    /// Cost grows with `2^height`, spread over all CPU cores.
    pub fn generate(height: u8, store: S) -> Result<(Self, PublicKey)> {
        let mut pk_seed = [0u8; N];
        let mut seed = [0u8; SEED_LEN];
        OsRng
            .try_fill_bytes(&mut pk_seed)
            .map_err(|_| Error::Random)?;
        OsRng.try_fill_bytes(&mut seed).map_err(|_| Error::Random)?;
        Self::from_seeds(height, pk_seed, seed, store)
    }

    /// Makes the key `master` always gives, for a test network that must be
    /// rebuilt exactly (a devnet replaying its journal: its genesis names
    /// its founders' first vote keys).
    ///
    /// Anyone holding `master` can make this key again and sign any of its
    /// slots, so there is no forward security: never use it for a key that
    /// guards value. Real validators use `generate`.
    pub fn from_master_seed(height: u8, master: &[u8; 32], store: S) -> Result<(Self, PublicKey)> {
        use sha3::digest::{ExtendableOutput, Update, XofReader};
        let mut xof = sha3::Shake256::default();
        xof.update(b"qwill/votes/derived-key/v1\0");
        xof.update(master);
        let mut reader = xof.finalize_xof();
        let mut pk_seed = [0u8; N];
        let mut seed = [0u8; SEED_LEN];
        reader.read(&mut pk_seed);
        reader.read(&mut seed);
        Self::from_seeds(height, pk_seed, seed, store)
    }

    fn from_seeds(
        height: u8,
        pk_seed: Node,
        mut seed: Seed,
        mut store: S,
    ) -> Result<(Self, PublicKey)> {
        check_height(height)?;
        let material = build_material(height, pk_seed, &seed);
        let secret = SecretState::from_parts(0, seed);
        seed.zeroize();

        store.save_public(&material)?;
        store.save_secret(&secret)?;

        let key = Self {
            pk_seed,
            tree: Tree::build(&material),
            secret,
            store,
        };
        let public = key.public_key();
        Ok((key, public))
    }

    /// Reopens a saved key, for example after a restart.
    ///
    /// Checks that the secret state really belongs to the public material, so
    /// a corrupted or swapped state file is caught here instead of producing
    /// signatures that fail to verify.
    pub fn resume(material: PublicMaterial, secret: SecretState, store: S) -> Result<Self> {
        let capacity = 1u32 << material.height()?;

        if secret.next_slot > capacity {
            return Err(Error::StateMismatch);
        }
        if secret.next_slot < capacity {
            let expected = material.leaves[secret.next_slot as usize];
            let actual = wots::public_key(&material.pk_seed, secret.next_slot, secret.seed());
            if actual != expected {
                return Err(Error::StateMismatch);
            }
        }

        Ok(Self {
            pk_seed: material.pk_seed,
            tree: Tree::build(&material),
            secret,
            store,
        })
    }

    /// Signs `msg` for `slot`. Each slot can be signed at most once, ever.
    ///
    /// Slots may be skipped but never revisited. Before the signature is
    /// returned, the key uses up the slot and durably saves the new state, so
    /// a crash can waste a slot but can never allow a second signature on it.
    pub fn sign(&mut self, slot: u32, msg: &[u8]) -> Result<Signature> {
        let next = self.secret.next_slot;
        if slot < next {
            return Err(Error::SlotAlreadyUsed {
                requested: slot,
                next,
            });
        }
        if slot >= self.capacity() {
            return Err(Error::SlotOutOfRange {
                slot,
                capacity: self.capacity(),
            });
        }

        // Step the one-way seed forward to this slot.
        let mut seed = *self.secret.seed();
        for leaf in next..slot {
            seed = evolve(&self.pk_seed, leaf, &seed);
        }

        let digest = message_digest(&self.pk_seed, &self.tree.root(), slot, msg);
        let signature = Signature {
            slot,
            wots: wots::sign(&self.pk_seed, slot, &seed, &digest),
            auth_path: self.tree.auth_path(slot),
        };

        // Use up the slot: move past it, erase it, and save before releasing.
        let following = SecretState::from_parts(slot + 1, evolve(&self.pk_seed, slot, &seed));
        seed.zeroize();
        self.store.save_secret(&following)?;
        self.secret = following;

        Ok(signature)
    }

    /// Erases every slot before `slot` without signing, and saves the new
    /// state durably before returning.
    ///
    /// Call it as time passes (every slot, and at start-up with the chain's
    /// current slot), so slots the key stayed silent for are gone too. A
    /// stolen state can then sign nothing in the past, and a state restored
    /// from an old backup is moved past every slot the chain has already seen
    /// before it can sign one of them again. Asking for a slot at or before
    /// the next usable one changes nothing; asking past the end erases all.
    pub fn advance_to(&mut self, slot: u32) -> Result<()> {
        let next = self.secret.next_slot;
        let target = slot.min(self.capacity());
        if target <= next {
            return Ok(());
        }
        let mut seed = *self.secret.seed();
        for leaf in next..target {
            seed = evolve(&self.pk_seed, leaf, &seed);
        }
        let following = SecretState::from_parts(target, seed);
        seed.zeroize();
        self.store.save_secret(&following)?;
        self.secret = following;
        Ok(())
    }

    pub fn public_key(&self) -> PublicKey {
        PublicKey::new(self.height(), self.pk_seed, self.tree.root())
    }

    /// The next slot that can still be signed.
    pub fn next_slot(&self) -> u32 {
        self.secret.next_slot
    }

    /// Slots left, counting any that would be skipped.
    pub fn remaining(&self) -> u32 {
        self.capacity() - self.secret.next_slot
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    fn height(&self) -> u8 {
        self.tree.auth_path(0).len() as u8
    }

    fn capacity(&self) -> u32 {
        1 << self.height()
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────
fn check_height(height: u8) -> Result<()> {
    if height == 0 || height > MAX_HEIGHT {
        return Err(Error::InvalidHeight(height));
    }
    Ok(())
}

/// Computes every leaf public key. This is the expensive part of key
/// generation, so it runs in parallel. All per-slot seeds are erased before
/// returning.
fn build_material(height: u8, pk_seed: Node, first_seed: &Seed) -> PublicMaterial {
    let slots = 1u32 << height;

    // The seed chain is cheap and inherently sequential.
    let mut seeds: Vec<Seed> = Vec::with_capacity(slots as usize);
    let mut seed = *first_seed;
    for leaf in 0..slots {
        seeds.push(seed);
        seed = evolve(&pk_seed, leaf, &seed);
    }
    seed.zeroize();

    let leaves = seeds
        .par_iter()
        .enumerate()
        .map(|(leaf, seed)| wots::public_key(&pk_seed, leaf as u32, seed))
        .collect();
    seeds.zeroize();

    PublicMaterial { pk_seed, leaves }
}
