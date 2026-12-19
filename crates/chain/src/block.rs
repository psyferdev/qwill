//! Blocks and votes.
//!
//! Dev notes:
//! - A block's id is a hash of everything in it, so a vote for the id is a
//!   vote for exactly this block, in exactly this order.
//! - A vote signs `"qwill/vote/v1" || voter || slot || block id` with the
//!   voter's one-time vote key for that slot. The key cannot sign twice for a
//!   slot, so a validator cannot vote for two different blocks in one slot,
//!   even by mistake after a crash.
//! - **The voter's address is inside what is signed.** Votes are broadcast, so
//!   without it anyone could take your signature, register your public vote
//!   key under another account, and replay it as a second vote. With it, a
//!   signature is good for one account only: **one vote key, one account, one
//!   vote**, however many machines are running. (The chain also refuses a
//!   vote key another account already holds, see `votekeys.rs`.)

use crate::codec::Put;
use crate::hash::{shake, Hash};
use crate::settings::{BLOCK_DOMAIN, VOTE_DOMAIN};
use crate::tx::Tx;
use qwill_contracts::Address;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub slot: u64,
    /// Id of the block before this one (all zeros for the first).
    pub parent: Hash,
    pub proposer: Address,
    /// When the proposer made it: milliseconds since 1970 (UTC), by its
    /// clock. Always later than the parent's; validators refuse to vote for a
    /// time more than `MAX_CLOCK_DRIFT_MS` ahead of their own clock.
    pub time_ms: u64,
    /// The chain's state root as the parent left it (`Chain::state_root`):
    /// a validator refuses a block whose root is not its own.
    pub state_root: Hash,
    pub txs: Vec<Tx>,
}

impl Block {
    /// The block's id.
    pub fn hash(&self) -> Hash {
        let mut put = Put::new()
            .u64(self.slot)
            .raw(&self.parent)
            .address(self.proposer)
            .u64(self.time_ms)
            .raw(&self.state_root)
            .u32(self.txs.len() as u32);
        for tx in &self.txs {
            put = put.bytes(&tx.encode());
        }
        shake(BLOCK_DOMAIN, &[&put.finish()])
    }
}

/// One account's vote that a block should be final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vote {
    pub voter: Address,
    pub slot: u64,
    pub block: Hash,
    /// A `qwill_votes::Signature`, as bytes.
    pub signature: Vec<u8>,
}

/// The exact bytes `voter`'s vote key signs to vote for `block` in `slot`.
pub fn vote_message(voter: Address, slot: u64, block: &Hash) -> Vec<u8> {
    [VOTE_DOMAIN, &voter.0, &slot.to_le_bytes(), block].concat()
}
