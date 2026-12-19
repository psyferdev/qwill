//! Seats: who holds a place in the validator set, and the bond that pays for it.
//!
//! ```text
//! account -> { bond, leaves_at }
//! ```
//!
//! Dev notes:
//! - **One account, one seat, one vote, one bond.** Every seat locks the same `SEAT_BOND`.
//!   Votes are counted by seat (see `Chain::quorum`), never by money. A seat
//!   is also what earns rewards, by utility (`rewards.rs`).
//! - **Having a seat is separate from having a vote key.** A seat votes only
//!   while it holds a seat AND a live vote key (`VoteKeys`). Applying for a
//!   seat is announcing a first vote key from an account that has none, with
//!   the bond in its balance. The chain locks the bond when the announcement
//!   goes into a block.
//! - **The validator set changes only at the start of an epoch.** A new seat's first key must go
//!   live at the start of an epoch (`check_join`), and a seat that asks to leave stops
//!   voting at the next one (`request_exit`). So inside an epoch the validator set,
//!   the quorum and the order of leaders never change. Rotating a vote key
//!   is not a seat change and can happen any time.
//! - **Unbonding takes `UNBOND_DAYS` (3).** A seat that asks to leave stops
//!   voting at the start of the next epoch, and its bond comes back `unbond_epochs` epochs
//!   after that (`UNBOND_EPOCHS`, 25 epochs at 4 s slots). The delay is the
//!   window in which evidence of misbehaviour can still take part of the bond
//!   (`slashing.rs`); a slashed seat's bond stays locked at least one epoch. With `0` the bond
//!   comes back with the last block the seat voted in, which is what the tests
//!   and `qwill devnet --unbond-epochs 0` use so a leave can be watched. A bond
//!   pulled out at once cannot pay for misbehaviour found later, so keep the
//!   real value above zero once slashing exists.
//! - **The length is a field, not a constant.** `Seats` carries `unbond_epochs`
//!   (default `UNBOND_EPOCHS`), and a devnet may set a shorter one at the start
//!   (`set_unbond_epochs`). Never change it while a seat is leaving: its release
//!   slot would move.
//! - **An unbonding seat holds its bond but not its place.** It no longer
//!   votes and no longer counts against `MAX_SEATS`, but it still "holds a
//!   seat", so the account cannot apply again until the bond is released.
//!   Instant finality means a seat that has left cannot rewrite history; a node
//!   that joins later should start from a recent checkpoint instead of trusting
//!   old keys (not built).
//! - **Bond coins live in the ledger as locked, not here.** `Seats` only
//!   records how much each seat locked (`Ledger::lock` and `unlock` move it).
//! - **The validator set never shrinks below `MIN_SEATS`**, so a leave request that
//!   would do it is refused.
//! - **A seat may leave before it ever votes.** Apply, then ask to leave in
//!   the same epoch, and the seat opens and closes on the same epoch start with
//!   the bond returned and nothing earned. It costs the chain two small
//!   transactions and nothing else. If that churn ever matters, refuse a leave
//!   until the seat's first key is live.

use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::settings::{MAX_SEATS, MIN_SEATS, SLOTS_PER_EPOCH, UNBOND_EPOCHS};
use qwill_contracts::Address;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seats {
    seats: BTreeMap<Address, Seat>,
    /// Epochs a bond stays locked after its seat stops voting.
    unbond_epochs: u64,
}

impl Default for Seats {
    fn default() -> Self {
        Self {
            seats: BTreeMap::new(),
            unbond_epochs: UNBOND_EPOCHS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    /// Coins locked for this seat.
    pub bond: u128,
    /// The first slot it votes in (0 for a founder).
    pub joins_at: u64,
    /// The first slot the seat no longer votes in, once it has asked to leave
    /// (or been slashed).
    pub leaves_at: Option<u64>,
    /// The slot it was caught double voting in, once slashed (`slashing.rs`).
    pub slashed_at: Option<u64>,
}

impl Seats {
    /// State-root leaves: one per seat, keyed by address: bond (16), first
    /// voting slot (8), then 1 and the leaving slot (8), or 0, then 1 and the
    /// slot it was slashed for (8), or 0.
    pub(crate) fn state_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = vec![(
            b"~unbond_epochs".to_vec(),
            self.unbond_epochs.to_be_bytes().to_vec(),
        )];
        out.extend(self.seats.iter().map(|(who, seat)| {
            let mut v = seat.bond.to_be_bytes().to_vec();
            v.extend_from_slice(&seat.joins_at.to_be_bytes());
            match seat.leaves_at {
                Some(at) => {
                    v.push(1);
                    v.extend_from_slice(&at.to_be_bytes());
                }
                None => v.push(0),
            }
            match seat.slashed_at {
                Some(at) => {
                    v.push(1);
                    v.extend_from_slice(&at.to_be_bytes());
                }
                None => v.push(0),
            }
            (who.0.to_vec(), v)
        }));
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Epochs a bond stays locked after its seat stops voting.
    pub fn unbond_epochs(&self) -> u64 {
        self.unbond_epochs
    }

    /// Sets the unbonding length. Only at the start, before any seat leaves.
    pub fn set_unbond_epochs(&mut self, epochs: u64) {
        self.unbond_epochs = epochs;
    }

    /// The slot a seat's bond comes back, once it has asked to leave.
    pub fn release_at(&self, who: Address) -> Option<u64> {
        self.seats
            .get(&who)
            .and_then(|seat| self.release_slot(seat))
    }

    fn release_slot(&self, seat: &Seat) -> Option<u64> {
        // A slashed seat keeps its bond locked for at least one epoch even on
        // a devnet with no unbonding, so correlated evidence can still reach
        // it (`slashing.rs`).
        let epochs = if seat.slashed_at.is_some() {
            self.slash_window_epochs()
        } else {
            self.unbond_epochs
        };
        seat.leaves_at
            .map(|leaves| leaves.saturating_add(epochs.saturating_mul(SLOTS_PER_EPOCH)))
    }

    /// Writes every seat into a snapshot (`snapshot.rs`).
    pub(crate) fn snapshot_write(&self, mut put: Put) -> Put {
        put = put.u64(self.unbond_epochs).u64(self.seats.len() as u64);
        for (who, seat) in &self.seats {
            put = put.address(*who).u128(seat.bond).u64(seat.joins_at);
            put = put_opt(put, seat.leaves_at);
            put = put_opt(put, seat.slashed_at);
        }
        put
    }

    /// Reads what `snapshot_write` wrote.
    pub(crate) fn snapshot_read(reader: &mut Reader) -> Result<Self> {
        let unbond_epochs = reader.u64("unbonding epochs")?;
        let count = reader.u64("number of seats")?;
        let mut seats = BTreeMap::new();
        let mut last: Option<Address> = None;
        for _ in 0..count {
            let who = reader.address("seat")?;
            if last.is_some_and(|l| l >= who) {
                return Err(Error::Malformed("seats out of order"));
            }
            last = Some(who);
            let seat = Seat {
                bond: reader.u128("bond")?,
                joins_at: reader.u64("first voting slot")?,
                leaves_at: read_opt(reader, "leaving slot")?,
                slashed_at: read_opt(reader, "slashed slot")?,
            };
            seats.insert(who, seat);
        }
        Ok(Self {
            seats,
            unbond_epochs,
        })
    }

    /// The correlation window, in epochs: the unbonding time, at least one.
    pub fn slash_window_epochs(&self) -> u64 {
        self.unbond_epochs.max(1)
    }

    /// Takes `percent` of `who`'s bond for double voting at `offense`, marks
    /// the seat slashed and, if it was not leaving already, makes it stop
    /// voting at the next epoch start after `now`. Returns what was taken.
    /// The caller has checked the evidence and that the seat was not slashed
    /// before, and moves the coins.
    pub fn slash(&mut self, who: Address, offense: u64, now: u64, percent: u64) -> Result<u128> {
        let seat = self.seats.get_mut(&who).ok_or(Error::NoSeat(who))?;
        if seat.slashed_at.is_some() {
            return Err(Error::AlreadySlashed(who));
        }
        let taken = crate::slashing::percent_of(seat.bond, percent);
        seat.bond -= taken;
        seat.slashed_at = Some(offense);
        // Leaving later than the next epoch start is not allowed to stand.
        let out = next_epoch_start(now);
        seat.leaves_at = Some(seat.leaves_at.map_or(out, |at| at.min(out)));
        Ok(taken)
    }

    /// Seats slashed for a slot within `slash_window_epochs` epochs of
    /// `offense`, either side, with what is left of their bonds.
    pub fn slashed_near(&self, offense: u64) -> Vec<(Address, u128)> {
        let window = self.slash_window_epochs().saturating_mul(SLOTS_PER_EPOCH);
        self.seats
            .iter()
            .filter(|(_, seat)| {
                seat.slashed_at
                    .is_some_and(|at| at.abs_diff(offense) <= window)
            })
            .map(|(who, seat)| (*who, seat.bond))
            .collect()
    }

    /// Takes `percent` of what is left of `who`'s bond (a correlated slash).
    /// Returns what was taken.
    pub fn take(&mut self, who: Address, percent: u64) -> u128 {
        self.seats.get_mut(&who).map_or(0, |seat| {
            let taken = crate::slashing::percent_of(seat.bond, percent);
            seat.bond -= taken;
            taken
        })
    }

    /// Seats still voting at `slot`, counting those that have not asked to
    /// leave and those that leave later.
    pub fn voting_at(&self, slot: u64) -> usize {
        self.seats
            .values()
            .filter(|seat| seat.leaves_at.is_none_or(|leaves| slot < leaves))
            .count()
    }

    pub fn get(&self, who: Address) -> Option<&Seat> {
        self.seats.get(&who)
    }

    /// Whether the account holds a seat (waiting, voting or leaving).
    pub fn holds(&self, who: Address) -> bool {
        self.seats.contains_key(&who)
    }

    /// Whether the seat may vote at `slot` (it also needs a live vote key).
    pub fn active_at(&self, who: Address, slot: u64) -> bool {
        self.seats
            .get(&who)
            .is_some_and(|seat| seat.leaves_at.is_none_or(|leaves| slot < leaves))
    }

    /// Every seat, in address order.
    pub fn iter(&self) -> impl Iterator<Item = (Address, &Seat)> {
        self.seats.iter().map(|(who, seat)| (*who, seat))
    }

    /// Seats held, counting waiting and leaving ones.
    pub fn len(&self) -> usize {
        self.seats.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seats.is_empty()
    }

    /// Seats that have not asked to leave.
    pub fn staying(&self) -> usize {
        self.seats
            .values()
            .filter(|seat| seat.leaves_at.is_none())
            .count()
    }

    /// Coins locked in all bonds.
    pub fn bonded(&self) -> u128 {
        self.seats.values().map(|seat| seat.bond).sum()
    }

    /// Whether a new seat whose first key goes live at `first_slot` may be
    /// opened: at the start of an epoch, and with room in the validator set at that epoch. A seat
    /// that will have left by then leaves room, even if its bond is still locked.
    pub fn check_join(&self, first_slot: u64) -> Result<()> {
        if !is_epoch_start(first_slot) {
            return Err(Error::NotEpochStart {
                epoch: SLOTS_PER_EPOCH,
                got: first_slot,
            });
        }
        if self.voting_at(first_slot) >= MAX_SEATS {
            return Err(Error::SetFull(MAX_SEATS));
        }
        // At most a third of the seats already there may join in one epoch
        // (at least one): taking two thirds of the set takes many epochs, in
        // plain sight, with room for others to join meanwhile (QW-13).
        let joining = self
            .seats
            .values()
            .filter(|seat| seat.joins_at == first_slot)
            .count();
        let staying = self
            .seats
            .values()
            .filter(|seat| seat.joins_at < first_slot)
            .filter(|seat| seat.leaves_at.is_none_or(|leaves| first_slot < leaves))
            .count();
        let limit = (staying / 3).max(1);
        if joining >= limit {
            return Err(Error::EpochFull { first_slot, limit });
        }
        Ok(())
    }

    /// Whether `who` may ask to leave now. Changes nothing.
    pub fn check_exit(&self, who: Address) -> Result<()> {
        let seat = self.seats.get(&who).ok_or(Error::NoSeat(who))?;
        if seat.leaves_at.is_some() {
            return Err(Error::AlreadyLeaving(who));
        }
        if self.staying() <= MIN_SEATS {
            return Err(Error::TooFewSeats(MIN_SEATS));
        }
        Ok(())
    }

    /// Opens a seat with `bond` locked. The caller has already checked the
    /// rules and locked the coins.
    pub fn open(&mut self, who: Address, bond: u128, joins_at: u64) {
        self.seats.insert(
            who,
            Seat {
                bond,
                joins_at,
                leaves_at: None,
                slashed_at: None,
            },
        );
    }

    /// The seat asks to leave at the start of the next epoch after `now`. Returns the
    /// slot it stops voting in.
    pub fn request_exit(&mut self, who: Address, now: u64) -> Result<u64> {
        self.check_exit(who)?;
        let leaves_at = next_epoch_start(now);
        if let Some(seat) = self.seats.get_mut(&who) {
            seat.leaves_at = Some(leaves_at);
        }
        Ok(leaves_at)
    }

    /// Closes every seat whose bond is due back when the chain is about to
    /// fill `next_slot`, and says who gets how much.
    pub fn release_due(&mut self, next_slot: u64) -> Vec<(Address, u128)> {
        let due: Vec<Address> = self
            .seats
            .iter()
            .filter(|(_, seat)| self.release_slot(seat).is_some_and(|at| at <= next_slot))
            .map(|(who, _)| *who)
            .collect();
        due.into_iter()
            .filter_map(|who| self.seats.remove(&who).map(|seat| (who, seat.bond)))
            .collect()
    }
}

pub(crate) fn put_opt(put: Put, value: Option<u64>) -> Put {
    match value {
        Some(v) => put.byte(1).u64(v),
        None => put.byte(0),
    }
}

pub(crate) fn read_opt(reader: &mut Reader, what: &'static str) -> Result<Option<u64>> {
    match reader.byte(what)? {
        0 => Ok(None),
        1 => Ok(Some(reader.u64(what)?)),
        _ => Err(Error::Malformed(what)),
    }
}

/// Whether `slot` is the first slot of an epoch.
pub fn is_epoch_start(slot: u64) -> bool {
    slot.is_multiple_of(SLOTS_PER_EPOCH)
}

/// Which epoch `slot` falls in, counting from 1 (slots 0..2,664 are epoch 1).
pub fn epoch_of(slot: u64) -> u64 {
    slot / SLOTS_PER_EPOCH + 1
}

/// How far into its epoch `slot` is, in slots (0 at an epoch start).
pub fn epoch_age(slot: u64) -> u64 {
    slot % SLOTS_PER_EPOCH
}

/// The first slot of the next epoch after `slot` (never `slot` itself).
pub fn next_epoch_start(slot: u64) -> u64 {
    (slot / SLOTS_PER_EPOCH + 1) * SLOTS_PER_EPOCH
}
