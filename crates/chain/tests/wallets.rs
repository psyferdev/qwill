//! What the front end needs from the devnet: wallets you can make and use, a
//! faucet, vote keys you can rotate on demand, and a waiting list with a limit.
//! If one of these fails, `qwill devnet --serve` will show the same problem.

use qwill_chain::{
    Body, Coin, Config, Devnet, Error, Network, SlotResult, TxOutcome, FAUCET_AMOUNT,
    FAUCET_COOLDOWN_SLOTS, FAUCET_NAME, FEE_BASE, MAX_MEMPOOL, MAX_WALLETS,
};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

fn net() -> Devnet {
    Devnet::new(&steady()).expect("devnet starts")
}

fn play(net: &mut Devnet, slots: u64) {
    for _ in 0..slots {
        net.step();
    }
}

#[test]
fn a_wallet_gets_an_address_and_is_listed() {
    let mut net = net();
    let address = net.create_wallet("mina").unwrap();
    // The chain's own faucet wallet is listed too, first.
    assert_eq!(net.wallets().last(), Some(&("mina".to_string(), address)));
    assert!(net.is_system(FAUCET_NAME) && !net.is_system("mina"));
    assert_eq!(net.address_of("mina"), Some(address));
    assert_eq!(net.address_of("alice"), net.accounts().first().map(|a| a.1));
}

#[test]
fn wallet_addresses_are_stable_for_a_name() {
    let (mut a, mut b) = (net(), net());
    assert_eq!(
        a.create_wallet("mina").unwrap(),
        b.create_wallet("mina").unwrap()
    );
}

#[test]
fn names_are_checked() {
    let mut net = net();
    for bad in [
        "",
        "has space",
        "dots.dots",
        "way-too-long-for-a-name",
        "ünï",
    ] {
        assert!(
            matches!(net.create_wallet(bad), Err(Error::BadName(_))),
            "`{bad}` should be refused"
        );
    }
    net.create_wallet("mina").unwrap();
    // Taken by a wallet, ignoring case, and by a validator.
    assert!(net.create_wallet("MINA").is_err());
    assert!(net.create_wallet("alice").is_err());
}

#[test]
fn there_is_a_wallet_limit() {
    let mut net = net();
    for i in 0..MAX_WALLETS {
        net.create_wallet(&format!("w{i}")).unwrap();
    }
    assert!(net.create_wallet("one-too-many").is_err());
}

#[test]
fn the_faucet_pays_from_its_own_stock() {
    let mut net = net();
    let address = net.create_wallet("mina").unwrap();
    // No waiting for rewards: the faucet starts with its own stock.
    net.faucet(address).unwrap();
    play(&mut net, 2);
    assert_eq!(net.chain().ledger.balance(address), FAUCET_AMOUNT);
}

#[test]
fn the_faucet_pays_the_fees_and_a_validator_pays_nothing() {
    let mut net = net();
    let alice = net.address_of("alice").unwrap();
    let faucet = net.address_of(FAUCET_NAME).unwrap();
    let alice_before = net.chain().ledger.balance_of(Coin::Native, alice);
    let faucet_before = net.chain().ledger.balance_of(Coin::Native, faucet);
    let mina = net.create_wallet("mina").unwrap();
    net.faucet(mina).unwrap();
    play(&mut net, 2);
    let ledger = &net.chain().ledger;
    // The faucet is out what it gave plus the fee of its transaction (it is
    // not a validator, so it earns none of the fees back).
    assert_eq!(
        ledger.balance(faucet),
        faucet_before - FAUCET_AMOUNT - FEE_BASE
    );
    // Alice sent nothing, so she only gained (fee shares).
    assert!(ledger.balance_of(Coin::Native, alice) >= alice_before);
}

#[test]
fn an_address_must_wait_between_taps() {
    let mut net = net();
    let mina = net.create_wallet("mina").unwrap();
    net.faucet(mina).unwrap();
    match net.faucet(mina) {
        Err(Error::FaucetCooldown { ready_at }) => {
            assert_eq!(ready_at, FAUCET_COOLDOWN_SLOTS);
            assert_eq!(net.faucet_ready_at(mina), Some(ready_at));
        }
        other => panic!("expected a cooldown, got {other:?}"),
    }
    // Someone else is not held up by mina's wait.
    let jo = net.create_wallet("jo").unwrap();
    net.faucet(jo).unwrap();
    play(&mut net, FAUCET_COOLDOWN_SLOTS);
    assert_eq!(net.faucet_ready_at(mina), None);
    net.faucet(mina).unwrap();
    play(&mut net, 2);
    assert_eq!(net.chain().ledger.balance(mina), 2 * FAUCET_AMOUNT);
}

#[test]
fn the_faucet_wallet_cannot_be_driven_by_hand() {
    let mut net = net();
    let mina = net.create_wallet("mina").unwrap();
    let sent = net.submit_as(
        FAUCET_NAME,
        Body::Transfer {
            coin: Coin::Native,
            to: mina,
            amount: 1,
        },
    );
    assert!(sent.is_err(), "the faucet must not sign for a stranger");
    assert!(net.create_wallet(FAUCET_NAME).is_err(), "the name is taken");
}

#[test]
fn the_mainnet_rehearsal_has_no_faucet() {
    let mut net = Devnet::new(&Config {
        network: Network::Mainnet,
        ..steady()
    })
    .unwrap();
    let mina = net.create_wallet("mina").unwrap();
    assert!(matches!(net.faucet(mina), Err(Error::FaucetOff)));
}

#[test]
fn a_wallet_can_send_what_it_received() {
    let mut net = net();
    let mina = net.create_wallet("mina").unwrap();
    let bob = net.address_of("bob").unwrap();
    net.faucet(mina).unwrap();
    play(&mut net, 2);

    let before = net.chain().ledger.balance(bob);
    net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: bob,
            amount: 40,
        },
    )
    .unwrap();
    // Two in a row: the nonce must count the one still waiting.
    net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: bob,
            amount: 10,
        },
    )
    .unwrap();
    play(&mut net, 2);
    // Two transfers: the amounts and two base fees.
    assert_eq!(
        net.chain().ledger.balance(mina),
        FAUCET_AMOUNT - 50 - 2 * FEE_BASE
    );
    // Bob also earns rewards while the slots play, so he gained at least the 50.
    assert!(net.chain().ledger.balance(bob) >= before + 50);
}

#[test]
fn a_wallet_with_nothing_cannot_send_at_all() {
    // Nothing to pay the fee with: refused up front, before it takes a place in line.
    let mut net = net();
    let mina = net.create_wallet("mina").unwrap();
    let bob = net.address_of("bob").unwrap();
    let sent = net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: bob,
            amount: 1,
        },
    );
    assert!(matches!(sent, Err(Error::CannotPayFee { have: 0, .. })));
    assert_eq!(net.mempool_len(), 0);
    assert_eq!(net.chain().ledger.balance(mina), 0);
}

#[test]
fn an_overdrawn_transfer_fails_and_still_pays_the_base_fee() {
    let mut net = net();
    let mina = net.create_wallet("mina").unwrap();
    let bob = net.address_of("bob").unwrap();
    net.faucet(mina).unwrap();
    play(&mut net, 2);
    net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: bob,
            amount: FAUCET_AMOUNT + 1,
        },
    )
    .unwrap();
    let before = net.chain().ledger.balance_of(Coin::Native, mina);
    let mut failed = false;
    for _ in 0..3 {
        if let SlotResult::Finalized(done) = net.step().result {
            failed |= done.txs.iter().any(|tx| {
                tx.sender == Some(mina)
                    && matches!(tx.outcome, TxOutcome::Failed { .. })
                    && tx.fee == FEE_BASE
            });
        }
    }
    assert!(
        failed,
        "an overdrawn transfer fails and still pays the base fee"
    );
    let after = net.chain().ledger.balance_of(Coin::Native, mina);
    assert_eq!(after, before - FEE_BASE);
}

#[test]
fn unknown_names_are_refused() {
    let mut net = net();
    let bob = net.address_of("bob").unwrap();
    assert!(net
        .submit_as(
            "nobody",
            Body::Transfer {
                coin: Coin::Native,
                to: bob,
                amount: 1
            }
        )
        .is_err());
}

#[test]
fn the_waiting_list_has_a_limit() {
    let mut net = net();
    let bob = net.address_of("bob").unwrap();
    let mut accepted = 0;
    let refused = loop {
        let body = Body::Transfer {
            coin: Coin::Native,
            to: bob,
            amount: 1,
        };
        match net.submit_as("alice", body) {
            Ok(_) => accepted += 1,
            Err(e) => break e,
        }
        assert!(accepted <= MAX_MEMPOOL, "the limit never kicked in");
    };
    assert_eq!(accepted, MAX_MEMPOOL);
    assert!(matches!(refused, Error::MempoolFull(_)));
}

#[test]
fn rotating_on_demand_announces_a_new_key() {
    let mut net = net();
    play(&mut net, 3);
    assert!(!net.rotation_pending("alice"));
    assert!(net.rotate("alice").unwrap());
    assert!(net.rotation_pending("alice"));
    // A second press while one is on its way does nothing.
    assert!(!net.rotate("alice").unwrap());
    play(&mut net, 3);
    // Accepted on chain: alice now holds two keys, the new one still waiting.
    let alice = net.address_of("alice").unwrap();
    let slot = net.chain().next_slot();
    let waiting = net.chain().votekeys.pending(slot);
    assert!(waiting.iter().any(|(who, _)| *who == alice));
}

#[test]
fn rotating_an_unknown_validator_is_an_error() {
    assert!(net().rotate("nobody").is_err());
}

#[test]
fn only_the_last_validator_is_flaky_by_default() {
    let net = Devnet::new(&Config::default()).unwrap();
    assert!(net.is_flaky("dave"));
    assert!(!net.is_flaky("alice"));
    assert!(!net.is_flaky("nobody"));
}

#[test]
fn the_faucet_runs_dry_when_its_stock_is_gone() {
    // Stocked for exactly one tap.
    let mut net = Devnet::new(&Config {
        faucet_taps: 1,
        ..steady()
    })
    .unwrap();
    let mina = net.create_wallet("mina").unwrap();
    let jo = net.create_wallet("jo").unwrap();
    net.faucet(mina).unwrap();
    play(&mut net, 2); // the dry check looks at what has landed
    assert_eq!(net.chain().ledger.balance(mina), FAUCET_AMOUNT);
    assert!(matches!(net.faucet(jo), Err(Error::FaucetDry)));
    assert_eq!(net.chain().ledger.balance(jo), 0);
}
