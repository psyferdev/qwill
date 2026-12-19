//! Rewards: who gets paid, and why.
//!
//! Every finalized slot creates new coins: the network's reward per seat
//! (`Params::reward_per_seat_at`) for each seat that could vote, so a bigger
//! validator set makes a bigger pool and a seat's pay does not shrink as seats join.
//! The slot's fees (`fees.rs`) are shared the same way. Both are split
//! among validators in proportion to the UTILITY POINTS each earned that slot:
//!
//! | What you did                                        | Points                      |
//! |-----------------------------------------------------|-----------------------------|
//! | cast a valid vote that counted towards finality     | `POINTS_VOTE`               |
//! | proposed the block that became final                | `POINTS_PROPOSE`            |
//! | ...and it carried transactions that ran successfully | `POINTS_PER_TX` for each    |
//!
//! Your reward = pool x your points / everyone's points.
//!
//! Dev notes:
//! - **No flat salary: you are paid for being useful.** (A seat's bond is
//!   locked and returned, and never buys extra votes; it is slashable once
//!   slashing is built.) A validator
//!   that is offline earns nothing that slot, and its share goes to the
//!   validators that showed up (because the split is of a fixed pool).
//! - **Whole units only.** Integer division leaves a little dust; it goes to
//!   the proposer, so the pool is paid out exactly each slot and the totals
//!   always add up.
//! - **Known weakness:** points for carrying transactions can be farmed by a
//!   proposer who sends itself transactions. Fees make each one cost the base
//!   fee (and only the proposer's share of it comes back), and the cap
//!   `MAX_TXS_PER_BLOCK` bounds the gain, but it is not zero.
//! - **Penalties are slashing, and only for double voting** (`slashing.rs`).
//!   An honest vote key cannot sign twice for one slot, so two signatures
//!   mean a copied or restored key. A proposer that sends two different
//!   blocks for its slot needs no penalty of its own: at most one of them
//!   can gather a quorum unless voters double vote, and that is slashed.

use qwill_contracts::Address;

/// A validator's running record, for the leaderboard and the front end.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Utility {
    /// Votes that counted.
    pub votes: u64,
    /// Blocks proposed that became final.
    pub proposals: u64,
    /// Transactions carried (and run successfully) in those blocks.
    pub txs_served: u64,
    /// Slots where this validator was expected to vote and did not.
    pub missed_votes: u64,
    /// Slots where this validator was the leader and no block appeared.
    pub missed_turns: u64,
    /// Utility points earned in total.
    pub points: u64,
    /// Reward coins earned in total (smallest units).
    pub earned: u128,
    /// Coins earned from fees in total (smallest units).
    pub earned_fees: u128,
}

/// Splits `pool` among `points` in proportion. Whatever is left over after
/// rounding goes to `dust_to`, which must be one of the entries. The amounts
/// always add up to exactly `pool`. Empty if nobody earned points.
pub fn split(pool: u128, points: &[(Address, u64)], dust_to: Address) -> Vec<(Address, u128)> {
    let total: u128 = points.iter().map(|(_, p)| u128::from(*p)).sum();
    if total == 0 {
        return Vec::new();
    }

    // pool/total*p + (pool%total)*p/total avoids the overflow that pool*p can
    // hit. It is safe while each validator's points fit in 32 bits (they are
    // tens here); with 64-bit points the second term could overflow.
    let mut shares: Vec<(Address, u128)> = points
        .iter()
        .map(|(who, p)| {
            let p = u128::from(*p);
            (*who, pool / total * p + (pool % total) * p / total)
        })
        .collect();

    let dust = pool - shares.iter().map(|(_, amount)| amount).sum::<u128>();
    if let Some(entry) = shares.iter_mut().find(|(who, _)| *who == dust_to) {
        entry.1 += dust;
    }
    shares
}
