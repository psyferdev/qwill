//! End-to-end: a whole devnet playing slots. These tests exercise nearly
//! everything at once (signatures, vote keys, rotation, contracts, rewards), so
//! when one fails, run `qwill devnet` and read the log.

use qwill_chain::{
    Coin, Config, Devnet, SlotResult, TxKind, TxOutcome, FAUCET_AMOUNT, FAUCET_FEE_ALLOWANCE,
    FAUCET_TAPS, REWARD_PER_SEAT, SEAT_BOND, TESTNET_VALIDATOR_COINS,
};

/// Everything a testnet devnet creates at genesis: each founder's bond, each
/// validator's starting coins, and the faucet's stock.
fn genesis_supply(config: &Config) -> u128 {
    let validators = config.validators as u128;
    validators * (SEAT_BOND + TESTNET_VALIDATOR_COINS)
        + u128::from(config.faucet_taps) * (FAUCET_AMOUNT + FAUCET_FEE_ALLOWANCE)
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

fn run(config: &Config, slots: u64) -> (Devnet, Vec<qwill_chain::SlotReport>) {
    let mut net = Devnet::new(config).expect("devnet starts");
    let reports = (0..slots).map(|_| net.step()).collect();
    (net, reports)
}

fn steady() -> Config {
    Config {
        flaky: false,
        ..Config::default()
    }
}

#[test]
fn a_steady_network_finalizes_every_slot() {
    let (_, reports) = run(&steady(), 20);
    for report in &reports {
        assert!(
            matches!(report.result, SlotResult::Finalized(_)),
            "slot {} was not final: {:?}",
            report.slot,
            report.result
        );
    }
}

#[test]
fn every_slot_pays_exactly_the_reward_pool() {
    let config = Config::default();
    let (net, reports) = run(&config, 30);
    let mut created = 0u128;
    for report in &reports {
        if let SlotResult::Finalized(done) = &report.result {
            // A block pays its parent's slot (the first pays nothing): the
            // testnet's per-seat reward for each seat in the set.
            let paid: u128 = done.rewards.iter().map(|r| r.amount).sum();
            if done.paid_slot.is_none() {
                assert_eq!(paid, 0);
                continue;
            }
            let pool = REWARD_PER_SEAT * report.validators as u128;
            assert_eq!(paid, pool, "slot {}", report.slot);
            created += pool;
        }
    }
    // On top of the rewards: what genesis created (bonds, starting coins,
    // the faucet's stock). Fees only move coins, so they change nothing here.
    assert_eq!(
        net.chain().ledger.issued(),
        created + genesis_supply(&config)
    );
    assert_eq!(config.faucet_taps, FAUCET_TAPS);
    assert_conserved(&net);
}

#[test]
fn a_flaky_validator_earns_less_than_a_steady_one() {
    let (net, _) = run(&Config::default(), 60);
    let utility = net.chain().utility();
    let accounts = net.accounts();
    let earned = |name: &str| {
        let (_, address) = accounts.iter().find(|(n, _)| n == name).unwrap();
        utility.get(address).map_or(0, |u| u.earned)
    };
    let flaky = earned("dave");
    for steady in ["alice", "bob", "carol"] {
        assert!(
            flaky < earned(steady),
            "dave earned {flaky}, {steady} earned {}",
            earned(steady)
        );
    }
    let (_, dave) = accounts.iter().find(|(n, _)| n == "dave").unwrap();
    assert!(
        utility[dave].missed_votes > 0,
        "dave should have missed votes"
    );
}

#[test]
fn a_silent_leader_means_a_skipped_slot_and_no_reward() {
    let (_, reports) = run(&Config::default(), 30);
    let skipped: Vec<_> = reports
        .iter()
        .filter(|r| matches!(r.result, SlotResult::Skipped { .. }))
        .collect();
    assert!(!skipped.is_empty(), "the flaky leader should skip a slot");
}

#[test]
fn vote_keys_rotate_before_they_run_out() {
    // Keys of 2^5 = 32 slots. 100 slots needs at least three keys in a row;
    // if rotation failed, votes would stop and slots would be skipped.
    let (net, reports) = run(&steady(), 100);
    assert!(reports
        .iter()
        .all(|r| matches!(r.result, SlotResult::Finalized(_))));
    let (first_slot, _) = net.key_span("alice").unwrap();
    assert!(first_slot > 0, "alice should be on a later key by now");
    assert!(
        reports.iter().any(|r| !r.activated.is_empty()),
        "some slot should have reported a key going live"
    );
}

#[test]
fn announcements_are_accepted_on_chain() {
    let (_, reports) = run(&steady(), 40);
    let announced = reports
        .iter()
        .filter_map(|r| match &r.result {
            SlotResult::Finalized(done) => Some(done),
            _ => None,
        })
        .flat_map(|done| &done.txs)
        .filter(|tx| tx.kind == TxKind::Announce)
        .filter(|tx| matches!(tx.outcome, TxOutcome::Announced { .. }))
        .count();
    assert!(
        announced >= 4,
        "every validator should rotate once; saw {announced}"
    );
}

#[test]
fn the_demo_traffic_moves_coins() {
    let (net, reports) = run(&steady(), 20);
    let ok = reports
        .iter()
        .filter_map(|r| match &r.result {
            SlotResult::Finalized(done) => Some(done),
            _ => None,
        })
        .flat_map(|done| &done.txs)
        .filter(|tx| {
            matches!(
                tx.kind,
                TxKind::Transfer {
                    coin: Coin::Native,
                    ..
                }
            ) && matches!(tx.outcome, TxOutcome::Moved)
        })
        .count();
    assert!(ok > 5, "demo transfers should succeed; saw {ok}");
    // A fresh devnet has only the chain's built-in contracts (Spaces, Streams,
    // Media, Sources, Tokens and Collections); everything else arrives in Deploy
    // transactions or is made by a contract.
    let contracts: Vec<_> = net
        .chain()
        .contracts
        .list()
        .into_iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(contracts.len(), 6);
    assert!(contracts.contains(&qwill_chain::collections_address()));
    assert!(contracts.contains(&qwill_chain::sources_address()));
    assert!(contracts.contains(&qwill_chain::tokens_address()));
    assert!(contracts.contains(&qwill_chain::spaces_address()));
    assert!(contracts.contains(&qwill_chain::streams_address()));
    assert!(contracts.contains(&qwill_chain::media_address()));
}

#[test]
fn a_chain_without_traffic_still_runs_and_pays() {
    let config = Config {
        traffic: false,
        flaky: false,
        ..Config::default()
    };
    let (net, reports) = run(&config, 10);
    assert!(reports
        .iter()
        .all(|r| matches!(r.result, SlotResult::Finalized(_))));
    let pool = REWARD_PER_SEAT * config.validators as u128;
    // Ten final slots, nine paid: the last waits for the next block.
    assert_eq!(
        net.chain().ledger.issued(),
        9 * pool + genesis_supply(&config)
    );
    assert_conserved(&net);
}

#[test]
fn bad_validator_counts_are_refused() {
    for validators in [0, 11] {
        let config = Config {
            validators,
            ..Config::default()
        };
        assert!(Devnet::new(&config).is_err(), "{validators} validators");
    }
}

#[test]
fn bad_key_heights_are_refused() {
    for key_height in [0, 4, 11] {
        let config = Config {
            key_height,
            ..Config::default()
        };
        assert!(Devnet::new(&config).is_err(), "height {key_height}");
    }
}
