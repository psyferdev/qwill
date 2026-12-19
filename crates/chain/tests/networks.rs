//! The two networks: what mainnet's genesis must satisfy (exactly 100,000,000
//! QWL, founders' bonds out of their own allocations), how the reward halves,
//! and that a testnet transaction cannot be replayed on mainnet.
//!
//! Dev notes:
//! - The numbers asserted here are the ones in `settings.rs`. If one of these
//!   tests fails because you changed a constant on purpose, update the docs
//!   that quote it too.

use qwill_chain::{
    Allocation, Behavior, Body, Chain, ChainId, Coin, Config, Devnet, Error, Genesis, Network,
    SlotResult, Tx, Validator, Wallet, COIN_UNIT, MAINNET_ALLOCATION, MAINNET_HALVING_SLOTS,
    MAINNET_REWARD_PER_SEAT, MAINNET_SEAT_BOND, MAINNET_SUPPLY, MIN_SEATS, REWARD_PER_SEAT,
    SLOTS_PER_YEAR,
};
use qwill_contracts::Address;

const HEIGHT: u8 = 4;

fn founders(network: Network, count: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|i| {
            Validator::new(
                &format!("f{i}"),
                &[i as u8 + 1; 32],
                HEIGHT,
                Behavior::Steady,
                network,
            )
            .unwrap()
            .1
        })
        .collect()
}

/// A mainnet genesis creating `total`: each founder gets exactly its bond (so
/// it can lock it), and the rest goes to one other address.
fn mainnet(founder_count: usize, total: u128) -> Genesis {
    let mut genesis = Genesis::new(Network::Mainnet);
    genesis.founders = founders(Network::Mainnet, founder_count);
    let bonds = MAINNET_SEAT_BOND * founder_count as u128;
    if total >= bonds {
        for who in genesis.founder_accounts().unwrap() {
            genesis.allocations.push(Allocation {
                label: "founder".into(),
                coin: Coin::Native,
                who,
                amount: MAINNET_SEAT_BOND,
            });
        }
    }
    let rest = if total >= bonds { total - bonds } else { total };
    if rest > 0 {
        genesis.allocations.push(Allocation {
            label: "everything else".into(),
            coin: Coin::Native,
            who: Address([7; 20]),
            amount: rest,
        });
    }
    genesis
}

// ── Mainnet's genesis ───────────────────────────────────────────────────

#[test]
fn mainnet_starts_with_exactly_one_hundred_million() {
    assert_eq!(MAINNET_SUPPLY, 100_000_000 * COIN_UNIT);
    let chain = Chain::from_genesis(&mainnet(4, MAINNET_SUPPLY)).unwrap();
    assert_eq!(chain.ledger.issued(), MAINNET_SUPPLY);
    assert_eq!(chain.network(), Network::Mainnet);
}

#[test]
fn a_mainnet_genesis_with_a_different_total_is_refused() {
    for total in [
        MAINNET_SUPPLY - 1,
        MAINNET_SUPPLY + 1,
        2 * MAINNET_SUPPLY,
        0,
    ] {
        let refused = Chain::from_genesis(&mainnet(4, total));
        assert!(
            matches!(refused, Err(Error::BadGenesis(_))),
            "a total of {total} should be refused"
        );
    }
}

#[test]
fn the_total_counts_every_allocation_not_just_one() {
    let mut genesis = mainnet(4, MAINNET_SUPPLY - 10 * COIN_UNIT);
    // Short by 10 coins until another allocation makes up the difference.
    assert!(Chain::from_genesis(&genesis).is_err());
    genesis.allocations.push(Allocation {
        label: "rest".into(),
        coin: Coin::Native,
        who: Address([8; 20]),
        amount: 10 * COIN_UNIT,
    });
    assert!(Chain::from_genesis(&genesis).is_ok());
}

#[test]
fn mainnet_bonds_come_out_of_the_founders_allocations() {
    let chain = Chain::from_genesis(&mainnet(4, MAINNET_SUPPLY)).unwrap();
    // Nothing extra was created for the bonds...
    assert_eq!(chain.ledger.issued(), MAINNET_SUPPLY);
    // ...they were locked from what each founder was given.
    assert_eq!(chain.seats.bonded(), 4 * MAINNET_SEAT_BOND);
    let genesis = mainnet(4, MAINNET_SUPPLY);
    for founder in genesis.founder_accounts().unwrap() {
        assert_eq!(chain.ledger.balance(founder), 0);
    }
}

#[test]
fn a_mainnet_founder_without_its_bond_is_refused() {
    let mut genesis = mainnet(4, MAINNET_SUPPLY);
    // Move one coin from a founder's allocation to someone else.
    genesis.allocations[0].amount -= 1;
    genesis.allocations.push(Allocation {
        label: "elsewhere".into(),
        coin: Coin::Native,
        who: Address([9; 20]),
        amount: 1,
    });
    let refused = Chain::from_genesis(&genesis);
    assert!(
        matches!(&refused, Err(Error::BadGenesis(why)) if why.contains("bond")),
        "{:?}",
        refused.err()
    );
}

#[test]
fn testnet_founders_get_their_bond_made_for_them() {
    let chain = Chain::new(&founders(Network::Testnet, 4)).unwrap();
    assert_eq!(
        chain.ledger.issued(),
        4 * Network::Testnet.params().seat_bond
    );
    assert_eq!(chain.seats.bonded(), chain.ledger.issued());
}

#[test]
fn mainnet_needs_enough_founders_to_survive_one_silent_one() {
    let too_few = Chain::from_genesis(&mainnet(MIN_SEATS - 1, MAINNET_SUPPLY));
    assert!(matches!(too_few, Err(Error::BadGenesis(_))));
    assert!(Chain::from_genesis(&mainnet(MIN_SEATS, MAINNET_SUPPLY)).is_ok());
}

#[test]
fn an_allocation_of_zero_is_refused_on_either_network() {
    let mut genesis = Genesis::new(Network::Testnet);
    genesis.founders = founders(Network::Testnet, 4);
    genesis.allocations.push(Allocation {
        label: "nothing".into(),
        coin: Coin::Native,
        who: Address([1; 20]),
        amount: 0,
    });
    assert!(matches!(
        Chain::from_genesis(&genesis),
        Err(Error::BadGenesis(_))
    ));
}

#[test]
fn the_genesis_id_is_the_first_blocks_parent_and_changes_with_any_edit() {
    let genesis = mainnet(4, MAINNET_SUPPLY);
    let chain = Chain::from_genesis(&genesis).unwrap();
    assert_eq!(chain.head(), genesis.id());

    let mut other = genesis.clone();
    let last = other.allocations.len() - 1;
    other.allocations[last].amount -= 1;
    other.allocations.push(Allocation {
        label: "x".into(),
        coin: Coin::Native,
        who: Address([1; 20]),
        amount: 1,
    });
    assert_ne!(other.id(), genesis.id());
    // The same data on the other network is a different chain.
    let mut testnet = genesis.clone();
    testnet.network = Network::Testnet;
    assert_ne!(testnet.id(), genesis.id());
}

// ── The numbers ─────────────────────────────────────────────────────────

#[test]
fn the_split_is_forty_five_twenty_five_fifteen_fifteen() {
    assert_eq!(
        MAINNET_ALLOCATION,
        [
            ("community", 45),
            ("treasury", 25),
            ("founders", 15),
            ("ecosystem", 15)
        ]
    );
    assert_eq!(MAINNET_ALLOCATION.iter().map(|a| a.1).sum::<u128>(), 100);
}

#[test]
fn a_year_is_seven_point_eight_eight_four_million_slots() {
    assert_eq!(SLOTS_PER_YEAR, 7_884_000);
    assert_eq!(MAINNET_HALVING_SLOTS, 15_768_000);
}

#[test]
fn the_mainnet_bond_is_a_years_pay_at_the_first_year_rate() {
    assert_eq!(MAINNET_REWARD_PER_SEAT, 6_000); // 0.006 QWL
    assert_eq!(MAINNET_SEAT_BOND, 6_000 * SLOTS_PER_YEAR as u128);
    assert_eq!(MAINNET_SEAT_BOND, 47_304 * COIN_UNIT);
}

#[test]
fn year_one_creates_under_five_percent_with_a_full_validator_set() {
    let p = Network::Mainnet.params();
    let year_one = p.reward_pool(0, 100) * SLOTS_PER_YEAR as u128;
    assert_eq!(year_one, 4_730_400 * COIN_UNIT);
    assert!(year_one * 100 < 5 * MAINNET_SUPPLY);
}

#[test]
fn the_reward_halves_every_two_years() {
    let p = Network::Mainnet.params();
    let at_year = |years: u64| p.reward_per_seat_at(years * SLOTS_PER_YEAR);
    assert_eq!(p.reward_per_seat_at(0), 6_000);
    assert_eq!(at_year(1), 6_000);
    assert_eq!(p.reward_per_seat_at(2 * SLOTS_PER_YEAR - 1), 6_000);
    assert_eq!(at_year(2), 3_000);
    assert_eq!(at_year(4), 1_500);
    assert_eq!(at_year(6), 750);
    assert_eq!(at_year(1_000), 0, "never comes back, never overflows");
    assert_eq!(p.reward_per_seat_at(u64::MAX), 0);
}

#[test]
fn a_seats_pay_does_not_depend_on_how_crowded_the_validator_set_is() {
    let p = Network::Mainnet.params();
    assert_eq!(p.reward_pool(0, 4), 4 * 6_000);
    assert_eq!(p.reward_pool(0, 100), 100 * 6_000);
}

#[test]
fn the_testnet_never_halves() {
    let p = Network::Testnet.params();
    assert_eq!(p.reward_per_seat_at(0), p.reward_per_seat_at(u64::MAX));
    assert_eq!(p.reward_pool(5, 4), 4 * REWARD_PER_SEAT);
    assert_eq!(REWARD_PER_SEAT, COIN_UNIT);
}

// ── The mainnet rehearsal ───────────────────────────────────────────────

fn rehearsal() -> Config {
    Config {
        network: Network::Mainnet,
        flaky: false,
        ..Config::default()
    }
}

#[test]
fn the_rehearsal_starts_with_exactly_one_hundred_million_split_as_stated() {
    let net = Devnet::new(&rehearsal()).unwrap();
    let chain = net.chain();
    assert_eq!(chain.ledger.issued(), MAINNET_SUPPLY);

    let held = |name: &str| chain.ledger.balance(net.address_of(name).unwrap());
    assert_eq!(held("community"), 45_000_000 * COIN_UNIT);
    assert_eq!(held("treasury"), 25_000_000 * COIN_UNIT);
    assert_eq!(held("ecosystem"), 15_000_000 * COIN_UNIT);
    // The founders' 15% is shared by the four founding validators, and each
    // one's bond was locked out of its share.
    let founders: u128 = net.accounts().iter().map(|a| held(&a.0)).sum();
    assert_eq!(founders + chain.seats.bonded(), 15_000_000 * COIN_UNIT);
}

#[test]
fn the_rehearsal_pays_the_mainnet_reward_and_creates_only_that() {
    let mut net = Devnet::new(&rehearsal()).unwrap();
    let mut created = 0;
    for _ in 0..30 {
        let report = net.step();
        if let SlotResult::Finalized(done) = &report.result {
            let paid: u128 = done.rewards.iter().map(|r| r.amount).sum();
            if done.paid_slot.is_none() {
                continue;
            }
            assert_eq!(
                paid,
                MAINNET_REWARD_PER_SEAT * report.validators as u128,
                "slot {}",
                report.slot
            );
            created += paid;
        }
        assert_eq!(net.chain().ledger.issued(), MAINNET_SUPPLY + created);
    }
    assert!(created > 0);
}

#[test]
fn the_rehearsals_allocation_wallets_cannot_be_driven_by_hand() {
    let mut net = Devnet::new(&rehearsal()).unwrap();
    let to = net.address_of("bob").unwrap();
    for name in ["community", "treasury", "ecosystem"] {
        assert!(net.is_system(name));
        let sent = net.submit_as(
            name,
            Body::Transfer {
                coin: Coin::Native,
                to,
                amount: 1,
            },
        );
        assert!(sent.is_err(), "{name} must not sign for a stranger");
    }
}

#[test]
fn a_new_wallet_cannot_afford_a_mainnet_seat_in_the_rehearsal() {
    // There is no faucet on mainnet: a seat's bond has to be bought or earned.
    let mut net = Devnet::new(&rehearsal()).unwrap();
    net.create_wallet("mina").unwrap();
    assert!(matches!(
        net.join("mina"),
        Err(Error::InsufficientFunds { need, .. }) if need == MAINNET_SEAT_BOND
    ));
}

// ── Keeping the networks apart ──────────────────────────────────────────

#[test]
fn a_testnet_transaction_is_refused_by_a_mainnet_chain() {
    let chain = Chain::from_genesis(&mainnet(4, MAINNET_SUPPLY)).unwrap();
    let mut wallet = Wallet::new("w", &[3; 32]).unwrap();
    let body = Body::Transfer {
        coin: Coin::Native,
        to: Address([1; 20]),
        amount: 1,
    };
    let for_testnet = wallet
        .sign_tx(
            ChainId::new(Network::Testnet, chain.chain_id().genesis),
            0,
            body.clone(),
        )
        .unwrap();
    let for_mainnet = wallet.sign_tx(chain.chain_id(), 0, body).unwrap();
    // It holds nothing, so even a right signature is refused for the fee: the
    // difference is WHICH reason. A wrong-network signature never gets that far.
    let wrong = chain.admit(0, &Tx::Signed(for_testnet), &mut Default::default());
    let right = chain.admit(0, &Tx::Signed(for_mainnet), &mut Default::default());
    assert!(matches!(wrong, Err(Error::Crypto(_))), "{wrong:?}");
    assert!(
        matches!(right, Err(Error::CannotPayFee { .. })),
        "{right:?}"
    );
}

// ── The genesis file ────────────────────────────────────────────────────

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_genesis_file_reads_back_to_the_same_genesis() {
    let originals = founders(Network::Mainnet, 4);
    let mut text = String::from("# a comment\nnetwork mainnet\n\n");
    for f in &originals {
        text += &format!("founder {}\n", hex(f));
    }
    let bond = MAINNET_SEAT_BOND / COIN_UNIT;
    let founder_accounts = Genesis {
        network: Network::Mainnet,
        founders: originals.clone(),
        allocations: Vec::new(),
    }
    .founder_accounts()
    .unwrap();
    for who in &founder_accounts {
        text += &format!("alloc {who} {bond} founder bond\n");
    }
    let rest_of_founders = 15_000_000 - 4 * bond;
    text += &format!(
        "alloc {} 45000000 community # trailing comment\n",
        Address([1; 20])
    );
    text += &format!("alloc {} 25000000 treasury\n", Address([2; 20]));
    text += &format!(
        "alloc {} {rest_of_founders} founders (vesting not built)\n",
        Address([3; 20])
    );
    text += &format!("alloc {} 15000000 ecosystem\n", Address([4; 20]));

    let genesis = Genesis::parse(&text).unwrap();
    assert_eq!(genesis.network, Network::Mainnet);
    assert_eq!(genesis.founders, originals);
    assert_eq!(genesis.allocated(Coin::Native), MAINNET_SUPPLY);
    assert_eq!(genesis.allocations[6].label, "founders (vesting not built)");
    assert!(Chain::from_genesis(&genesis).is_ok());
}

#[test]
fn a_bad_genesis_file_says_which_line() {
    let cases = [
        ("", "no `network`"),
        ("network mainnet\nnetwork mainnet\n", "line 2"),
        ("network othernet\n", "line 1"),
        ("network testnet\nfounder zz\n", "line 2"),
        ("network testnet\nalloc 0x01 5 x\n", "line 2"),
        (
            "network testnet\nalloc 0x0101010101010101010101010101010101010101 five x\n",
            "line 2",
        ),
        (
            "network testnet\nalloc 0x0101010101010101010101010101010101010101 5\n",
            "label",
        ),
        ("network testnet\nmint 0x01 5 x\n", "unknown line type"),
        // Six decimals and no more.
        (
            "network testnet\nalloc 0x0101010101010101010101010101010101010101 0.1234567 x\n",
            "line 2",
        ),
    ];
    for (text, expect) in cases {
        let error = Genesis::parse(text).unwrap_err().to_string();
        assert!(error.contains(expect), "`{text}` gave `{error}`");
    }
}

#[test]
fn amounts_may_have_six_decimals() {
    let text = "network testnet\nalloc 0x0101010101010101010101010101010101010101 1.000001 tiny\n";
    let genesis = Genesis::parse(text).unwrap();
    assert_eq!(genesis.allocations[0].amount, COIN_UNIT + 1);
}
