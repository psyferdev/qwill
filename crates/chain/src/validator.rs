//! A validator: an identity, a vote key that wears out, and the habit of
//! replacing it in time.
//!
//! ```text
//! identity key  (ML-DSA, cold, signs rotations and its owner's transactions)
//!   └─ address
//! vote key      (hash-based, one signature per slot, used up as it goes)
//!   └─ replaced by `next` before it runs out
//! ```
//!
//! Dev notes:
//! - **This is the part that `qwill devnet` runs, one per validator.** It has
//!   no knowledge of other validators or of the chain's internals, only of the
//!   slot number and the block it is asked to vote on. When networking is
//!   built, one process runs exactly one of these.
//! - **Rotation is automatic.** When the current vote key has
//!   `ROTATE_WHEN_LEFT` or fewer slots left, a new one is made and announced.
//!   The old key keeps voting until the new one's first slot, then is dropped
//!   (its secret is wiped when the key is dropped). No missed votes.
//! - **`Behavior::Flaky` exists to demonstrate utility rewards**: a flaky
//!   validator skips its vote and its turn to propose every so often, and
//!   earns less for it.
//! - Vote keys here live in memory (`MemoryStore`), so a devnet restart
//!   starts fresh. A real validator uses `FileStore` (see `qwill rotate`).

use crate::address::address_of;
use crate::announce;
use crate::block::{vote_message, Vote};
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::hash::Hash;
use crate::network::{ChainId, Network};
use crate::settings::MIN_ACTIVATION_DELAY;
use crate::tx::{Body, SignedTx};
use qwill_contracts::Address;
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::{Scheme, Signer};
use qwill_votes::{MemoryStore, VoteKey};

// ── Settings ────────────────────────────────────────────────────────────
/// Start rotating when this few slots are left on the current vote key. It
/// must be larger than `MIN_ACTIVATION_DELAY` plus the slack below, or the
/// old key could run out before the new one is live.
pub const ROTATE_WHEN_LEFT: u64 = MIN_ACTIVATION_DELAY + 6;
/// Extra slots between "announce" and "live", on top of the minimum, to
/// leave room for the announcement to be included in a block.
pub(crate) const ACTIVATION_SLACK: u64 = 2;

const _: () = assert!(ROTATE_WHEN_LEFT > MIN_ACTIVATION_DELAY + ACTIVATION_SLACK);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    /// Always votes and always proposes when it is its turn.
    Steady,
    /// Stays silent (no vote, no proposal) in every slot divisible by `every`.
    Flaky { every: u64 },
}

/// What a validator wants done at the start of a slot.
#[derive(Debug)]
pub enum Action {
    /// Put this announcement in a block.
    Announce(Vec<u8>),
}

struct Held {
    vote: VoteKey<MemoryStore>,
    /// The chain slot this key's slot 0 corresponds to.
    first_slot: u64,
    /// Whether the chain has accepted the announcement for this key. A key
    /// is only switched to once it has (QW-02): switching to a key the chain
    /// never registered makes every later vote invalid.
    registered: bool,
    /// The seed the key was made from (devnet keys are reproducible), kept
    /// only so `double_vote` can play a copied key.
    master: [u8; 32],
}

pub struct Validator {
    pub name: String,
    pub address: Address,
    behavior: Behavior,
    height: u8,
    scheme: &'static dyn Scheme,
    identity: Box<dyn Signer>,
    key: Held,
    next: Option<Held>,
    /// Number of the last announcement made.
    seq: u32,
    /// Where this validator's rotated vote keys come from (see
    /// `start_rotation_at`).
    rotation_master: [u8; 32],
    /// What its identity (and everything else) comes from, kept so a devnet
    /// can save it (`Devnet::save`).
    seed: [u8; 32],
}

impl Validator {
    /// Makes a validator from a seed, and its first-key announcement for the
    /// chain's genesis. `height` gives its vote keys `2^height` slots.
    pub fn new(
        name: &str,
        seed: &[u8; 32],
        height: u8,
        behavior: Behavior,
        network: Network,
    ) -> Result<(Self, Vec<u8>)> {
        Self::with_first_slot(name, seed, height, behavior, 0, ChainId::founding(network))
    }

    /// Makes a validator that applies for a seat after genesis: its first vote
    /// key goes live at `first_slot`, which must be an epoch start. Returns it and
    /// the announcement to put in a block.
    pub fn new_joining(
        name: &str,
        seed: &[u8; 32],
        height: u8,
        first_slot: u64,
        chain: ChainId,
    ) -> Result<(Self, Vec<u8>)> {
        Self::with_first_slot(name, seed, height, Behavior::Steady, first_slot, chain)
    }

    fn with_first_slot(
        name: &str,
        seed: &[u8; 32],
        height: u8,
        behavior: Behavior,
        first_slot: u64,
        chain: ChainId,
    ) -> Result<(Self, Vec<u8>)> {
        let scheme = DEFAULT_BACKEND;
        // The devnet's own validator: it signs deterministically, so a replay
        // makes the same announcements and transactions (QW-34).
        let mut identity = scheme.generate_deterministic_from_seed(seed)?;
        let address = address_of(scheme.id(), &identity.public_key());

        // The first key comes from the seed, like the identity: a devnet
        // that replays its journal must rebuild the very same genesis, or the
        // transactions signed for it would not verify (QW-11). Keys made
        // later by rotation come from the seed too (QW-34).
        let master = crate::hash::shake::<32>(
            "qwill/devnet/first-vote-key/v1",
            &[seed, &first_slot.to_le_bytes()],
        );
        let (vote, public) = VoteKey::from_master_seed(height, &master, MemoryStore::default())
            .map_err(vote_error)?;
        let first = announce::build(chain, scheme, &mut *identity, 1, first_slot, &public)?;

        Ok((
            Self {
                name: name.to_string(),
                address,
                behavior,
                height,
                scheme,
                identity,
                key: Held {
                    vote,
                    first_slot,
                    registered: true,
                    master,
                },
                next: None,
                seq: 1,
                rotation_master: rotation_master(seed),
                seed: *seed,
            },
            first,
        ))
    }

    /// Start-of-slot housekeeping: switch to the next vote key if its time has
    /// come, and start a rotation if the current key is running low. Returns
    /// whether a switch happened, and anything to put on-chain.
    ///
    /// `chain` is the chain any new announcement is signed for.
    pub fn maintain(&mut self, slot: u64, chain: ChainId) -> Result<(bool, Vec<Action>)> {
        let mut switched = false;
        if let Some(next) = self.next.as_ref().filter(|next| next.first_slot <= slot) {
            if next.registered {
                // Replacing the key drops the old one, which wipes its secret.
                self.key = self.next.take().expect("checked just above");
                switched = true;
            } else {
                // Its time came and the chain never took the announcement:
                // keep the current key and announce again below.
                self.announcement_failed();
            }
        }

        // Erase every leaf before this slot, voted on or not, so a stolen key
        // can sign nothing in the past (QW-21).
        if let Some(leaf) = slot.checked_sub(self.key.first_slot) {
            let leaf = u32::try_from(leaf).unwrap_or(u32::MAX);
            self.key.vote.advance_to(leaf).map_err(vote_error)?;
        }

        let mut actions = Vec::new();
        if self.next.is_none() && self.slots_left(slot) <= ROTATE_WHEN_LEFT {
            actions.push(self.start_rotation(slot, chain)?);
        }
        Ok((switched, actions))
    }

    /// Starts a rotation right now instead of waiting for the key to run low
    /// (the "rotate" button). `None` if a new key is already on its way.
    pub fn rotate_now(&mut self, slot: u64, chain: ChainId) -> Result<Option<Action>> {
        if self.next.is_some() {
            return Ok(None);
        }
        self.start_rotation(slot, chain).map(Some)
    }

    /// Makes the next vote key and the signed announcement for it.
    fn start_rotation(&mut self, slot: u64, chain: ChainId) -> Result<Action> {
        self.start_rotation_at(slot + MIN_ACTIVATION_DELAY + ACTIVATION_SLACK, chain)
    }

    /// Applies for a seat again after giving one up: a fresh vote key that goes
    /// live at `first_slot` (an epoch start). Any key still waiting is dropped
    /// first, so asking twice just starts over.
    pub fn reapply(&mut self, first_slot: u64, chain: ChainId) -> Result<Action> {
        self.announcement_failed();
        self.start_rotation_at(first_slot, chain)
    }

    /// The next vote key comes from the validator's seed, the announcement
    /// number and the first slot, so a devnet replaying its journal makes the
    /// very key it announced the first time (QW-34). This type is the
    /// devnet's in-process validator, whose seed sits on the node anyway; a
    /// networked validator (`qwill validator`, `qwill rotate`) makes random
    /// keys with `VoteKey::generate`. The same number and slot only recur
    /// after an announcement the chain refused, whose key never voted.
    fn start_rotation_at(&mut self, first_slot: u64, chain: ChainId) -> Result<Action> {
        self.seq += 1;
        let master = crate::hash::shake::<32>(
            "qwill/devnet/rotation-vote-key/v1",
            &[
                &self.rotation_master,
                &self.seq.to_le_bytes(),
                &first_slot.to_le_bytes(),
            ],
        );
        let (vote, public) =
            match VoteKey::from_master_seed(self.height, &master, MemoryStore::default()) {
                Ok(made) => made,
                Err(e) => {
                    self.seq -= 1;
                    return Err(vote_error(e));
                }
            };
        let bytes = announce::build(
            chain,
            self.scheme,
            &mut *self.identity,
            self.seq,
            first_slot,
            &public,
        )?;
        self.next = Some(Held {
            vote,
            first_slot,
            registered: false,
            master,
        });
        Ok(Action::Announce(bytes))
    }

    /// Whether a new vote key has been announced but is not live yet.
    pub fn rotation_pending(&self) -> bool {
        self.next.is_some()
    }

    pub fn behavior(&self) -> Behavior {
        self.behavior
    }

    /// The chain accepted the announcement for our next key: it may be
    /// switched to when its first slot comes.
    pub fn announcement_registered(&mut self) {
        if let Some(next) = self.next.as_mut() {
            next.registered = true;
        }
    }

    /// The chain refused our announcement: forget the key, and the number we
    /// used, so the next `maintain` tries again.
    pub fn announcement_failed(&mut self) {
        if self.next.take().is_some() {
            self.seq -= 1;
        }
    }

    /// Whether this validator will propose a block when it is its turn.
    pub fn will_propose(&self, slot: u64) -> bool {
        !self.is_silent(slot)
    }

    /// Votes for `block` in `slot`, or `None` if this validator stays silent
    /// or has no vote key for this slot.
    pub fn vote(&mut self, slot: u64, block: &Hash) -> Option<Vote> {
        if self.is_silent(slot) {
            return None;
        }
        let leaf = slot.checked_sub(self.key.first_slot)?;
        if leaf >= u64::from(self.key.vote.public_key().capacity()) {
            return None;
        }
        let signature = self
            .key
            .vote
            .sign(leaf as u32, &vote_message(self.address, slot, block))
            .ok()?;
        Some(Vote {
            voter: self.address,
            slot,
            block: *block,
            signature: signature.to_bytes(),
        })
    }

    /// Votes for `block` in `slot` with a second copy of the current vote key,
    /// as a stolen key or a key restored from an old backup would: the
    /// double vote that `slashing.rs` punishes. For demos and tests; the
    /// validator's own key is untouched.
    pub fn double_vote(&self, slot: u64, block: &Hash) -> Result<Vote> {
        let leaf = slot
            .checked_sub(self.key.first_slot)
            .and_then(|leaf| u32::try_from(leaf).ok())
            .filter(|leaf| *leaf < self.key.vote.public_key().capacity())
            .ok_or(Error::NoKeyForSlot {
                who: self.address,
                slot,
            })?;
        let (mut copy, _) =
            VoteKey::from_master_seed(self.height, &self.key.master, MemoryStore::default())
                .map_err(vote_error)?;
        let signature = copy
            .sign(leaf, &vote_message(self.address, slot, block))
            .map_err(vote_error)?;
        Ok(Vote {
            voter: self.address,
            slot,
            block: *block,
            signature: signature.to_bytes(),
        })
    }

    /// Signs a transaction, for `chain`, as this validator's account.
    pub fn sign_tx(&mut self, chain: ChainId, nonce: u64, body: Body) -> Result<SignedTx> {
        SignedTx::sign(chain, self.scheme, &mut *self.identity, nonce, body)
    }

    /// Signs `body` offering `fees` (`None`: the floor price, no tip).
    pub fn sign_tx_with(
        &mut self,
        chain: ChainId,
        nonce: u64,
        fees: Option<crate::tx::FeeCaps>,
        body: Body,
    ) -> Result<SignedTx> {
        SignedTx::sign_with(chain, self.scheme, &mut *self.identity, nonce, fees, body)
    }

    /// First chain slot of the vote key in use, and its capacity.
    pub fn key_span(&self) -> (u64, u32) {
        (self.key.first_slot, self.key.vote.public_key().capacity())
    }

    /// Slots of the current vote key not yet passed, counting `slot`.
    fn slots_left(&self, slot: u64) -> u64 {
        let end = self.key.first_slot + u64::from(self.key.vote.public_key().capacity());
        end.saturating_sub(slot)
    }

    fn is_silent(&self, slot: u64) -> bool {
        match self.behavior {
            Behavior::Steady => false,
            Behavior::Flaky { every } => slot.is_multiple_of(every),
        }
    }
}

fn rotation_master(seed: &[u8; 32]) -> [u8; 32] {
    crate::hash::shake::<32>("qwill/devnet/rotation-vote-keys/v1", &[seed])
}

// ── Saving a devnet's validator ─────────────────────────────────────────
impl Validator {
    /// Everything needed to make this validator again (`restore`): its name,
    /// seed and behaviour, and where its vote keys stand. Holds secrets: for
    /// the node's own disk only (`Devnet::save`).
    pub(crate) fn save(&self, mut put: Put) -> Put {
        put = put
            .bytes(self.name.as_bytes())
            .raw(&self.seed)
            .byte(self.height);
        put = match self.behavior {
            Behavior::Steady => put.byte(0),
            Behavior::Flaky { every } => put.byte(1).u64(every),
        };
        put = put.u32(self.seq);
        put = save_held(put, &self.key);
        match &self.next {
            Some(next) => save_held(put.byte(1), next),
            None => put.byte(0),
        }
    }

    /// `save` as bytes, for a node that keeps its validator on disk.
    pub fn to_saved(&self) -> Vec<u8> {
        self.save(Put::new()).finish()
    }

    /// `restore` from `to_saved`'s bytes.
    pub fn from_saved(bytes: &[u8], slot: u64) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let validator = Self::restore(&mut reader, slot)?;
        reader.finish("saved validator (extra bytes at the end)")?;
        Ok(validator)
    }

    /// Makes a saved validator again, with its current vote key moved on to
    /// `slot` (every leaf before it erased, as `maintain` does).
    pub(crate) fn restore(reader: &mut Reader, slot: u64) -> Result<Self> {
        let name = String::from_utf8(reader.bytes("validator name")?)
            .map_err(|_| Error::Malformed("validator name"))?;
        let seed = reader.take_array::<32>("validator seed")?;
        let height = reader.byte("key height")?;
        let behavior = match reader.byte("behaviour")? {
            0 => Behavior::Steady,
            1 => Behavior::Flaky {
                every: reader.u64("flaky every")?.max(1),
            },
            _ => return Err(Error::Malformed("behaviour")),
        };
        let seq = reader.u32("announcement number")?;
        let mut key = restore_held(reader, height)?;
        if let Some(leaf) = slot.checked_sub(key.first_slot) {
            let leaf = u32::try_from(leaf).unwrap_or(u32::MAX);
            key.vote.advance_to(leaf).map_err(vote_error)?;
        }
        let next = match reader.byte("next key")? {
            0 => None,
            1 => Some(restore_held(reader, height)?),
            _ => return Err(Error::Malformed("next key")),
        };
        let scheme = DEFAULT_BACKEND;
        let identity = scheme.generate_deterministic_from_seed(&seed)?;
        let address = address_of(scheme.id(), &identity.public_key());
        Ok(Self {
            name,
            address,
            behavior,
            height,
            scheme,
            identity,
            key,
            next,
            seq,
            rotation_master: rotation_master(&seed),
            seed,
        })
    }
}

fn save_held(put: Put, held: &Held) -> Put {
    put.u64(held.first_slot)
        .byte(u8::from(held.registered))
        .raw(&held.master)
}

fn restore_held(reader: &mut Reader, height: u8) -> Result<Held> {
    let first_slot = reader.u64("key's first slot")?;
    let registered = reader.byte("registered")? != 0;
    let master = reader.take_array::<32>("key seed")?;
    let (vote, _) =
        VoteKey::from_master_seed(height, &master, MemoryStore::default()).map_err(vote_error)?;
    Ok(Held {
        vote,
        first_slot,
        registered,
        master,
    })
}

fn vote_error(error: qwill_votes::Error) -> Error {
    Error::VoteKey(error.to_string())
}
