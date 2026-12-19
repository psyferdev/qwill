//! Slashing: two votes from one seat for two blocks in one slot cost it part
//! of its bond, and more than a third caught together cost them all of it.

use qwill_chain::{
    next_epoch_start, Coin, Config, Devnet, Error, Evidence, SlotResult, Tx, TxKind, TxOutcome,
    Vote, SLASH_DOUBLE_SIGN_PERCENT, SLASH_FINDER_PERCENT, SLOTS_PER_EPOCH,
};
use qwill_contracts::Address;

fn net(validators: usize) -> Devnet {
    Devnet::new(&Config {
        validators,
        flaky: false,
        traffic: false,
        unbond_epochs: 0,
        ..Config::default()
    })
    .expect("devnet starts")
}

/// Every coin is somewhere: in a balance or in a seat bond.
fn assert_conserved(net: &Devnet) {
    let chain = net.chain();
    let held: u128 = chain
        .ledger
        .holders(Coin::Native)
        .iter()
        .map(|(_, a)| a)
        .sum();
    assert_eq!(held + chain.seats.bonded(), chain.ledger.issued());
}

fn play(net: &mut Devnet, slots: u64) -> Vec<qwill_chain::Finalized> {
    (0..slots)
        .filter_map(|_| match net.step().result {
            SlotResult::Finalized(done) => Some(done),
            SlotResult::Skipped { .. } => None,
        })
        .collect()
}

fn slashed_in(blocks: &[qwill_chain::Finalized]) -> Vec<(Address, TxOutcome)> {
    blocks
        .iter()
        .flat_map(|b| &b.txs)
        .filter(|tx| matches!(tx.kind, TxKind::Evidence { .. }))
        .map(|tx| match &tx.kind {
            TxKind::Evidence { offender, .. } => (*offender, tx.outcome.clone()),
            _ => unreachable!(),
        })
        .collect()
}

#[test]
fn a_double_vote_costs_a_tenth_of_the_bond() {
    let mut net = play_and(4, 5);
    let bob = net.address_of("bob").unwrap();
    let bond = net.chain().seats.get(bob).unwrap().bond;
    let issued = net.chain().ledger.issued();

    let evidence = net.double_vote("bob").unwrap();
    assert_eq!(evidence.offender(), bob);
    // Evidence against a seat that is already being punished is not queued twice.
    assert!(matches!(
        net.double_vote("bob"),
        Err(Error::AlreadySlashed(_))
    ));

    let proposer = net.chain().leader(net.chain().next_slot()).unwrap();
    let proposer_before = net.chain().ledger.balance(proposer);
    let blocks = play(&mut net, 1);
    assert_eq!(blocks[0].proposer, proposer);
    let found = slashed_in(&blocks);
    assert_eq!(found.len(), 1);
    let TxOutcome::Slashed {
        offender,
        taken,
        paid,
        burned,
        leaves_at,
        correlated,
    } = &found[0].1
    else {
        panic!("not slashed: {:?}", found[0].1);
    };
    assert_eq!(*offender, bob);
    assert_eq!(*taken, bond * u128::from(SLASH_DOUBLE_SIGN_PERCENT) / 100);
    assert_eq!(*paid, taken * u128::from(SLASH_FINDER_PERCENT) / 100);
    assert_eq!(paid + burned, *taken);
    assert!(correlated.is_empty(), "one of four is no attack");
    assert_eq!(*leaves_at, next_epoch_start(evidence.slot()));

    let chain = net.chain();
    let seat = chain.seats.get(bob).unwrap();
    assert_eq!(seat.bond, bond - taken);
    assert_eq!(seat.slashed_at, Some(evidence.slot()));
    assert_eq!(seat.leaves_at, Some(SLOTS_PER_EPOCH));
    assert_eq!(chain.ledger.issued(), issued - burned + rewards(&blocks));
    // The proposer got the finder's share on top of its reward.
    let earned: u128 = blocks[0]
        .rewards
        .iter()
        .filter(|r| r.who == proposer)
        .map(|r| r.amount + r.fees)
        .sum();
    assert_eq!(
        chain.ledger.balance(proposer),
        proposer_before + paid + earned
    );
    assert_conserved(&net);

    // The same votes again: refused when queued, and by the chain itself.
    let again = net.submit_raw(Tx::Evidence(evidence.clone()));
    assert!(matches!(again, Err(Error::AlreadySlashed(_))), "{again:?}");
    let slot = net.chain().next_slot();
    assert!(net.chain().check_evidence(slot, &evidence).is_err());
}

/// Plays `slots` slots of a fresh `validators`-seat devnet.
fn play_and(validators: usize, slots: u64) -> Devnet {
    let mut net = net(validators);
    play(&mut net, slots);
    net
}

fn rewards(blocks: &[qwill_chain::Finalized]) -> u128 {
    blocks
        .iter()
        .flat_map(|b| &b.rewards)
        .map(|r| r.amount)
        .sum()
}

#[test]
fn evidence_that_proves_nothing_is_refused() {
    let mut net = play_and(4, 4);
    let carol = net.address_of("carol").unwrap();
    let real = net.double_vote("carol").unwrap();
    let slot = net.chain().next_slot();
    let chain = net.chain();

    // Two votes for the same block are no crime, and can't even be written.
    let same = Evidence {
        a: real.a.clone(),
        b: real.a.clone(),
    };
    assert!(chain.check_evidence(slot, &same).is_err());
    assert!(Tx::decode(&Tx::Evidence(same).encode()).is_err());

    // A signature for another block: the vote key never signed this.
    let mut forged = real.clone();
    forged.b.block[0] ^= 1;
    let forged = Evidence::new(forged.a, forged.b);
    assert!(matches!(
        chain.check_evidence(slot, &forged),
        Err(Error::BadVote(_))
    ));

    // Somebody else's vote dressed up as carol's.
    let dave = net.address_of("dave").unwrap();
    let mut theirs = real.clone();
    theirs.a.voter = dave;
    theirs.b.voter = dave;
    assert!(chain.check_evidence(slot, &theirs).is_err());

    // Votes "from" the slot being built, or later.
    let mut early = real.clone();
    for vote in [&mut early.a, &mut early.b] {
        vote.slot = slot;
        vote.signature = vec![0; vote.signature.len()];
    }
    assert!(matches!(
        chain.check_evidence(slot, &early),
        Err(Error::BadEvidence(_))
    ));

    // An account without a seat.
    let nobody = Address([9; 20]);
    let stray = Evidence::new(
        Vote {
            voter: nobody,
            ..real.a.clone()
        },
        Vote {
            voter: nobody,
            ..real.b.clone()
        },
    );
    assert!(matches!(
        chain.check_evidence(slot, &stray),
        Err(Error::NoSeat(_))
    ));

    // The genuine pair still stands.
    assert!(chain.check_evidence(slot, &real).is_ok());
    assert_eq!(real.offender(), carol);
    assert_conserved(&net);
}

#[test]
fn more_than_a_third_caught_together_lose_everything() {
    // Seven seats: two caught is 6/21 of the set, under a third; three is over.
    let mut net = play_and(7, 3);
    let names = ["alice", "bob", "carol"];
    let who: Vec<Address> = names.iter().map(|n| net.address_of(n).unwrap()).collect();
    let bond = net.chain().seats.get(who[0]).unwrap().bond;
    let tenth = bond * u128::from(SLASH_DOUBLE_SIGN_PERCENT) / 100;

    for name in &names[..2] {
        net.double_vote(name).unwrap();
        play(&mut net, 1);
    }
    for seat in &who[..2] {
        assert_eq!(net.chain().seats.get(*seat).unwrap().bond, bond - tenth);
    }

    net.double_vote("carol").unwrap();
    let blocks = play(&mut net, 1);
    let found = slashed_in(&blocks);
    let TxOutcome::Slashed { correlated, .. } = &found[0].1 else {
        panic!("not slashed: {:?}", found[0].1);
    };
    let mut hit: Vec<Address> = correlated.iter().map(|(a, _)| *a).collect();
    hit.sort();
    let mut expected = who.clone();
    expected.sort();
    assert_eq!(hit, expected, "all three lose the rest");
    for seat in &who {
        assert_eq!(net.chain().seats.get(*seat).unwrap().bond, 0);
    }
    assert_conserved(&net);
}

#[test]
fn a_slashed_seat_stops_voting_and_gets_what_is_left_back() {
    let mut net = play_and(5, 3);
    let dave = net.address_of("dave").unwrap();
    let bond = net.chain().seats.get(dave).unwrap().bond;
    net.double_vote("dave").unwrap();
    play(&mut net, 1);
    let left = net.chain().seats.get(dave).unwrap().bond;
    assert!(left < bond);
    let before = net.chain().ledger.balance(dave);

    // Out of the set at the next epoch start; with no unbonding on this
    // devnet a slashed bond still waits one epoch, so correlated evidence can
    // reach it.
    let out = SLOTS_PER_EPOCH;
    let now = net.chain().next_slot();
    play(&mut net, out + 1 - now);
    assert!(!net.chain().validators(out).contains(&dave));
    assert!(
        net.chain().seats.get(dave).is_some(),
        "the bond is still held"
    );

    let release = net.chain().seats.release_at(dave).unwrap();
    assert_eq!(release, 2 * SLOTS_PER_EPOCH);
    let now = net.chain().next_slot();
    let blocks = play(&mut net, release + 1 - now);
    assert!(net.chain().seats.get(dave).is_none());
    let paid_to_dave: u128 = blocks
        .iter()
        .flat_map(|b| &b.released)
        .filter(|r| r.who == dave)
        .map(|r| r.amount)
        .sum();
    assert_eq!(paid_to_dave, left);
    assert!(net.chain().ledger.balance(dave) >= before + left);
    assert_conserved(&net);
}

#[test]
fn a_replayed_journal_slashes_the_same_seat() {
    let mut net = play_and(4, 3);
    net.double_vote("alice").unwrap();
    play(&mut net, 3);
    let mut inputs = Vec::new();
    inputs.extend(net.take_inputs());

    let mut again = Devnet::new(&Config {
        validators: 4,
        flaky: false,
        traffic: false,
        unbond_epochs: 0,
        ..Config::default()
    })
    .unwrap();
    for input in &inputs {
        again.replay(input).unwrap();
    }
    let alice = net.address_of("alice").unwrap();
    assert_eq!(again.chain().seats.get(alice), net.chain().seats.get(alice));
    assert_eq!(again.chain().ledger.issued(), net.chain().ledger.issued());
    assert_eq!(again.chain().state_root(), net.chain().state_root());
}
