//! What happened in a slot, as plain data.
//!
//! Dev notes:
//! - The chain never prints. It returns these reports, and whoever runs it
//!   (the `qwill devnet` log, the front end, a test) decides how to show them.
//!   That keeps logs readable without tangling formatting into consensus code.
//! - Everything here is `Clone` and owns its data, so a report can be sent to
//!   another thread or turned into JSON without borrowing from the chain.

use crate::hash::Hash;
use crate::ledger::Coin;
use qwill_contracts::{Address, Event};

/// One slot's story.
#[derive(Debug, Clone)]
pub struct SlotReport {
    pub slot: u64,
    /// How many validators could vote this slot.
    pub validators: usize,
    /// Accounts whose new vote key went live at this slot.
    pub activated: Vec<Address>,
    pub result: SlotResult,
}

/// `Finalized` is much bigger than `Skipped`, and every slot report holds exactly
/// one of these, so boxing it would only add a pointer to chase and change every
/// pattern that reads a block.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum SlotResult {
    Finalized(Finalized),
    /// No block became final. Nobody is rewarded; the chain moves on.
    Skipped {
        leader: Option<Address>,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct Finalized {
    pub block: Hash,
    /// The block's time: milliseconds since 1970 (UTC), as its proposer set it.
    pub time_ms: u64,
    /// The state root the block named: the chain's state before it.
    pub state_root: Hash,
    /// The id of the block before this one (all zeros for the first).
    pub parent: Hash,
    pub proposer: Address,
    /// Validators whose vote counted.
    pub voters: Vec<Address>,
    /// Validators that were expected to vote and did not.
    pub absent: Vec<Address>,
    /// Votes that were sent but failed the checks.
    pub bad_votes: usize,
    /// Votes needed to finalize.
    pub quorum: usize,
    pub txs: Vec<TxReport>,
    pub gas_used: u64,
    /// Coins (smallest units) the transactions paid, shared among the
    /// validators in `rewards`.
    pub fees: u128,
    /// The base fee per gas this block charged (`fees.rs`).
    pub base_fee: u128,
    /// What the PARENT's slot (`paid_slot`) earned: a slot is paid when the
    /// next block names its voters (`chain::Pending`).
    pub rewards: Vec<Reward>,
    /// The slot `rewards` are for (none for the first block).
    pub paid_slot: Option<u64>,
    /// Who the block says voted for its parent, and so was paid for it.
    pub paid_voters: Vec<Address>,
    /// Seat bonds returned in this slot (seats that just stopped voting).
    pub released: Vec<Released>,
    /// A new runtime that took over at this block, if one did.
    pub upgraded: Option<crate::runtime::Activation>,
}

/// A seat bond given back.
#[derive(Debug, Clone)]
pub struct Released {
    pub who: Address,
    pub amount: u128,
}

#[derive(Debug, Clone)]
pub struct Reward {
    pub who: Address,
    pub points: u64,
    /// New coins (smallest units).
    pub amount: u128,
    /// Coins (smallest units) from this slot's fees.
    pub fees: u128,
}

#[derive(Debug, Clone)]
pub struct TxReport {
    /// The transaction's id (`Tx::id`), set by the chain when it runs it.
    pub id: Hash,
    pub sender: Option<Address>,
    pub kind: TxKind,
    pub outcome: TxOutcome,
    /// Coins (smallest units) this transaction paid. `0` for a rejected one,
    /// a rotation announcement, or a leave.
    pub fee: u128,
    /// The part of `fee` burned: the base fee above the floor (`fees.rs`).
    pub burned: u128,
    /// The part of `fee` paid to the block's proposer as a tip.
    pub tip: u128,
    /// Every contract call it made, nested ones and failed ones included
    /// (`qwill_contracts::Frame`), in the order they started. Empty for a
    /// transaction that called no contract. For explorers: not part of what
    /// the chain agrees on.
    pub calls: Vec<qwill_contracts::Frame>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxKind {
    Transfer {
        coin: Coin,
        to: Address,
        amount: u128,
    },
    /// A call; `value` is the coins it carried (empty for most calls) and
    /// `input` the bytes it sent (the method id, then its arguments), so an
    /// explorer can show what was called.
    Call {
        contract: Address,
        value: Vec<(Coin, u128)>,
        input: Vec<u8>,
    },
    Announce,
    /// A request to give up a seat.
    Leave,
    /// A RISC-V contract sent up to be put on the chain. `bytes` is its size.
    Deploy {
        bytes: usize,
    },
    /// A new runtime put up for a vote; `hash` is its id.
    ProposeRuntime {
        bytes: usize,
        hash: Hash,
    },
    /// A vote for the open runtime proposal.
    ApproveRuntime {
        hash: Hash,
    },
    /// Evidence that `offender` voted twice in `slot`.
    Evidence {
        offender: Address,
        slot: u64,
    },
}

#[derive(Debug, Clone)]
pub enum TxOutcome {
    /// A call ran and succeeded.
    /// `emitters[i]` is the contract that emitted `events[i]`: calls between
    /// contracts mean one call can produce events from several.
    Ok {
        gas_used: u64,
        events: Vec<Event>,
        emitters: Vec<Address>,
    },
    /// A contract was deployed (its setup call ran and succeeded) and now lives
    /// at `contract`.
    Deployed {
        contract: Address,
        gas_used: u64,
        events: Vec<Event>,
        emitters: Vec<Address>,
    },
    /// A transfer went through.
    Moved,
    /// A vote-key announcement was accepted. `joined` is `true` when it also
    /// opened a seat (the bond is now locked).
    Announced { first_slot: u64, joined: bool },
    /// The sender's seat will stop voting at this slot (an epoch start).
    Leaving { leaves_at: u64 },
    /// A runtime upgrade was proposed. `activates_at` is set when the
    /// proposer's approval alone was enough.
    Proposed {
        hash: Hash,
        version: u32,
        approvals: usize,
        needed: usize,
        activates_at: Option<u64>,
    },
    /// An approval of the open runtime proposal was counted.
    Approved {
        hash: Hash,
        approvals: usize,
        needed: usize,
        activates_at: Option<u64>,
    },
    /// Evidence slashed a seat. `taken` came out of the offender's bond:
    /// `paid` of it went to the block's proposer and `burned` was destroyed.
    /// `correlated` lists every seat (the offender included, when it is one)
    /// that lost the rest of its bond because too many were caught together,
    /// with how much more it lost; those amounts are burned too.
    Slashed {
        offender: Address,
        taken: u128,
        paid: u128,
        burned: u128,
        leaves_at: u64,
        correlated: Vec<(Address, u128)>,
    },
    /// It ran and failed (no changes were kept). The transaction number was used.
    Failed { reason: String, gas_used: u64 },
    /// It was invalid (bad signature, wrong number). It did nothing at all.
    Rejected { reason: String },
}
