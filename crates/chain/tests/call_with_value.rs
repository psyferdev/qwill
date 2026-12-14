//! Calls that carry coins, end to end through a devnet: signed, put in a
//! block, coins moved, fees charged; and the block limits.

use qwill_chain::{
    block_gas, Body, Coin, Config, Devnet, SlotResult, Tx, TxKind, TxOutcome, TxReport,
    BLOCK_GAS_LIMIT, FEE_BASE, FEE_PER_GAS, MAX_TXS_PER_BLOCK,
};
use qwill_contracts::Address;

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

/// `2`: answer with the coins that came with the call; else accept quietly.
/// Empty input: succeed. First byte 9: fail with 16. Otherwise return the
/// coins sent (see crates/vm/fixtures/src/bin/echo.rs).
fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../vm/tests/fixtures/{name}.elf",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn play_until(net: &mut Devnet, want: impl Fn(&TxReport) -> bool) -> TxReport {
    for _ in 0..16 {
        if let SlotResult::Finalized(done) = net.step().result {
            if let Some(tx) = done.txs.into_iter().find(|tx| want(tx)) {
                return tx;
            }
        }
    }
    panic!("the transaction never made it into a block");
}

fn deploy_echo(net: &mut Devnet) -> Address {
    let elf = fixture("echo");
    net.submit_as(
        "alice",
        Body::Deploy {
            salt: 0,
            gas_limit: 200_000,
            code: elf,
            init: Vec::new(),
        },
    )
    .unwrap();
    let tx = play_until(net, |tx| matches!(tx.kind, TxKind::Deploy { .. }));
    let TxOutcome::Deployed { contract, .. } = tx.outcome else {
        panic!("not deployed: {:?}", tx.outcome);
    };
    contract
}

#[test]
fn a_call_carries_coins_to_a_contract() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = deploy_echo(&mut net);

    net.submit_as(
        "alice",
        Body::CallWith {
            contract,
            gas_limit: 100_000,
            value: vec![(Coin::Native, 5_000)],
            input: vec![2],
        },
    )
    .unwrap();
    let tx = play_until(&mut net, |tx| matches!(tx.kind, TxKind::Call { .. }));
    assert_eq!(
        tx.kind,
        TxKind::Call {
            contract,
            value: vec![(Coin::Native, 5_000)],
            input: vec![2],
        }
    );
    let TxOutcome::Ok { gas_used, .. } = tx.outcome else {
        panic!("failed: {:?}", tx.outcome);
    };
    assert_eq!(net.chain().ledger.balance(contract), 5_000);
    assert_eq!(tx.fee, FEE_BASE + u128::from(gas_used) * FEE_PER_GAS);
}

#[test]
fn a_failed_call_keeps_the_fee_and_returns_the_coins() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = deploy_echo(&mut net);
    net.submit_as(
        "alice",
        Body::CallWith {
            contract,
            gas_limit: 100_000,
            value: vec![(Coin::Native, 5_000)],
            input: vec![9], // the contract fails on 9
        },
    )
    .unwrap();
    let tx = play_until(&mut net, |tx| matches!(tx.kind, TxKind::Call { .. }));
    assert!(
        matches!(tx.outcome, TxOutcome::Failed { .. }),
        "{:?}",
        tx.outcome
    );
    assert!(tx.fee >= FEE_BASE);
    assert_eq!(net.chain().ledger.balance_of(Coin::Native, contract), 0);
}

#[test]
fn a_sender_must_hold_the_coins_and_the_fee() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = deploy_echo(&mut net);
    let alice = net.address_of("alice").unwrap();
    let all = net.chain().ledger.balance_of(Coin::Native, alice);
    // Everything she has, with the fee on top: the chain will not admit it,
    // so no leader puts it in a block and it costs nothing.
    net.submit_as(
        "alice",
        Body::CallWith {
            contract,
            gas_limit: 100_000,
            value: vec![(Coin::Native, all)],
            input: vec![2],
        },
    )
    .unwrap();
    for _ in 0..6 {
        if let SlotResult::Finalized(done) = net.step().result {
            assert!(
                !done
                    .txs
                    .iter()
                    .any(|tx| matches!(tx.kind, TxKind::Call { .. })),
                "a call she cannot pay for landed"
            );
        }
    }
    assert_eq!(net.chain().ledger.balance_of(Coin::Native, contract), 0);
}

#[test]
fn coins_on_a_call_have_one_encoding() {
    let body = Body::CallWith {
        contract: Address([4; 20]),
        gas_limit: 9,
        value: vec![(Coin::Native, 2)],
        input: vec![1, 2, 3],
    };
    let encoded = body.encode();
    assert_eq!(encoded[0], 4, "kind 4");
    // A plain call keeps kind 1, so older signers still work.
    let plain = Body::Call {
        contract: Address([4; 20]),
        gas_limit: 9,
        input: vec![],
    };
    assert_eq!(plain.encode()[0], 1);

    // A coin twice, a coin the chain does not have, or no coins at all: not a
    // valid transaction.
    let wrap = |body: Vec<u8>| {
        let mut tx = Vec::new();
        tx.push(0u8); // `Tx::Signed`
        tx.extend_from_slice(&0u64.to_le_bytes());
        tx.extend_from_slice(&body);
        tx.extend_from_slice(&0u32.to_le_bytes());
        tx
    };
    let at = 1 + 20 + 8; // after kind, address, gas: the count, then the coins
    assert!(Tx::decode(&wrap(encoded.clone())).is_ok());
    let mut twice = encoded[..at].to_vec();
    twice.push(2);
    twice.extend_from_slice(&encoded[at + 1..at + 18]);
    twice.extend_from_slice(&encoded[at + 1..]);
    assert!(Tx::decode(&wrap(twice)).is_err(), "the same coin twice");
    let mut unknown = encoded.clone();
    unknown[at + 1] = 1; // asset id 1: not a coin this chain has
    assert!(Tx::decode(&wrap(unknown)).is_err());
    let mut none = vec![4];
    none.extend_from_slice(&[4; 20]);
    none.extend_from_slice(&9u64.to_le_bytes());
    none.push(0);
    none.extend_from_slice(&0u32.to_le_bytes());
    assert!(Tx::decode(&wrap(none)).is_err());
}

#[test]
fn blocks_are_limited_by_gas_as_well_as_count() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = deploy_echo(&mut net);
    // Ask for the most gas a transaction may, many times over.
    for _ in 0..10 {
        net.submit_as(
            "alice",
            Body::Call {
                contract,
                gas_limit: 5_000_000,
                input: vec![2],
            },
        )
        .unwrap();
    }
    let mut largest = 0;
    for _ in 0..8 {
        if let SlotResult::Finalized(done) = net.step().result {
            largest = largest.max(done.txs.len());
        }
    }
    assert!(
        largest <= (BLOCK_GAS_LIMIT / 5_000_000) as usize,
        "{largest} txs in one block"
    );
    assert!(largest >= 1);
    assert_eq!(block_gas(&[]), 0);
    const { assert!(MAX_TXS_PER_BLOCK >= 64) };
}
