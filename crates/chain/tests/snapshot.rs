//! A snapshot rebuilds the chain exactly, and refuses to be anything else.

use qwill_chain::{
    spaces_address, Body, Chain, Coin, Config, Devnet, Error, SlotResult, SnapshotInfo,
};
use qwill_contracts::{space_method, Writer};

fn busy() -> Devnet {
    let mut net = Devnet::new(&Config {
        validators: 5,
        traffic: true,
        flaky: true,
        unbond_epochs: 0,
        ..Config::default()
    })
    .unwrap();
    for _ in 0..6 {
        net.step();
    }
    net.create_wallet("mina").unwrap();
    let mina = net.address_of("mina").unwrap();
    net.faucet(mina).unwrap();
    for _ in 0..3 {
        net.step();
    }
    net.submit_as(
        "mina",
        Body::Call {
            contract: spaces_address(),
            gas_limit: 100_000,
            input: Writer::new()
                .byte(space_method::CREATE)
                .bytes(b"snap")
                .bytes(b"<p>kept</p>")
                .bytes(b"")
                .bytes(b"")
                .finish(),
        },
    )
    .unwrap();
    net.double_vote("bob").unwrap();
    net.rotate("carol").unwrap();
    for _ in 0..30 {
        net.step();
    }
    net
}

#[test]
fn a_snapshot_rebuilds_the_same_chain() {
    let net = busy();
    let chain = net.chain();
    let bytes = chain.snapshot();
    let info = SnapshotInfo::peek(&bytes).unwrap();
    assert_eq!(info.next_slot, chain.next_slot());
    assert_eq!(info.state_root, chain.state_root());
    assert_eq!(info.head, chain.head());

    let again = Chain::from_snapshot(&bytes).unwrap();
    assert_eq!(again.state_root(), chain.state_root());
    assert_eq!(again.chain_id(), chain.chain_id());
    assert_eq!(again.snapshot(), bytes, "one state, one snapshot");
    let mina = net.address_of("mina").unwrap();
    assert_eq!(again.ledger.balance(mina), chain.ledger.balance(mina));
    assert_eq!(again.ledger.issued_of(Coin::Native), chain.ledger.issued());
    assert_eq!(again.contracts.list(), chain.contracts.list());
    let bob = net.address_of("bob").unwrap();
    assert!(again.seats.get(bob).unwrap().slashed_at.is_some());
}

#[test]
fn a_restored_chain_stands_where_the_next_block_expects() {
    let mut net = busy();
    let bytes = net.chain().snapshot();
    let before = net.chain().state_root();
    // The devnet plays on; a chain restored from the snapshot must accept
    // the very block it made, and end in the same state.
    let slot = net.chain().next_slot();
    let report = net.step();
    let SlotResult::Finalized(done) = report.result else {
        panic!("slot {slot} was skipped");
    };
    assert_eq!(done.state_root, before);
    let restored = Chain::from_snapshot(&bytes).unwrap();
    assert_eq!(restored.state_root(), done.state_root);
    assert_eq!(restored.next_slot(), slot);
}

#[test]
fn a_snapshot_that_lies_is_refused() {
    let net = busy();
    let bytes = net.chain().snapshot();

    // Any changed byte in the body: it no longer adds up to its root, or
    // no longer reads at all.
    for at in [200, bytes.len() / 2, bytes.len() - 3] {
        let mut bad = bytes.clone();
        bad[at] ^= 0x40;
        assert!(Chain::from_snapshot(&bad).is_err(), "byte {at} changed");
    }
    // A different root in the header.
    let mut bad = bytes.clone();
    let root_at = 16 + 1 + 32 + 8 + 32 + 8;
    bad[root_at] ^= 1;
    assert!(matches!(
        Chain::from_snapshot(&bad),
        Err(Error::BadSnapshot(_))
    ));
    // Cut short, extended, or not a snapshot at all.
    assert!(Chain::from_snapshot(&bytes[..bytes.len() - 1]).is_err());
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(Chain::from_snapshot(&longer).is_err());
    assert!(SnapshotInfo::peek(b"hello").is_err());
}

fn config() -> Config {
    Config {
        validators: 5,
        traffic: true,
        flaky: true,
        unbond_epochs: 0,
        ..Config::default()
    }
}

/// What a user could see of the chain, and its root.
fn fingerprint(net: &Devnet) -> String {
    let chain = net.chain();
    let mut out = format!(
        "slot {} head {:?} root {:?}\n",
        chain.next_slot(),
        chain.head(),
        chain.state_root()
    );
    for (name, address) in net.accounts().into_iter().chain(net.wallets()) {
        out.push_str(&format!(
            "{name} {address} {} {}\n",
            chain.ledger.balance(address),
            chain.ledger.nonce(address)
        ));
    }
    out
}

#[test]
fn a_saved_devnet_resumes_and_plays_on_the_same() {
    let config = config();
    let mut net = Devnet::new(&config).unwrap();
    let mut journal = Vec::new();
    for _ in 0..8 {
        net.step();
    }
    net.create_wallet("mina").unwrap();
    net.faucet(net.address_of("mina").unwrap()).unwrap();
    net.rotate("carol").unwrap();
    for _ in 0..4 {
        net.step();
    }
    // A transaction still waiting when the devnet is saved.
    net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: net.address_of("alice").unwrap(),
            amount: 7,
        },
    )
    .unwrap();
    journal.extend(net.take_inputs());
    let saved = net.save();
    let at = journal.len();

    // More happens after the save: a seat applies, someone double votes,
    // and the rotation lands.
    net.create_wallet("noor").unwrap();
    net.faucet(net.address_of("noor").unwrap()).unwrap();
    for _ in 0..30 {
        net.step();
    }
    net.double_vote("dave").unwrap();
    for _ in 0..20 {
        net.step();
    }
    journal.extend(net.take_inputs());

    let mut resumed = Devnet::resume(&config, &saved).unwrap();
    for input in &journal[at..] {
        resumed.replay(input).unwrap();
    }
    assert_eq!(fingerprint(&resumed), fingerprint(&net));

    let mut replayed = Devnet::new(&config).unwrap();
    for input in &journal {
        replayed.replay(input).unwrap();
    }
    assert_eq!(fingerprint(&replayed), fingerprint(&net));

    // And it keeps going in step: its validators vote with the right keys.
    for _ in 0..40 {
        let ours = net.step();
        let theirs = resumed.step();
        assert_eq!(
            matches!(ours.result, SlotResult::Finalized(_)),
            matches!(theirs.result, SlotResult::Finalized(_)),
            "slot {}",
            ours.slot
        );
    }
    // Block times come from each one's clock, so heads differ; balances,
    // numbers and seats must not.
    let books = |net: &Devnet| {
        let text = fingerprint(net);
        let seats: Vec<_> = net.chain().seats.iter().map(|(a, s)| (a, *s)).collect();
        (
            text.lines().skip(1).collect::<Vec<_>>().join("\n"),
            format!("{seats:?}"),
        )
    };
    assert_eq!(books(&resumed), books(&net), "the same chain 40 slots on");
}

#[test]
fn a_saved_devnet_will_not_resume_on_another_chain() {
    let net = busy();
    let saved = net.save();
    let other = Config {
        validators: 4,
        ..config()
    };
    assert!(matches!(
        Devnet::resume(&other, &saved),
        Err(Error::BadSnapshot(_))
    ));
    assert!(Devnet::resume(&config(), &saved[..saved.len() - 2]).is_err());
}
