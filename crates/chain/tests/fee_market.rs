//! The fee market (`fees.rs`): a base fee that follows demand, burned above
//! the floor, and tips paid to the block's proposer.
//!
//! Dev notes:
//! - Blocks are built by hand, like the refusal tests in `fees.rs`, so each
//!   test controls exactly how full a block is.
//! - A block is "full" at 64 transactions (`MAX_TXS_PER_BLOCK`), which moves
//!   the base fee up by an eighth (at least 1).

use qwill_chain::{
    fullness_ppm, next_base_fee, Allocation, Behavior, Block, Body, Chain, Coin, Error, FeeCaps,
    Genesis, Network, Tx, TxOutcome, Validator, Vote, Wallet, BASE_FEE_CEILING, BASE_FEE_FLOOR,
    BLOCK_GAS_LIMIT, FEE_BASE, FEE_PER_GAS, MAX_TXS_PER_BLOCK,
};
use qwill_contracts::Address;

/// Vote keys for 64 slots: enough for every test here.
const HEIGHT: u8 = 6;
const FUNDS: u128 = 1_000_000_000_000;
/// The units of a plain transfer: its base fee, counted in gas.
const TRANSFER_UNITS: u128 = FEE_BASE / FEE_PER_GAS;

fn transfer(amount: u128) -> Body {
    Body::Transfer {
        coin: Coin::Native,
        to: Address([9; 20]),
        amount,
    }
}

/// A four-validator testnet with one funded wallet.
fn chain() -> (Chain, Vec<Validator>, Wallet) {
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
    let rich = Wallet::new("rich", &[42; 32]).unwrap();
    start.allocations.push(Allocation {
        label: "test".into(),
        coin: Coin::Native,
        who: rich.address,
        amount: FUNDS,
    });
    (Chain::from_genesis(&start).unwrap(), validators, rich)
}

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

/// A block of `MAX_TXS_PER_BLOCK` transfers, priced to get in whatever the
/// base fee does on the way.
fn full_block(chain: &mut Chain, validators: &mut [Validator], wallet: &mut Wallet) {
    let first = chain.ledger.nonce(wallet.address);
    let caps = FeeCaps {
        max_fee_per_gas: BASE_FEE_CEILING,
        tip_per_gas: 0,
    };
    let txs = (0..MAX_TXS_PER_BLOCK as u64)
        .map(|i| {
            Tx::Signed(
                wallet
                    .sign_tx_with(chain.chain_id(), first + i, Some(caps), transfer(1))
                    .unwrap(),
            )
        })
        .collect();
    let done = run_block(chain, validators, txs);
    assert!(done
        .txs
        .iter()
        .all(|tx| matches!(tx.outcome, TxOutcome::Moved)));
}

// ── The rule ────────────────────────────────────────────────────────────

#[test]
fn the_base_fee_moves_an_eighth_toward_half_full() {
    assert_eq!(next_base_fee(8_000, 1_000_000), 9_000);
    assert_eq!(next_base_fee(8_000, 0), 7_000);
    assert_eq!(next_base_fee(8_000, 500_000), 8_000);
    // Never below the floor, never above the ceiling, and it can always rise.
    assert_eq!(next_base_fee(BASE_FEE_FLOOR, 0), BASE_FEE_FLOOR);
    assert_eq!(next_base_fee(BASE_FEE_CEILING, 1_000_000), BASE_FEE_CEILING);
    assert_eq!(next_base_fee(BASE_FEE_FLOOR, 1_000_000), BASE_FEE_FLOOR + 1);
}

#[test]
fn fullness_is_the_fuller_of_gas_and_transaction_count() {
    assert_eq!(fullness_ppm(0, 0), 0);
    assert_eq!(fullness_ppm(0, MAX_TXS_PER_BLOCK), 1_000_000);
    assert_eq!(fullness_ppm(BLOCK_GAS_LIMIT / 2, 1), 500_000);
}

// ── On a chain ──────────────────────────────────────────────────────────

#[test]
fn full_blocks_raise_the_base_fee_and_empty_ones_bring_it_back() {
    let (mut chain, mut validators, mut rich) = chain();
    assert_eq!(chain.base_fee(), BASE_FEE_FLOOR);
    let mut expected = BASE_FEE_FLOOR;
    for _ in 0..5 {
        full_block(&mut chain, &mut validators, &mut rich);
        expected = next_base_fee(expected, 1_000_000);
        assert_eq!(chain.base_fee(), expected);
    }
    assert!(chain.base_fee() > BASE_FEE_FLOOR);
    for _ in 0..20 {
        run_block(&mut chain, &mut validators, vec![]);
    }
    assert_eq!(chain.base_fee(), BASE_FEE_FLOOR);
}

#[test]
fn the_base_fee_is_part_of_the_state_root_and_the_snapshot() {
    let (mut chain, mut validators, mut rich) = chain();
    full_block(&mut chain, &mut validators, &mut rich);
    let base_fee = chain.base_fee();
    assert!(base_fee > BASE_FEE_FLOOR);
    let restored = Chain::from_snapshot(&chain.snapshot()).unwrap();
    assert_eq!(restored.base_fee(), base_fee);
    assert_eq!(restored.state_root(), chain.state_root());
}

#[test]
fn above_the_floor_the_base_part_is_burned_and_the_tip_goes_to_the_proposer() {
    let (mut chain, mut validators, mut rich) = chain();
    for _ in 0..3 {
        full_block(&mut chain, &mut validators, &mut rich);
    }
    // Let the full blocks' slots be paid first, so the next one is clean.
    run_block(&mut chain, &mut validators, vec![]);
    let base_fee = chain.base_fee();
    assert!(base_fee > BASE_FEE_FLOOR);

    let tip = 3;
    let caps = FeeCaps {
        max_fee_per_gas: base_fee + 50,
        tip_per_gas: tip,
    };
    let nonce = chain.ledger.nonce(rich.address);
    let signed = rich
        .sign_tx_with(chain.chain_id(), nonce, Some(caps), transfer(1))
        .unwrap();
    let issued_before = chain.ledger.issued();
    let sender_before = chain.ledger.balance(rich.address);
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    let report = &done.txs[0];
    assert!(matches!(report.outcome, TxOutcome::Moved));

    // The price is base fee + tip, below the cap: the cap is not what's paid.
    let fee = TRANSFER_UNITS * (base_fee + tip);
    assert_eq!(report.fee, fee);
    assert_eq!(report.burned, TRANSFER_UNITS * (base_fee - BASE_FEE_FLOOR));
    assert_eq!(report.tip, TRANSFER_UNITS * tip);
    assert_eq!(done.base_fee, base_fee);
    // The sender paid the fee and the coin it sent, and nothing more.
    assert_eq!(chain.ledger.balance(rich.address), sender_before - fee - 1);
    // Coins: the burn left, this block's reward (for the previous slot) came.
    let rewards: u128 = done.rewards.iter().map(|r| r.amount).sum();
    assert_eq!(
        chain.ledger.issued(),
        issued_before + rewards - report.burned
    );

    // The floor part is shared by the slot's validators, paid by the next
    // block; the tip already went to this block's proposer.
    let paid = run_block(&mut chain, &mut validators, vec![]);
    let shared: u128 = paid.rewards.iter().map(|r| r.fees).sum();
    assert_eq!(shared, fee - report.burned - report.tip);
}

#[test]
fn the_price_never_runs_past_the_max_fee() {
    let (mut chain, mut validators, mut rich) = chain();
    full_block(&mut chain, &mut validators, &mut rich);
    run_block(&mut chain, &mut validators, vec![]);
    let base_fee = chain.base_fee();
    // A tip that would take the price past the cap is cut to fit it.
    let caps = FeeCaps {
        max_fee_per_gas: base_fee + 1,
        tip_per_gas: 100,
    };
    let nonce = chain.ledger.nonce(rich.address);
    let signed = rich
        .sign_tx_with(chain.chain_id(), nonce, Some(caps), transfer(1))
        .unwrap();
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    assert_eq!(done.txs[0].fee, TRANSFER_UNITS * (base_fee + 1));
    assert_eq!(done.txs[0].tip, TRANSFER_UNITS);
}

#[test]
fn a_transaction_priced_below_the_base_fee_waits_outside_the_block() {
    let (mut chain, mut validators, mut rich) = chain();
    full_block(&mut chain, &mut validators, &mut rich);
    let base_fee = chain.base_fee();
    // A legacy transaction pays the floor, now below the base fee.
    let nonce = chain.ledger.nonce(rich.address);
    let legacy = rich.sign_tx(chain.chain_id(), nonce, transfer(1)).unwrap();
    assert_eq!(
        chain.admit(
            chain.next_slot(),
            &Tx::Signed(legacy.clone()),
            &mut Default::default()
        ),
        Err(Error::FeeTooLow {
            base_fee,
            max_fee: BASE_FEE_FLOOR
        })
    );
    // Put in a block anyway, it changes nothing and keeps its number.
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(legacy)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));
    assert_eq!(done.txs[0].fee, 0);
    assert_eq!(chain.ledger.nonce(rich.address), nonce);
}

#[test]
fn a_legacy_transaction_still_works_at_the_floor() {
    let (mut chain, mut validators, mut rich) = chain();
    let signed = rich.sign_tx(chain.chain_id(), 0, transfer(1)).unwrap();
    assert_eq!(signed.caps(), FeeCaps::LEGACY);
    let done = run_block(&mut chain, &mut validators, vec![Tx::Signed(signed)]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Moved));
    assert_eq!(done.txs[0].fee, FEE_BASE);
    assert_eq!((done.txs[0].burned, done.txs[0].tip), (0, 0));
}

#[test]
fn the_fee_caps_are_signed() {
    let (mut chain, mut validators, mut rich) = chain();
    let caps = FeeCaps {
        max_fee_per_gas: 50,
        tip_per_gas: 5,
    };
    let mut signed = rich
        .sign_tx_with(chain.chain_id(), 0, Some(caps), transfer(1))
        .unwrap();
    // Someone relaying it raises the tip (to pay themselves as proposer).
    signed.fees = Some(FeeCaps {
        max_fee_per_gas: 50,
        tip_per_gas: 40,
    });
    // The re-encoded transaction no longer matches its signature.
    let bytes = Tx::Signed(signed).encode();
    let tx = Tx::decode(&bytes).unwrap();
    let done = run_block(&mut chain, &mut validators, vec![tx]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));
    assert_eq!(chain.ledger.nonce(rich.address), 0);
}
