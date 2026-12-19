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

use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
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
    /// A quorum of the votes that made the parent final, in voter order:
    /// the parent's slot is paid to exactly these voters (`chain::Pending`).
    /// Empty for the first block. The block's id covers the voters, not the
    /// signatures (a replay of the journal rebuilds the voters alone).
    pub last_commit: Vec<Vote>,
    pub txs: Vec<Tx>,
}

impl Block {
    /// The block as bytes, for the network and for storage, signatures
    /// included.
    pub fn encode(&self) -> Vec<u8> {
        let mut put = self.head();
        for vote in &self.last_commit {
            put = crate::slashing::write_vote(put, vote);
        }
        self.tail(put).finish()
    }

    /// Reads exactly what `encode` wrote.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let slot = reader.u64("slot")?;
        let parent = reader.take_array::<32>("parent")?;
        let proposer = reader.address("proposer")?;
        let time_ms = reader.u64("block time")?;
        let state_root = reader.take_array::<32>("state root")?;
        let votes = reader.u32("number of parent votes")? as usize;
        if votes > crate::settings::MAX_SEATS {
            return Err(Error::BlockTooBig("too many parent votes"));
        }
        let mut last_commit = Vec::with_capacity(votes);
        for _ in 0..votes {
            last_commit.push(crate::slashing::read_vote(&mut reader)?);
        }
        let count = reader.u32("number of transactions")? as usize;
        if count > crate::settings::MAX_TXS_PER_BLOCK {
            return Err(Error::BlockTooBig("too many transactions"));
        }
        let mut txs = Vec::with_capacity(count);
        for _ in 0..count {
            txs.push(Tx::decode(&reader.bytes("transaction")?)?);
        }
        reader.finish("block (extra bytes at the end)")?;
        Ok(Self {
            slot,
            parent,
            proposer,
            time_ms,
            state_root,
            last_commit,
            txs,
        })
    }

    /// The block's id: every field, the parent's voters by address.
    pub fn hash(&self) -> Hash {
        let mut put = self.head();
        for vote in &self.last_commit {
            put = put.address(vote.voter);
        }
        shake(BLOCK_DOMAIN, &[&self.tail(put).finish()])
    }

    fn head(&self) -> Put {
        Put::new()
            .u64(self.slot)
            .raw(&self.parent)
            .address(self.proposer)
            .u64(self.time_ms)
            .raw(&self.state_root)
            .u32(self.last_commit.len() as u32)
    }

    fn tail(&self, mut put: Put) -> Put {
        put = put.u32(self.txs.len() as u32);
        for tx in &self.txs {
            put = put.bytes(&tx.encode());
        }
        put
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

impl Vote {
    /// The vote as bytes, for the network.
    pub fn encode(&self) -> Vec<u8> {
        crate::slashing::write_vote(Put::new(), self).finish()
    }

    /// Reads exactly what `encode` wrote. The signature is not checked here.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let vote = crate::slashing::read_vote(&mut reader)?;
        reader.finish("vote (extra bytes at the end)")?;
        Ok(vote)
    }
}
