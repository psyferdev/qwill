//! The vote-key registry: which vote key each account votes with, and from
//! which slot.
//!
//! ```text
//! account -> { last announcement number, [ (first slot, vote key), ... ] }
//! ```
//!
//! Dev notes:
//! - **Being a validator means having a vote key here.** There is no separate
//!   validator list: whoever has a key active at a slot may vote in it. Join by
//!   announcing your first key. (Staking and admission rules are not built.)
//! - **One account, one vote key at a time, and a key belongs to one
//!   account.** However many machines an account runs, the chain sees one key
//!   per slot and counts one vote. An announcement for a key another account
//!   already holds is refused (`VoteKeyTaken`). Only keys still kept (see
//!   `MAX_KEYS_KEPT`) are compared; votes name their voter, so an old copied
//!   key is useless anyway (`block.rs`).
//! - **A key covers `capacity` slots starting at its first slot.** The vote
//!   key's own slot numbers (leaves) start at 0, so for chain slot `s` the key
//!   signs leaf `s - first_slot`. After `first_slot + capacity` it is used up.
//! - **A new key cuts the old one off.** Once key B goes live at slot `A`, key
//!   A is no longer accepted for slots `>= A`, even if it has leaves left. That
//!   is the point of rotating after a suspected leak.
//! - **A pending key can be replaced.** Until it goes live, a newer
//!   announcement (higher `seq`) replaces it. A key that has gone live cannot
//!   be replaced, only superseded by another rotation.
//! - **State stays small.** At most `MAX_KEYS_KEPT` keys per account, 41 bytes
//!   each. Older keys are forgotten, so very old votes can no longer be
//!   checked from state alone.

use crate::announce::{self, Verified};
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::network::{ChainId, Network};
use crate::settings::{MAX_KEYS_KEPT, MIN_ACTIVATION_DELAY};
use qwill_contracts::Address;
use qwill_votes::{PublicKey, Signature};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VoteKeys {
    accounts: BTreeMap<Address, Entry>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Entry {
    /// Number of the last accepted announcement.
    seq: u32,
    /// Oldest first. The last one may be pending (its first slot is ahead).
    keys: Vec<Live>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Live {
    first_slot: u64,
    key: PublicKey,
}

/// What an accepted announcement did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub account: Address,
    pub first_slot: u64,
    /// `true` if this is the account's first key (it just became a validator).
    pub joined: bool,
}

impl VoteKeys {
    /// State-root leaves: one per account, keyed by address: its announcement
    /// number (4), then each key it holds as first slot (8) and public key.
    pub(crate) fn state_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.accounts
            .iter()
            .map(|(who, entry)| {
                let mut v = entry.seq.to_be_bytes().to_vec();
                for live in &entry.keys {
                    v.extend_from_slice(&live.first_slot.to_be_bytes());
                    v.extend_from_slice(&live.key.to_bytes());
                }
                (who.0.to_vec(), v)
            })
            .collect()
    }

    /// Writes every account's keys into a snapshot (`snapshot.rs`).
    pub(crate) fn snapshot_write(&self, mut put: Put) -> Put {
        put = put.u64(self.accounts.len() as u64);
        for (who, entry) in &self.accounts {
            put = put
                .address(*who)
                .u32(entry.seq)
                .u32(entry.keys.len() as u32);
            for live in &entry.keys {
                put = put.u64(live.first_slot).bytes(&live.key.to_bytes());
            }
        }
        put
    }

    /// Reads what `snapshot_write` wrote.
    pub(crate) fn snapshot_read(reader: &mut Reader) -> Result<Self> {
        let count = reader.u64("number of vote-key accounts")?;
        let mut accounts = BTreeMap::new();
        let mut last: Option<Address> = None;
        for _ in 0..count {
            let who = reader.address("vote-key account")?;
            if last.is_some_and(|l| l >= who) {
                return Err(Error::Malformed("vote-key accounts out of order"));
            }
            last = Some(who);
            let seq = reader.u32("announcement number")?;
            let keys = reader.u32("number of vote keys")?;
            let mut entry = Entry {
                seq,
                keys: Vec::new(),
            };
            for _ in 0..keys {
                let first_slot = reader.u64("vote key's first slot")?;
                let key = PublicKey::from_bytes(&reader.bytes("vote key")?)
                    .map_err(|_| Error::Malformed("vote key"))?;
                entry.keys.push(Live { first_slot, key });
            }
            accounts.insert(who, entry);
        }
        Ok(Self { accounts })
    }

    /// Checks an announcement against the rules without changing anything.
    /// `now` is the slot of the block that carries it.
    pub fn check(&self, chain: ChainId, now: u64, bytes: &[u8]) -> Result<Verified> {
        let verified = announce::verify(chain, bytes)?;
        self.check_rules(Some(now), &verified)?;
        Ok(verified)
    }

    /// Accepts an announcement: it replaces any pending key, and the new key
    /// goes live at its activation slot.
    pub fn announce(&mut self, chain: ChainId, now: u64, bytes: &[u8]) -> Result<Accepted> {
        let verified = self.check(chain, now, bytes)?;
        Ok(self.insert(now, verified))
    }

    /// Accepts a validator's first key at genesis: no waiting period, and it
    /// must go live at slot 0.
    pub fn announce_genesis(&mut self, network: Network, bytes: &[u8]) -> Result<Accepted> {
        let verified = announce::verify(ChainId::founding(network), bytes)?;
        if verified.activation_slot != 0 {
            return Err(Error::TooSoon {
                earliest: 0,
                got: verified.activation_slot,
            });
        }
        self.check_rules(None, &verified)?;
        Ok(self.insert(0, verified))
    }

    /// The key an account votes with at `slot`, and the slot it started at.
    /// `None` if it has no key then, or the key is used up.
    pub fn key_at(&self, who: Address, slot: u64) -> Option<(&PublicKey, u64)> {
        let live = self
            .accounts
            .get(&who)?
            .keys
            .iter()
            .rev()
            .find(|live| live.first_slot <= slot)?;
        let end = live.first_slot + u64::from(live.key.capacity());
        (slot < end).then_some((&live.key, live.first_slot))
    }

    /// Checks one vote: `signature` must be `who`'s vote key signing `message`
    /// for chain slot `slot`.
    pub fn verify_vote(
        &self,
        who: Address,
        slot: u64,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        let (key, first_slot) = self
            .key_at(who, slot)
            .ok_or(Error::NoKeyForSlot { who, slot })?;
        let leaf = u32::try_from(slot - first_slot).expect("a leaf fits in 32 bits");
        let height = key.capacity().trailing_zeros() as u8;

        let signature = Signature::from_bytes(signature, height)
            .map_err(|error| Error::BadVote(error.to_string()))?;
        key.verify(leaf, message, &signature)
            .map_err(|error| Error::BadVote(error.to_string()))
    }

    /// Everyone who may vote at `slot`, in address order.
    pub fn validators_at(&self, slot: u64) -> Vec<Address> {
        self.accounts
            .keys()
            .copied()
            .filter(|who| self.key_at(*who, slot).is_some())
            .collect()
    }

    /// Accounts whose key is still waiting to go live at `slot`.
    pub fn pending(&self, slot: u64) -> Vec<(Address, u64)> {
        self.accounts
            .iter()
            .filter_map(|(who, entry)| {
                let last = entry.keys.last()?;
                (last.first_slot > slot).then_some((*who, last.first_slot))
            })
            .collect()
    }

    /// `(account, first slot, capacity)` for the newest key of every account.
    pub fn newest(&self) -> Vec<(Address, u64, u32)> {
        self.accounts
            .iter()
            .filter_map(|(who, entry)| {
                let last = entry.keys.last()?;
                Some((*who, last.first_slot, last.key.capacity()))
            })
            .collect()
    }

    /// Announcement number of the account's last accepted announcement.
    pub fn seq(&self, who: Address) -> u32 {
        self.accounts.get(&who).map_or(0, |entry| entry.seq)
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    /// The rules. `now` is `None` at genesis (no waiting period).
    fn check_rules(&self, now: Option<u64>, verified: &Verified) -> Result<()> {
        let expected = self.seq(verified.account) + 1;
        if verified.seq != expected {
            return Err(Error::BadSequence {
                expected,
                got: verified.seq,
            });
        }
        if let Some(now) = now {
            let earliest = now + MIN_ACTIVATION_DELAY;
            if verified.activation_slot < earliest {
                return Err(Error::TooSoon {
                    earliest,
                    got: verified.activation_slot,
                });
            }
        }
        // One vote key, one account. (Votes already name their voter, so a
        // copied key could not vote; this refuses it early instead of
        // leaving a seat that can never vote.)
        let owner = self.accounts.iter().find(|(who, entry)| {
            **who != verified.account && entry.keys.iter().any(|live| live.key == verified.vote_key)
        });
        if let Some((owner, _)) = owner {
            return Err(Error::VoteKeyTaken(*owner));
        }
        Ok(())
    }

    fn insert(&mut self, now: u64, verified: Verified) -> Accepted {
        let entry = self.accounts.entry(verified.account).or_default();
        let joined = entry.keys.is_empty();

        // A key that has not gone live yet is replaced, not stacked.
        if entry.keys.last().is_some_and(|last| last.first_slot > now) {
            entry.keys.pop();
        }
        entry.keys.push(Live {
            first_slot: verified.activation_slot,
            key: verified.vote_key,
        });
        if entry.keys.len() > MAX_KEYS_KEPT {
            entry.keys.remove(0);
        }
        entry.seq = verified.seq;

        Accepted {
            account: verified.account,
            first_slot: verified.activation_slot,
            joined,
        }
    }
}

impl VoteKeys {
    /// Accounts whose key goes live exactly at `slot` (after genesis).
    pub fn activating_at(&self, slot: u64) -> Vec<Address> {
        if slot == 0 {
            return Vec::new();
        }
        self.accounts
            .iter()
            .filter(|(_, entry)| entry.keys.iter().any(|live| live.first_slot == slot))
            .map(|(who, _)| *who)
            .collect()
    }
}
