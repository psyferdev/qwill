//! Seats and bonds: who may vote, what it costs, and how the validator set changes.
//!
//! The rules under test (see `seats.rs`):
//! - a seat costs `SEAT_BOND`, locked while the seat exists;
//! - the validator set changes only at the start of an epoch, in both directions;
//! - leaving is instant: the bond comes back with the last block the seat
//!   voted in;
//! - every coin is either a balance or a bond, always.
//!
//! If one of these fails, run `qwill devnet` and read the log: it shows joins
//! and leaves as they happen.

use qwill_chain::Seats;
use qwill_chain::{
    is_epoch_start, next_epoch_start, shake, Config, Devnet, Error, SlotReport, SlotResult, Tx,
    TxOutcome, Validator, MAX_SEATS, MIN_ACTIVATION_DELAY, MIN_SEATS, SEAT_BOND, SLOTS_PER_EPOCH,
    SLOT_SECONDS, UNBOND_DAYS, UNBOND_EPOCHS,
};
use qwill_contracts::Address;
use std::collections::BTreeMap;

/// A quiet devnet whose bonds come back at once. The real unbonding is 3 days
/// (about 65,000 slots), far too long to play in a test; the tests of the
/// delay itself use a short one of their own.
fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        unbond_epochs: 0,
        ..Config::default()
    }
}

fn net() -> Devnet {
    Devnet::new(&steady()).expect("devnet starts")
}

/// Plays slots until the chain is about to fill `slot`, keeping the reports.
fn play_until(net: &mut Devnet, slot: u64) -> Vec<SlotReport> {
    let mut reports = Vec::new();
    while net.chain().next_slot() < slot {
        reports.push(net.step());
    }
    reports
}

/// Every slot finalized, every vote counted, nobody missing. When the devnet
/// and the chain disagree about who is in the validator set, this is what breaks.
fn assert_smooth(reports: &[SlotReport]) {
    for report in reports {
        let SlotResult::Finalized(done) = &report.result else {
            panic!("slot {} was not final: {:?}", report.slot, report.result);
        };
        assert_eq!(done.bad_votes, 0, "bad votes in slot {}", report.slot);
        assert!(done.absent.is_empty(), "absent in slot {}", report.slot);
    }
}

/// Makes a wallet and taps the faucet until it can pay for a seat.
fn fund(net: &mut Devnet, name: &str) -> Address {
    let who = net.create_wallet(name).unwrap();
    play_until(net, 8); // the faucet's giver has to earn some coins first
    while net.chain().ledger.balance(who) < SEAT_BOND {
        net.faucet(who).unwrap();
        let next = net.chain().next_slot();
        play_until(net, next + 2);
    }
    who
}

/// Every coin is in a balance or in a bond. Only works with traffic off.
fn assert_conserved(net: &Devnet) {
    let ledger = &net.chain().ledger;
    let held: u128 = net
        .accounts()
        .iter()
        .chain(net.wallets().iter())
        .map(|(_, address)| ledger.balance(*address))
        .sum();
    assert_eq!(held + net.chain().seats.bonded(), ledger.issued());
}

/// The first slot a new application could go live on, as `join` picks it.
fn earliest_epoch(net: &Devnet) -> u64 {
    (net.chain().next_slot() + MIN_ACTIVATION_DELAY + 2).next_multiple_of(SLOTS_PER_EPOCH)
}

/// A wallet's seed, the same one the devnet uses.
fn wallet_seed(name: &str) -> [u8; 32] {
    shake::<32>("qwill/devnet/wallet/v0", &[name.as_bytes()])
}

// ── The starting validator set ────────────────────────────────────────────────

#[test]
fn founders_start_with_a_bond_and_the_books_balance() {
    let mut net = net();
    let seats = &net.chain().seats;
    assert_eq!(seats.len(), steady().validators);
    assert_eq!(seats.bonded(), steady().validators as u128 * SEAT_BOND);
    assert_conserved(&net);
    for _ in 0..40 {
        net.step();
    }
    assert_conserved(&net);
}

// ── Joining ────────────────────────────────────────────────────────────

#[test]
fn a_wallet_joins_at_an_epoch_start_and_then_votes() {
    let mut net = net();
    let mina = fund(&mut net, "mina");
    let before = net.chain().ledger.balance(mina);

    let first = net.join("mina").unwrap();
    assert!(
        is_epoch_start(first),
        "first key goes live at the start of an epoch"
    );
    assert_eq!(first, earliest_epoch(&net));

    // Until the epoch turns the validator set is the same size, even though the seat
    // already exists and its bond is already locked.
    let early = play_until(&mut net, first);
    assert_smooth(&early);
    assert!(net.chain().seats.holds(mina));
    assert_eq!(net.chain().ledger.balance(mina), before - SEAT_BOND);
    assert!(early.iter().all(|r| r.validators == steady().validators));
    assert_conserved(&net);

    // From the epoch on, it votes like everyone else.
    let late = play_until(&mut net, first + 8);
    assert_smooth(&late);
    assert_eq!(late[0].slot, first);
    assert!(late.iter().all(|r| r.validators == steady().validators + 1));
    let voted = late.iter().any(|r| match &r.result {
        SlotResult::Finalized(done) => done.voters.contains(&mina),
        _ => false,
    });
    assert!(voted, "the new seat never voted");
    assert!(
        net.chain().ledger.balance(mina) > before - SEAT_BOND,
        "and it should have been paid"
    );
    assert_conserved(&net);
}

#[test]
fn a_seat_cannot_be_taken_twice_or_without_coins() {
    let mut net = net();
    // No coins at all.
    net.create_wallet("zoe").unwrap();
    assert!(matches!(
        net.join("zoe"),
        Err(Error::InsufficientFunds { .. })
    ));
    // Already seated.
    assert!(matches!(net.join("alice"), Err(Error::AlreadySeated(_))));
    // Nobody by that name.
    assert!(net.join("nobody").is_err());
}

#[test]
fn the_chain_itself_refuses_a_first_key_off_an_epoch_start() {
    // `Devnet::join` always picks a good slot, so go around it: build the
    // announcement by hand and ask the chain.
    let mut net = net();
    fund(&mut net, "mina");
    let slot = net.chain().next_slot();
    let off_epoch = next_epoch_start(slot + MIN_ACTIVATION_DELAY) + 1;
    let (_, bytes) = Validator::new_joining(
        "mina",
        &wallet_seed("mina"),
        5,
        off_epoch,
        net.chain().chain_id(),
    )
    .unwrap();
    let result = net
        .chain()
        .admit(slot, &Tx::Announce(bytes), &mut BTreeMap::new());
    assert!(
        matches!(result, Err(Error::NotEpochStart { got, .. }) if got == off_epoch),
        "{result:?}"
    );
}

#[test]
fn the_chain_itself_refuses_an_application_without_the_bond() {
    let net = net();
    let slot = net.chain().next_slot();
    let on_epoch = (slot + MIN_ACTIVATION_DELAY).next_multiple_of(SLOTS_PER_EPOCH);
    let (_, bytes) = Validator::new_joining(
        "broke",
        &wallet_seed("broke"),
        5,
        on_epoch,
        net.chain().chain_id(),
    )
    .unwrap();
    let result = net
        .chain()
        .admit(slot, &Tx::Announce(bytes), &mut BTreeMap::new());
    assert!(
        matches!(result, Err(Error::InsufficientFunds { need, .. }) if need == SEAT_BOND),
        "{result:?}"
    );
}

#[test]
fn a_full_validator_set_turns_applicants_away() {
    let mut seats = Seats::default();
    for i in 0..MAX_SEATS {
        seats.open(Address::from_byte(i as u8 + 1), SEAT_BOND, 0);
    }
    assert!(matches!(
        seats.check_join(SLOTS_PER_EPOCH),
        Err(Error::SetFull(max)) if max == MAX_SEATS
    ));
}

#[test]
fn qw13_at_most_a_third_of_the_set_joins_in_one_epoch() {
    let mut seats = Seats::default();
    for i in 0..9 {
        seats.open(Address::from_byte(i + 1), SEAT_BOND, 0);
    }
    // Nine seats: three may join at the next epoch, and no more.
    for i in 0..3 {
        assert!(seats.check_join(SLOTS_PER_EPOCH).is_ok());
        seats.open(Address::from_byte(50 + i), SEAT_BOND, SLOTS_PER_EPOCH);
    }
    assert!(matches!(
        seats.check_join(SLOTS_PER_EPOCH),
        Err(Error::EpochFull { limit: 3, .. })
    ));
    // The epoch after counts the new seats among those already there: four.
    assert!(seats.check_join(2 * SLOTS_PER_EPOCH).is_ok());
    // A small set still lets one in each epoch.
    let mut small = Seats::default();
    small.open(Address::from_byte(1), SEAT_BOND, 0);
    assert!(small.check_join(SLOTS_PER_EPOCH).is_ok());
    small.open(Address::from_byte(2), SEAT_BOND, SLOTS_PER_EPOCH);
    assert!(small.check_join(SLOTS_PER_EPOCH).is_err());
}

// ── Leaving ────────────────────────────────────────────────────────────

#[test]
fn leaving_stops_the_vote_at_the_next_epoch_and_pays_the_bond_back_at_once() {
    let mut net = net();
    let mina = fund(&mut net, "mina");
    let first = net.join("mina").unwrap();
    play_until(&mut net, first + 4);
    assert!(net.chain().seats.holds(mina));

    net.leave("mina").unwrap();
    let leave_slot = net.chain().next_slot();
    let reports = play_until(&mut net, leave_slot + 2 * SLOTS_PER_EPOCH + 2);
    assert_smooth(&reports);

    // The chain says when.
    let leaves_at = reports
        .iter()
        .filter_map(|r| match &r.result {
            SlotResult::Finalized(done) => Some(&done.txs),
            _ => None,
        })
        .flatten()
        .find_map(|tx| match tx.outcome {
            TxOutcome::Leaving { leaves_at } => Some(leaves_at),
            _ => None,
        })
        .expect("the leave went through");
    assert!(is_epoch_start(leaves_at));
    assert_eq!(leaves_at, next_epoch_start(leave_slot));

    for report in &reports {
        let SlotResult::Finalized(done) = &report.result else {
            continue;
        };
        if report.slot < leaves_at {
            assert_eq!(report.validators, steady().validators + 1);
        } else {
            assert_eq!(report.validators, steady().validators);
            assert!(!done.voters.contains(&mina), "voted after leaving");
        }
    }

    // The bond comes back exactly once, in the last block the seat voted in.
    let released: Vec<_> = reports
        .iter()
        .filter_map(|r| match &r.result {
            SlotResult::Finalized(done) => Some((r.slot, &done.released)),
            _ => None,
        })
        .flat_map(|(slot, list)| list.iter().map(move |item| (slot, item)))
        .collect();
    assert_eq!(released.len(), 1);
    let (slot, item) = released[0];
    assert_eq!(item.who, mina);
    assert_eq!(item.amount, SEAT_BOND);
    assert_eq!(
        slot,
        leaves_at - 1 + steady().unbond_epochs * SLOTS_PER_EPOCH,
        "released with the last block it voted in"
    );

    assert!(!net.chain().seats.holds(mina));
    assert!(net.chain().ledger.balance(mina) >= SEAT_BOND);
    assert_conserved(&net);
}

#[test]
fn the_validator_set_never_shrinks_below_the_minimum() {
    let config = Config {
        validators: MIN_SEATS,
        ..steady()
    };
    let mut net = Devnet::new(&config).unwrap();
    assert!(matches!(net.leave("alice"), Err(Error::TooFewSeats(n)) if n == MIN_SEATS));
}

#[test]
fn leaving_needs_a_seat_and_only_works_once() {
    let mut net = net();
    // A wallet that never joined has no seat to leave.
    net.create_wallet("kit").unwrap();
    assert!(matches!(net.leave("kit"), Err(Error::NoSeat(_))));

    // Put a fifth seat in, so a founder is free to go.
    let first = {
        fund(&mut net, "mina");
        net.join("mina").unwrap()
    };
    play_until(&mut net, first + 2);
    net.leave("alice").unwrap();
    let next = net.chain().next_slot();
    play_until(&mut net, next + 2);
    assert!(matches!(net.leave("alice"), Err(Error::AlreadyLeaving(_))));
}

#[test]
fn a_seat_that_left_can_come_back() {
    let mut net = net();
    let mina = fund(&mut net, "mina");
    let first = net.join("mina").unwrap();
    play_until(&mut net, first + 4);
    net.leave("mina").unwrap();
    let leave_slot = net.chain().next_slot();
    let gone = next_epoch_start(leave_slot);
    play_until(&mut net, gone + 2);
    assert!(!net.chain().seats.holds(mina));

    // The bond came back, so it can pay for a seat again.
    let again = net.join("mina").unwrap();
    assert!(is_epoch_start(again) && again > gone);
    let reports = play_until(&mut net, again + 8);
    assert_smooth(&reports);
    assert!(net.chain().seats.holds(mina));
    assert!(reports
        .iter()
        .any(|r| matches!(&r.result, SlotResult::Finalized(d) if d.voters.contains(&mina))));
    assert_conserved(&net);
}

// ── Unbonding ──────────────────────────────────────────────────────────

#[test]
fn the_real_unbond_is_three_days() {
    let epoch_seconds = SLOTS_PER_EPOCH * SLOT_SECONDS;
    let wait = UNBOND_EPOCHS * epoch_seconds;
    assert!(wait >= UNBOND_DAYS * 86_400, "never shorter than asked for");
    assert!(
        wait < UNBOND_DAYS * 86_400 + epoch_seconds,
        "rounded up by less than an epoch"
    );
    assert_eq!(Config::default().unbond_epochs, UNBOND_EPOCHS);
    assert_eq!(Seats::default().unbond_epochs(), UNBOND_EPOCHS);
}

#[test]
fn a_bond_stays_locked_until_the_unbonding_is_over() {
    let config = Config {
        unbond_epochs: 1,
        ..steady()
    };
    let mut net = Devnet::new(&config).unwrap();
    let mina = fund(&mut net, "mina");
    let first = net.join("mina").unwrap();
    play_until(&mut net, first + 4);
    net.leave("mina").unwrap();
    let leaves_at = next_epoch_start(net.chain().next_slot());
    // The bond comes back in the last block before one more epoch has passed.
    let released_at = leaves_at + SLOTS_PER_EPOCH - 1;

    // From the epoch it no longer votes, but the bond stays locked for an epoch.
    let waiting = play_until(&mut net, released_at);
    assert_smooth(&waiting);
    for report in &waiting {
        let SlotResult::Finalized(done) = &report.result else {
            continue;
        };
        assert!(
            done.released.is_empty(),
            "paid back early in {}",
            report.slot
        );
        if report.slot >= leaves_at {
            assert_eq!(report.validators, config.validators);
            assert!(!done.voters.contains(&mina));
        }
    }
    assert!(net.chain().seats.holds(mina));
    assert_eq!(net.chain().seats.release_at(mina), Some(released_at + 1));
    // Still holding a seat, so it cannot apply again yet.
    assert!(matches!(net.join("mina"), Err(Error::AlreadySeated(_))));
    assert_conserved(&net);

    // The slot that ends the unbonding pays the bond back.
    let last = play_until(&mut net, released_at + 1);
    assert_eq!(last.len(), 1);
    let SlotResult::Finalized(done) = &last[0].result else {
        panic!("not final: {:?}", last[0].result);
    };
    assert_eq!(done.released.len(), 1);
    assert_eq!(done.released[0].who, mina);
    assert_eq!(done.released[0].amount, SEAT_BOND);
    assert!(!net.chain().seats.holds(mina));
    assert_conserved(&net);
}

#[test]
fn a_seat_that_has_stopped_voting_no_longer_fills_the_validator_set() {
    let mut seats = Seats::default();
    for i in 0..MAX_SEATS {
        seats.open(Address::from_byte(i as u8 + 1), SEAT_BOND, 0);
    }
    // Asks to leave during the second epoch, so it stops voting at the start of
    // the third (slot 2 * SLOTS_PER_EPOCH).
    let leaver = Address::from_byte(1);
    assert_eq!(
        seats.request_exit(leaver, SLOTS_PER_EPOCH + 40).unwrap(),
        2 * SLOTS_PER_EPOCH
    );
    // At one epoch it still votes, so the validator set is full; at two there is a
    // place, even though the bond is still locked and the account still holds a
    // seat.
    assert!(matches!(
        seats.check_join(SLOTS_PER_EPOCH),
        Err(Error::SetFull(_))
    ));
    assert!(seats.check_join(2 * SLOTS_PER_EPOCH).is_ok());
    assert!(seats.holds(leaver));
}
