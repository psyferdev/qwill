//! The built-in Spaces contract, used through real signed transactions.
//!
//! Dev notes: the contract's own rules are tested in `qwill-contracts`. These tests
//! check what only the chain adds: the contract exists on every new chain at a
//! fixed address, a call pays gas like any other, and a space made in a block
//! can be read back through a dry run.

use qwill_chain::{
    spaces_address, Body, Config, Devnet, SlotResult, TxKind, TxOutcome, MAX_TX_GAS,
};
use qwill_contracts::{space_file, space_method as method, Event, Reader, Writer};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

fn create_body(name: &str, html: &[u8]) -> Body {
    Body::Call {
        contract: spaces_address(),
        gas_limit: 200_000,
        input: Writer::new()
            .byte(method::CREATE)
            .bytes(name.as_bytes())
            .bytes(html)
            .bytes(b"console.log('hi')")
            .bytes(b"body{margin:0}")
            .finish(),
    }
}

/// Plays until a call to the contract lands in a final block; returns its report.
fn play_until_called(net: &mut Devnet) -> qwill_chain::TxReport {
    for _ in 0..12 {
        if let SlotResult::Finalized(done) = net.step().result {
            if let Some(tx) = done
                .txs
                .into_iter()
                .find(|tx| matches!(tx.kind, TxKind::Call { .. }))
            {
                return tx;
            }
        }
    }
    panic!("the call never made it into a block");
}

#[test]
fn every_new_chain_starts_with_spaces_at_the_same_address() {
    let one = Devnet::new(&steady()).unwrap();
    let two = Devnet::new(&Config {
        validators: 5,
        ..steady()
    })
    .unwrap();
    for net in [&one, &two] {
        assert!(net.chain().contracts.contains(spaces_address()));
        assert!(!net.chain().contracts.is_program(spaces_address()));
    }
}

#[test]
fn a_space_made_in_a_block_can_be_read_back() {
    let mut net = Devnet::new(&steady()).unwrap();
    let html = b"<h1>my page</h1>".to_vec();
    let alice = net
        .submit_as("alice", create_body("my page", &html))
        .unwrap();
    let tx = play_until_called(&mut net);

    let TxOutcome::Ok {
        gas_used, events, ..
    } = tx.outcome
    else {
        panic!("the call failed: {:?}", tx.outcome);
    };
    assert_eq!(
        events,
        vec![Event::SpaceCreated {
            id: 1,
            owner: alice
        }]
    );
    assert!(gas_used > 1_000 && gas_used < MAX_TX_GAS, "{gas_used}");

    // The fee is the base fee plus the gas it used, taken from alice.
    assert_eq!(
        tx.fee,
        qwill_chain::FEE_BASE + u128::from(gas_used) * qwill_chain::FEE_PER_GAS
    );

    let read = |input: Vec<u8>| {
        let chain = net.chain();
        chain
            .contracts
            .dry_run(
                spaces_address(),
                alice,
                chain.next_slot(),
                MAX_TX_GAS,
                &input,
            )
            .unwrap()
            .result
            .unwrap()
    };
    let file = |which| {
        read(
            Writer::new()
                .byte(method::FILE)
                .number(1)
                .byte(which)
                .finish(),
        )
    };
    assert_eq!(file(space_file::HTML), html);
    assert_eq!(file(space_file::JS), b"console.log('hi')");
    assert_eq!(file(space_file::CSS), b"body{margin:0}");
    let count = read(vec![method::COUNT]);
    assert_eq!(Reader::new(&count).number().unwrap(), 1);
}

#[test]
fn a_bigger_page_costs_more_in_fees() {
    let mut net = Devnet::new(&steady()).unwrap();
    net.submit_as("alice", create_body("small", &[b'a'; 500]))
        .unwrap();
    let small = play_until_called(&mut net);
    net.submit_as("alice", create_body("large", &[b'a'; 8_000]))
        .unwrap();
    let large = play_until_called(&mut net);
    assert!(large.fee > small.fee * 4, "{} vs {}", large.fee, small.fee);
}

#[test]
fn a_call_that_asks_for_too_little_gas_fails_but_still_pays() {
    let mut net = Devnet::new(&steady()).unwrap();
    let Body::Call {
        contract, input, ..
    } = create_body("x", &[b'a'; 4_000])
    else {
        unreachable!()
    };
    net.submit_as(
        "alice",
        Body::Call {
            contract,
            gas_limit: 3_000,
            input,
        },
    )
    .unwrap();
    let tx = play_until_called(&mut net);
    assert!(
        matches!(tx.outcome, TxOutcome::Failed { .. }),
        "{:?}",
        tx.outcome
    );
    assert!(tx.fee > qwill_chain::FEE_BASE);
    // The failed create left no space behind.
    let chain = net.chain();
    let count = chain
        .contracts
        .dry_run(
            spaces_address(),
            chain.validators(0)[0],
            0,
            MAX_TX_GAS,
            &[method::COUNT],
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(Reader::new(&count).number().unwrap(), 0);
}
