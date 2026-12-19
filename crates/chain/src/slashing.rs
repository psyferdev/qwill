//! Slashing: proof that a seat voted for two different blocks in one slot,
//! and what it costs.
//!
//! ```text
//!   Evidence { two votes: same voter, same slot, different blocks }
//!     └─ both signatures check against the voter's vote key for that slot
//!          └─ the seat loses SLASH_DOUBLE_SIGN_PERCENT (10%) of its bond,
//!             or all of it if more than a third of the seats were caught
//!             within one unbonding window (SLASH_CORRELATED_PERCENT)
//!          └─ SLASH_FINDER_PERCENT (10%) of what is taken goes to the block's
//!             proposer, the rest is burned
//!          └─ the seat stops voting at the next epoch start
//! ```
//!
//! Dev notes:
//! - **Why two votes are enough.** A vote key signs one message per slot and
//!   moves on (`qwill_votes`), so an honest validator cannot produce two
//!   signatures for one slot. Two of them mean a copied key, a key restored
//!   from an old backup, or a bug. Only that is slashed: being offline is
//!   never slashed, it just earns less (`rewards.rs`).
//! - **Evidence needs no signature of its own** (like a vote-key
//!   announcement, it is a `Tx` variant, not a signed body): the two vote
//!   signatures are the proof, and the runtime is never involved. It pays no
//!   fee, so only evidence that would slash something may enter a block
//!   (`Chain::admit`).
//! - **The finder's share goes to the proposer** of the block that carries
//!   the evidence. Unsigned evidence can be copied by whoever sees it, so
//!   naming a finder in it would only reward the fastest copier; Ethereum
//!   pays its whistleblower share to the proposer for the same reason.
//! - **One slash per seat.** A slashed seat is already on its way out; more
//!   evidence against it is refused. It can still lose the rest of its bond
//!   if others are caught within the window (correlated).
//! - **Correlation.** When evidence lands, every seat slashed for a slot
//!   within one unbonding window of it is counted. If they are more than a
//!   third of the seats that could vote at that slot, which is the only way
//!   finality can break, each of them loses everything that is left of its
//!   bond. The window is `unbond_epochs` epochs (at least one): a slashed
//!   seat's bond stays locked at least that long, so it can still pay.
//! - **Encoding is canonical:** the vote for the lower block hash comes first,
//!   so the same pair of votes is always the same transaction (and the same
//!   id).

use crate::block::Vote;
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};

/// Proof that `a.voter` voted for two different blocks in `a.slot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub a: Vote,
    pub b: Vote,
}

impl Evidence {
    /// Puts two votes into evidence, in canonical order. Doesn't check them:
    /// the chain does (`Chain::check_evidence`).
    pub fn new(one: Vote, two: Vote) -> Self {
        if one.block <= two.block {
            Self { a: one, b: two }
        } else {
            Self { a: two, b: one }
        }
    }

    /// Who the evidence is against.
    pub fn offender(&self) -> qwill_contracts::Address {
        self.a.voter
    }

    /// The slot both votes were cast in.
    pub fn slot(&self) -> u64 {
        self.a.slot
    }

    /// Whether the two votes have the shape of a double vote (same voter,
    /// same slot, different blocks, in canonical order). Signatures are not
    /// checked here.
    pub fn well_formed(&self) -> Result<()> {
        if self.a.voter != self.b.voter {
            return Err(Error::BadEvidence("the votes are from different accounts"));
        }
        if self.a.slot != self.b.slot {
            return Err(Error::BadEvidence("the votes are for different slots"));
        }
        if self.a.block >= self.b.block {
            return Err(Error::BadEvidence(
                "the votes are for the same block (or out of order)",
            ));
        }
        Ok(())
    }

    pub(crate) fn write(&self, put: Put) -> Put {
        write_vote(write_vote(put, &self.a), &self.b)
    }

    pub(crate) fn read(reader: &mut Reader) -> Result<Self> {
        let evidence = Self {
            a: read_vote(reader)?,
            b: read_vote(reader)?,
        };
        evidence.well_formed()?;
        Ok(evidence)
    }
}

pub(crate) fn write_vote(put: Put, vote: &Vote) -> Put {
    put.address(vote.voter)
        .u64(vote.slot)
        .raw(&vote.block)
        .bytes(&vote.signature)
}

pub(crate) fn read_vote(reader: &mut Reader) -> Result<Vote> {
    Ok(Vote {
        voter: reader.address("voter")?,
        slot: reader.u64("vote slot")?,
        block: reader.take_array::<32>("voted block")?,
        signature: reader.bytes("vote signature")?,
    })
}

/// `percent` of `amount`, rounded down.
pub(crate) fn percent_of(amount: u128, percent: u64) -> u128 {
    amount / 100 * u128::from(percent) + amount % 100 * u128::from(percent) / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vote(block: u8) -> Vote {
        Vote {
            voter: qwill_contracts::Address([7; 20]),
            slot: 9,
            block: [block; 32],
            signature: vec![1, 2, 3],
        }
    }

    #[test]
    fn order_is_canonical_and_round_trips() {
        let one = Evidence::new(vote(5), vote(2));
        let two = Evidence::new(vote(2), vote(5));
        assert_eq!(one, two);
        let bytes = one.write(Put::new()).finish();
        let mut reader = Reader::new(&bytes);
        assert_eq!(Evidence::read(&mut reader).unwrap(), one);
        reader.finish("evidence").unwrap();
    }

    #[test]
    fn shapes_that_prove_nothing_are_refused() {
        assert!(Evidence::new(vote(2), vote(2)).well_formed().is_err());
        let mut other = vote(3);
        other.slot = 10;
        assert!(Evidence::new(vote(2), other).well_formed().is_err());
        let mut other = vote(3);
        other.voter = qwill_contracts::Address([8; 20]);
        assert!(Evidence::new(vote(2), other).well_formed().is_err());
        // Out of order on the wire: refused, so there is one encoding.
        let backwards = Evidence {
            a: vote(5),
            b: vote(2),
        };
        let bytes = backwards.write(Put::new()).finish();
        assert!(Evidence::read(&mut Reader::new(&bytes)).is_err());
    }

    #[test]
    fn percent_rounds_down_without_overflow() {
        assert_eq!(percent_of(1_000, 10), 100);
        assert_eq!(percent_of(999, 10), 99);
        assert_eq!(percent_of(u128::MAX, 100), u128::MAX);
        assert_eq!(percent_of(u128::MAX, 10), u128::MAX / 10);
    }
}
