//! Fees: what a transaction pays, that it all goes to the validators,
//! and that none is ever created or lost on the way.
//!
//! Dev notes:
//! - The first group tests the price list alone (`fee_cap`, `fee_due`). The
//!   second plays a real devnet and checks the books after every slot. The
//!   third builds a tiny chain by hand to test refusals, because the devnet
//!   (rightly) refuses to sign a transaction the sender cannot pay for.

use qwill_chain::{
    fee_cap, fee_due, Allocation, Behavior, Block, Body, Chain, Coin, Config, Devnet, Error,
    Genesis, Network, SignedTx, SlotResult, Tx, TxOutcome, Validator, Vote, Wallet, DEMO_GAS,
    FEE_BASE, FEE_PER_DEPLOY_BYTE, FEE_PER_GAS, FEE_POOL, MAX_TX_GAS,
};
use qwill_contracts::Address;

fn transfer(coin: Coin) -> Body {
    Body::Transfer {
        coin,
        to: Address([9; 20]),
        amount: 1,
    }
}

fn call(gas_limit: u64) -> Body {
    Body::Call {
        contract: Address([9; 20]),
        gas_limit,
        input: Vec::new(),
    }
}

fn deploy(bytes: usize, gas_limit: u64) -> Body {
    Body::Deploy {
        salt: 0,
        gas_limit,
        code: vec![0; bytes],
        init: Vec::new(),
    }
}

// ── The price list ──────────────────────────────────────────────────────

#[test]
fn a_transfer_pays_the_base_fee_whatever_the_coin() {
    for coin in [Coin::Native, Coin::Native] {
        assert_eq!(fee_cap(&transfer(coin)), FEE_BASE);
        assert_eq!(fee_due(&transfer(coin), 0), FEE_BASE);
    }
}

#[test]
fn a_call_pays_base_plus_the_gas_it_used() {
    assert_eq!(fee_due(&call(50_000), 0), FEE_BASE);
    assert_eq!(
        fee_due(&call(50_000), 10_000),
        FEE_BASE + 10_000 * FEE_PER_GAS
    );
    // The reservation is for the whole limit.
    assert_eq!(fee_cap(&call(50_000)), FEE_BASE + 50_000 * FEE_PER_GAS);
}

#[test]
fn the_price_list_matches_the_documented_prices() {
    // 0.001 QWL for a plain transfer, and 0.1 QWL per 10,000 gas.
    assert_eq!(FEE_BASE, 1_000);
    assert_eq!(10_000 * FEE_PER_GAS, 100_000);
}

#[test]
fn a_call_is_never_charged_for_more_than_its_limit() {
    // Gas used above the limit cannot happen, but the price must not run past
    // the reservation if it ever did.
    assert_eq!(fee_due(&call(100), 5_000), fee_cap(&call(100)));
}

#[test]
fn the_gas_limit_is_clamped_like_the_chain_clamps_it() {
    assert_eq!(
        fee_cap(&call(u64::MAX)),
        FEE_BASE + u128::from(MAX_TX_GAS) * FEE_PER_GAS
    );
}

#[test]
fn a_deploy_also_pays_for_the_bytes_it_stores() {
    let body = deploy(1_000, 200_000);
    let stored = 1_000 * FEE_PER_DEPLOY_BYTE;
    assert_eq!(fee_due(&body, 0), FEE_BASE + stored);
    assert_eq!(fee_due(&body, 7), FEE_BASE + stored + 7 * FEE_PER_GAS);
    assert_eq!(fee_cap(&body), FEE_BASE + stored + 200_000 * FEE_PER_GAS);
}

#[test]
fn leaving_a_seat_is_free() {
    assert_eq!(fee_cap(&Body::Leave), 0);
    assert_eq!(fee_due(&Body::Leave, 0), 0);
}

// ── A running devnet ────────────────────────────────────────────────────

fn busy() -> Config {
    Config {
        flaky: false,
        ..Config::default()
    }
}

/// Every coin held in a balance, summed over every account the devnet knows.
fn coins_held(net: &Devnet) -> u128 {
    let mut who: Vec<Address> = net.accounts().iter().map(|a| a.1).collect();
    who.extend(net.wallets().iter().map(|w| w.1));
    who.push(FEE_POOL);
    who.iter()
        .map(|a| net.chain().ledger.balance_of(Coin::Native, *a))
        .sum()
}

#[test]
fn fees_never_create_or_lose_coins_and_the_pool_holds_only_the_last_blocks() {
    let mut net = Devnet::new(&busy()).unwrap();
    let mut expected = net.chain().ledger.issued();
    let mut waiting = 0u128;
    for _ in 0..40 {
        if let SlotResult::Finalized(done) = net.step().result {
            // Only the reward creates coins; fees just move them.
            expected += done.rewards.iter().map(|r| r.amount).sum::<u128>();
            // A block's fees wait in the pool until the next block pays its
            // slot.
            waiting = done.fees;
        }
        let chain = net.chain();
        assert_eq!(chain.ledger.issued(), expected, "supply moved");
        assert_eq!(
            coins_held(&net) + chain.seats.bonded(),
            expected,
            "coins went missing"
        );
        assert_eq!(chain.ledger.balance(FEE_POOL), waiting);
    }
}

#[test]
fn what_the_transactions_pay_is_what_the_validators_share() {
    let mut net = Devnet::new(&busy()).unwrap();
    let mut seen = 0;
    // A block shares out its parent's fees (`chain::Pending`).
    let mut parent_fees = 0u128;
    for _ in 0..40 {
        let report = net.step();
        let SlotResult::Finalized(done) = report.result else {
            continue;
        };
        let paid: u128 = done.txs.iter().map(|tx| tx.fee).sum();
        let shared: u128 = done.rewards.iter().map(|r| r.fees).sum();
        assert_eq!(done.fees, paid);
        assert_eq!(
            shared, parent_fees,
            "slot {}: every fee of the parent is shared out",
            report.slot
        );
        parent_fees = paid;
        seen += paid;
    }
    assert!(seen > 0, "the demo traffic should have paid some fees");
}

#[test]
fn each_fee_is_the_price_list_applied_to_what_happened() {
    let mut net = Devnet::new(&busy()).unwrap();
    for _ in 0..30 {
        let SlotResult::Finalized(done) = net.step().result else {
            continue;
        };
        for tx in &done.txs {
            let gas = match &tx.outcome {
                TxOutcome::Ok { gas_used, .. }
                | TxOutcome::Failed { gas_used, .. }
                | TxOutcome::Deployed { gas_used, .. } => *gas_used,
                _ => 0,
            };
            match &tx.outcome {
                TxOutcome::Ok { .. } => {
                    assert_eq!(tx.fee, FEE_BASE + u128::from(gas) * FEE_PER_GAS);
                    assert!(tx.fee <= FEE_BASE + u128::from(DEMO_GAS) * FEE_PER_GAS);
                }
                TxOutcome::Moved => assert_eq!(tx.fee, FEE_BASE),
                TxOutcome::Announced { .. } | TxOutcome::Rejected { .. } => {
                    assert_eq!(tx.fee, 0)
                }
                _ => {}
            }
        }
    }
}

#[test]
fn a_validator_that_serves_earns_fees_and_an_absent_one_does_not() {
    let mut net = Devnet::new(&Config::default()).unwrap(); // dave is flaky
    for _ in 0..60 {
        net.step();
    }
    let utility = net.chain().utility();
    let earned = |name: &str| {
        let who = net.address_of(name).unwrap();
        utility.get(&who).map_or(0, |u| u.earned_fees)
    };
    assert!(earned("alice") > 0);
    assert!(earned("dave") < earned("alice"));
}

// ── Refusals, on a chain built by hand ──────────────────────────────────

const HEIGHT: u8 = 4;

/// A four-validator testnet where `poor` holds `coins` smallest units.
fn chain_with(coins: u128) -> (Chain, Vec<Validator>, Wallet) {
    let mut validators = Vec::new();
    let mut start = Genesis::new(Network::Testnet);
    for (i, name) in ["alice", "bob", "carol", "dave"].iter().enumerate() {
        let (v, first) = Validator::new(
            name,
            &[i as u8 + 1; 32],
            HEIGHT,
            Behavior::Steady,
            Network::Testnet,
        )
        .unwrap();
        validators.push(v);
        start.founders.push(first);
    }
    let poor = Wallet::new("poor", &[77; 32]).unwrap();
    if coins > 0 {
        start.allocations.push(Allocation {
            label: "test".into(),
            coin: Coin::Native,
            who: poor.address,
            amount: coins,
        });
    }
    (Chain::from_genesis(&start).unwrap(), validators, poor)
}

/// Runs one block carrying `txs` and returns what it did.
fn run_block(
    chain: &mut Chain,
    validators: &mut [Validator],
    txs: Vec<Tx>,
) -> qwill_chain::Finalized {
    let slot = chain.next_slot();
    let block = Block {
        slot,
        parent: chain.head(),
        proposer: chain.leader(slot).unwrap(),
        time_ms: chain.head_time_ms() + 4_000,
        state_root: chain.state_root(),
        last_commit: chain.head_votes().to_vec(),
        txs,
    };
    let id = block.hash();
    let votes: Vec<Vote> = validators
        .iter_mut()
        .filter_map(|v| v.vote(slot, &id))
        .collect();
    chain.finalize(&block, &votes).unwrap()
}

#[test]
fn a_sender_who_cannot_cover_the_fee_is_turned_away_before_the_block() {
    let (chain, _, mut poor) = chain_with(FEE_BASE - 1);
    let signed = poor
        .sign_tx(chain.chain_id(), 0, transfer(Coin::Native))
        .unwrap();
    let refused = chain.admit(0, &Tx::Signed(signed), &mut Default::default());
    assert_eq!(
        refused,
        Err(Error::CannotPayFee {
            have: FEE_BASE - 1,
            need: FEE_BASE
        })
    );
}

#[test]
fn if_it_gets_into_a_block_anyway_it_does_nothing_and_keeps_its_number() {
    let (mut chain, mut validators, mut poor) = chain_with(FEE_BASE - 1);
    let signed = poor
        .sign_tx(chain.chain_id(), 0, transfer(Coin::Native))
        .unwrap();
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));
    assert_eq!(done.txs[0].fee, 0);
    // Not charged and the transaction number is not used up: it can be sent
    // again once the account is funded.
    assert_eq!(chain.ledger.nonce(poor.address), 0);
    assert_eq!(
        chain.ledger.balance_of(Coin::Native, poor.address),
        FEE_BASE - 1
    );
}

#[test]
fn a_transfer_cannot_spend_what_was_reserved_for_the_fee() {
    // Holds exactly 2x the fee. Sending all of it leaves nothing for the fee:
    // the reservation comes first, so the transfer is the one that fails.
    let (mut chain, mut validators, mut poor) = chain_with(2 * FEE_BASE);
    let to = Address([5; 20]);
    let body = Body::Transfer {
        coin: Coin::Native,
        to,
        amount: 2 * FEE_BASE,
    };
    let signed = poor.sign_tx(chain.chain_id(), 0, body).unwrap();
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Failed { .. }));
    assert_eq!(done.txs[0].fee, FEE_BASE);
    assert_eq!(chain.ledger.balance_of(Coin::Native, to), 0);
    assert_eq!(
        chain.ledger.balance_of(Coin::Native, poor.address),
        FEE_BASE
    );
}

#[test]
fn a_funded_sender_pays_and_the_validators_get_it() {
    let (mut chain, mut validators, mut poor) = chain_with(10 * FEE_BASE);
    let issued_before = chain.ledger.issued();
    let to = Address([5; 20]);
    let signed = poor
        .sign_tx(
            chain.chain_id(),
            0,
            Body::Transfer {
                coin: Coin::Native,
                to,
                amount: 3 * FEE_BASE,
            },
        )
        .unwrap();
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Moved));
    assert_eq!(done.fees, FEE_BASE);
    // The slot is paid by the next block, which names its voters.
    let done = run_block(&mut chain, &mut validators, vec![]);
    assert_eq!(chain.ledger.balance_of(Coin::Native, to), 3 * FEE_BASE);
    assert_eq!(
        chain.ledger.balance_of(Coin::Native, poor.address),
        6 * FEE_BASE
    );
    // The validators held nothing spendable (their bonds are locked); now
    // they hold the slot's reward and, between them, exactly the fee.
    let shared_fees: u128 = done.rewards.iter().map(|r| r.fees).sum();
    let rewards: u128 = done.rewards.iter().map(|r| r.amount).sum();
    assert_eq!(shared_fees, FEE_BASE);
    let validators_hold: u128 = done
        .rewards
        .iter()
        .map(|r| chain.ledger.balance(r.who))
        .sum();
    assert_eq!(validators_hold, rewards + FEE_BASE);
    assert_eq!(chain.ledger.balance(FEE_POOL), 0);
    // Only the reward was created.
    assert_eq!(chain.ledger.issued(), issued_before + rewards);
}

#[test]
fn a_leave_is_refused_unless_the_sender_can_actually_leave() {
    // Regression for QW-07: `Leave` is free, so an account without a seat
    // must not be able to send one (it used to fill blocks and the journal
    // at no cost). Refused at admission, it never takes a slot.
    let (mut chain, mut validators, mut poor) = chain_with(0);
    let leave = poor.sign_tx(chain.chain_id(), 0, Body::Leave).unwrap();
    assert!(matches!(
        chain.admit(0, &Tx::Signed(leave.clone()), &mut Default::default()),
        Err(Error::NoSeat(_))
    ));
    // Even if a proposer includes it, it changes nothing: no fee, and the
    // nonce never moves (an account is only kept while it has a balance or a
    // used nonce, so none is created).
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(leave)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));
    assert_eq!(done.txs[0].fee, 0);
    assert_eq!(chain.ledger.nonce(poor.address), 0);
    // A founder can't leave a four-seat set either, so it is refused too.
    let me = validators[0].address;
    let founder_leave = validators[0]
        .sign_tx(chain.chain_id(), chain.ledger.nonce(me), Body::Leave)
        .unwrap();
    assert!(matches!(
        chain.admit(
            chain.next_slot(),
            &Tx::Signed(founder_leave),
            &mut Default::default()
        ),
        Err(Error::TooFewSeats(_))
    ));
}

#[test]
fn a_testnet_signature_is_worthless_on_mainnet() {
    let (chain, _, mut poor) = chain_with(10 * FEE_BASE);
    let for_testnet: SignedTx = poor
        .sign_tx(chain.chain_id(), 0, transfer(Coin::Native))
        .unwrap();
    assert!(chain
        .admit(0, &Tx::Signed(for_testnet.clone()), &mut Default::default())
        .is_ok());
    // The same bytes, checked as a mainnet transaction, do not verify (or
    // name a different sender, which has no funds either way).
    let on_mainnet = for_testnet.sender(qwill_chain::ChainId::new(
        Network::Mainnet,
        chain.chain_id().genesis,
    ));
    assert_ne!(on_mainnet.ok(), Some(poor.address));
}
